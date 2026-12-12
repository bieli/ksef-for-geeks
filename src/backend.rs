//! Executes [`Cmd`]s against KSeF and reports back with [`Event`]s.
//!
//! Every command runs in its own task, so the UI never waits for the network.
//! Events carry the epoch of the login they belong to: the app ignores results
//! that arrive after the user has switched to another company.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use jiff::{SignedDuration, Timestamp};
use ksef_rs::auth::AuthenticationSession;
use ksef_rs::crypto::FileMetadata;
use ksef_rs::invoices::{
    DateRange, DateType, ExportOptions, InvoiceMetadata, InvoiceMetadataPage, InvoiceQueryFilters, Page,
};
use ksef_rs::limits::{ContextLimits, RateLimits};
use ksef_rs::model::SortOrder;
use ksef_rs::permissions::{
    EntityPermissionsGrant, PersonPermissionsGrant, PersonalPermission, PersonalPermissionsQuery,
};
use ksef_rs::session::batch::{BatchOptions, BatchPackage};
use ksef_rs::session::{SendInvoiceOptions, SessionInvoices, SessionList, SessionStatus, SessionType, SessionsQuery};
use ksef_rs::tokens::{GenerateTokenRequest, GeneratedToken, TokenList, TokensQuery};
use ksef_rs::{
    ContextIdentifier, Environment, Error, FormCode, KsefClient, Nip, PollingOptions, SubjectIdentifierType,
    XadesSigner, reqwest,
};
use tokio::sync::mpsc::UnboundedSender;
use zeroize::Zeroizing;

use crate::access::Access;
use crate::config::{Credentials, LoginRequest};
use crate::grants::{self, GrantPage};
use crate::store::{MetadataCache, Role, Store, save_new};
use crate::text::{clean, today};
use crate::{invoice, sandbox};

pub const INVOICE_PAGE: u32 = 250;
const LIST_PAGE: u32 = 100;
/// KSeF allows 100 days per query; stay clear of the edge.
const SYNC_CHUNK: SignedDuration = SignedDuration::from_hours(90 * 24);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrantView {
    /// Granted by this context to others.
    Granted,
    /// Granted to this context by other entities.
    Received,
}

pub enum Cmd {
    Login(Box<LoginRequest>),
    Logout,
    Quit,
    QueryInvoices { role: Role, seq: u64, filters: Box<InvoiceQueryFilters>, page: u32 },
    FetchInvoice { ksef_number: String, hash: String },
    Sync { role: Role, from: Timestamp },
    SaveXml { ksef_number: String, name: String },
    SaveFile { stem: String, ext: &'static str, content: Vec<u8> },
    Copy { what: &'static str, text: Zeroizing<String> },
    LoadFiles(PathBuf),
    Send { files: Vec<Outgoing>, batch: bool, offline: bool },
    Sessions { kind: SessionType, cursor: Option<String> },
    SessionDetail { reference: String, cursor: Option<String> },
    SessionUpo { reference: String },
    InvoiceUpo { session: String, invoice: String, name: String },
    Tokens { cursor: Option<String> },
    GenerateToken(GenerateTokenRequest),
    RevokeToken(String),
    OwnPermissions,
    Grants { view: GrantView, page: u32 },
    GrantPerson(PersonPermissionsGrant),
    GrantEntity(EntityPermissionsGrant),
    RevokePermission(String),
    Account,
    RevokeAuthSession(String),
}

/// An invoice file to be sent.
#[derive(Debug, Clone)]
pub struct Outgoing {
    pub path: PathBuf,
    pub xml: Arc<Vec<u8>>,
    pub hash: String,
    pub form: Result<FormCode, String>,
    pub number: String,
    pub seller_nip: String,
    pub buyer: String,
    pub total: String,
    pub state: SendState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendState {
    Ready,
    Sending,
    Processing,
    /// Accepted, with the KSeF number.
    Accepted(String),
    Rejected(String),
    /// KSeF may or may not have the invoice: sending it again could duplicate it.
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub message: String,
    /// The login is no longer valid.
    pub expired: bool,
}

impl From<Error> for Failure {
    fn from(e: Error) -> Self {
        let expired = matches!(e, Error::NotAuthenticated) || e.http_status() == Some(401);
        Self { message: describe(&e), expired }
    }
}

impl From<anyhow::Error> for Failure {
    fn from(e: anyhow::Error) -> Self {
        match e.downcast::<Error>() {
            Ok(e) => e.into(),
            Err(e) => Self { message: clean(&format!("{e:#}")), expired: false },
        }
    }
}

pub type Outcome<T> = Result<T, Failure>;

#[derive(Debug, Clone)]
pub struct SessionInfo {
    pub env: Environment,
    pub context: ContextIdentifier,
    pub access: Access,
    pub sandbox: bool,
    pub archive: PathBuf,
    pub cached: MetadataCache,
    pub archived: BTreeSet<String>,
    pub checkpoints: BTreeMap<Role, Timestamp>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncReport {
    pub invoices: usize,
    pub new: usize,
    pub packages: usize,
    pub checkpoint: Option<Timestamp>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reload {
    Tokens,
    Grants,
    Account,
}

pub enum Event {
    Progress(String),
    LoggedIn { conn: Conn, info: Box<SessionInfo> },
    LoginFailed(String),
    Invoices { role: Role, seq: u64, page: u32, result: Outcome<InvoiceMetadataPage> },
    InvoiceXml { ksef_number: String, result: Outcome<FetchedXml> },
    SyncProgress { role: Role, message: String },
    SyncDone { role: Role, result: Outcome<SyncReport>, cached: Option<MetadataCache>, archived: BTreeSet<String> },
    Files(Outcome<Vec<Outgoing>>),
    SendSession(String),
    SendState { index: usize, state: SendState },
    SendDone(Outcome<()>),
    Sessions { kind: SessionType, append: bool, result: Outcome<SessionList> },
    SessionDetail { reference: String, append: bool, result: Outcome<(Option<SessionStatus>, SessionInvoices)> },
    Upo(Outcome<(String, String, PathBuf)>),
    Tokens { append: bool, result: Outcome<TokenList> },
    TokenGenerated(Outcome<GeneratedToken>),
    OwnPermissions(Outcome<(Vec<PersonalPermission>, Vec<String>)>),
    Grants { view: GrantView, append: bool, result: Outcome<GrantPage> },
    Account { limits: Outcome<(RateLimits, ContextLimits)>, sessions: Outcome<Vec<AuthenticationSession>> },
    Done { what: String, result: Outcome<()>, reload: Option<Reload> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedXml {
    pub xml: String,
    /// SHA-256 equals the one KSeF keeps in the metadata.
    pub verified: bool,
}

/// An authenticated connection.
#[derive(Debug, Clone)]
pub struct Conn {
    pub client: KsefClient,
    pub store: Arc<Store>,
    pub http: reqwest::Client,
}

impl Conn {
    pub fn new(client: KsefClient, store: Store) -> Result<Self> {
        let http = reqwest::Client::builder().timeout(Duration::from_secs(60)).tls_backend_rustls().build()?;
        Ok(Self { client, store: Arc::new(store), http })
    }
}

#[derive(Clone)]
pub struct Emitter {
    pub epoch: u64,
    pub tx: UnboundedSender<(u64, Event)>,
}

impl Emitter {
    fn send(&self, event: Event) {
        // The receiver is gone only when the app is quitting.
        let _ = self.tx.send((self.epoch, event));
    }
}

pub struct Backend {
    pub tx: UnboundedSender<(u64, Event)>,
    pub conn: Option<Conn>,
    pub data_dir: PathBuf,
    pub download_dir: PathBuf,
}

impl Backend {
    /// Starts a command. `Copy` and `Quit` belong to the terminal, not here.
    pub fn dispatch(&mut self, epoch: u64, cmd: Cmd) {
        let out = Emitter { epoch, tx: self.tx.clone() };
        match cmd {
            Cmd::Login(req) => {
                let data_dir = self.data_dir.clone();
                tokio::spawn(async move {
                    out.send(match login(*req, &data_dir, &out).await {
                        Ok((conn, info)) => Event::LoggedIn { conn, info: Box::new(info) },
                        Err(e) => Event::LoginFailed(Failure::from(e).message),
                    });
                });
            }
            Cmd::Logout => {
                if let Some(conn) = self.conn.take() {
                    tokio::spawn(async move { conn.client.logout().await });
                }
            }
            Cmd::SaveFile { stem, ext, content } => {
                let saved = save_new(&self.download_dir, &stem, ext, &content);
                out.send(saved_event(saved));
            }
            Cmd::LoadFiles(path) => {
                tokio::task::spawn_blocking(move || out.send(Event::Files(load_files(&path).map_err(Into::into))));
            }
            Cmd::Copy { .. } | Cmd::Quit => {}
            cmd => {
                let Some(conn) = self.conn.clone() else { return };
                let downloads = self.download_dir.clone();
                tokio::spawn(async move { run(&conn, cmd, &out, &downloads).await });
            }
        }
    }

    /// Ends the KSeF session on exit, without holding up the user for long.
    pub async fn shutdown(&mut self) {
        if let Some(conn) = self.conn.take() {
            let _ = tokio::time::timeout(Duration::from_secs(5), conn.client.logout()).await;
        }
    }
}

fn saved_event(saved: Result<PathBuf>) -> Event {
    match saved {
        Ok(p) => Event::Done { what: format!("Saved {}", p.display()), result: Ok(()), reload: None },
        Err(e) => Event::Done { what: "Save".into(), result: Err(e.into()), reload: None },
    }
}

async fn run(conn: &Conn, cmd: Cmd, out: &Emitter, downloads: &std::path::Path) {
    let client = &conn.client;
    let done = |what: &str, result: Result<(), Error>, reload| Event::Done {
        what: what.to_owned(),
        result: result.map_err(Into::into),
        reload,
    };
    let event = match cmd {
        Cmd::QueryInvoices { role, seq, filters, page } => {
            let paging = Page { offset: Some(page), size: Some(INVOICE_PAGE), sort_order: Some(SortOrder::Desc) };
            let mut result = client.query_invoice_metadata(&filters, paging).await.map_err(Failure::from);
            if let Ok(p) = &result
                && let Err(e) = conn.store.merge_metadata(role, &p.invoices)
            {
                result = Err(e.into());
            }
            Event::Invoices { role, seq, page, result }
        }
        Cmd::FetchInvoice { ksef_number, hash } => {
            let result = fetch_invoice(conn, &ksef_number, &hash).await.map_err(Into::into);
            Event::InvoiceXml { ksef_number, result }
        }
        Cmd::Sync { role, from } => {
            let result = sync(conn, role, from, out).await.map_err(Into::into);
            Event::SyncDone { role, result, cached: conn.store.metadata().ok(), archived: conn.store.archived() }
        }
        Cmd::SaveXml { ksef_number, name } => saved_event(
            conn.store
                .xml_path(&ksef_number)
                .and_then(|p| std::fs::read(p).context("open the invoice first"))
                .and_then(|xml| save_new(downloads, &name, "xml", &xml)),
        ),
        Cmd::Send { files, batch, offline } => {
            let result = if batch {
                send_batch(client, &files, offline, out).await
            } else {
                send_online(client, &files, offline, out).await
            };
            Event::SendDone(result.map_err(Into::into))
        }
        Cmd::Sessions { kind, cursor } => {
            let append = cursor.is_some();
            let query =
                SessionsQuery { page_size: Some(LIST_PAGE), continuation_token: cursor, ..SessionsQuery::default() };
            let result = client.list_sessions(kind, &query).await.map_err(Into::into);
            Event::Sessions { kind, append, result }
        }
        Cmd::SessionDetail { reference, cursor } => {
            let append = cursor.is_some();
            let result = async {
                let status = if append { None } else { Some(client.session_status(&reference).await?) };
                let invoices = client.session_invoices(&reference, Some(LIST_PAGE), cursor.as_deref()).await?;
                Ok::<_, Error>((status, invoices))
            };
            let result = result.await.map_err(Into::into);
            Event::SessionDetail { reference, append, result }
        }
        Cmd::SessionUpo { reference } => Event::Upo(session_upo(conn, &reference).await.map_err(Into::into)),
        Cmd::InvoiceUpo { session, invoice, name } => {
            let result = async {
                let xml = client.invoice_upo(&session, &invoice).await?;
                let path = conn.store.save_upo(&name, &xml)?;
                anyhow::Ok((format!("UPO {name}"), xml, path))
            };
            Event::Upo(result.await.map_err(Into::into))
        }
        Cmd::Tokens { cursor } => {
            let append = cursor.is_some();
            let query =
                TokensQuery { page_size: Some(LIST_PAGE), continuation_token: cursor, ..TokensQuery::default() };
            Event::Tokens { append, result: client.list_tokens(&query).await.map_err(Into::into) }
        }
        Cmd::GenerateToken(req) => Event::TokenGenerated(client.generate_token(&req).await.map_err(Into::into)),
        Cmd::RevokeToken(r) => done("Token revoked", client.revoke_token(&r).await, Some(Reload::Tokens)),
        Cmd::OwnPermissions => Event::OwnPermissions(own_permissions(client).await.map_err(Into::into)),
        Cmd::Grants { view, page } => {
            let result = match view {
                GrantView::Granted => grants::granted(&conn.http, client, page).await,
                GrantView::Received => grants::received(&conn.http, client, page).await,
            };
            Event::Grants { view, append: page > 0, result: result.map_err(Into::into) }
        }
        Cmd::GrantPerson(g) => {
            let op = client.grant_person_permissions(&g).await;
            done("Permissions granted", finish_operation(client, op).await, Some(Reload::Grants))
        }
        Cmd::GrantEntity(g) => {
            let op = client.grant_entity_permissions(&g).await;
            done("Permissions granted", finish_operation(client, op).await, Some(Reload::Grants))
        }
        Cmd::RevokePermission(id) => {
            let op = client.revoke_permission(&id).await;
            done("Permission revoked", finish_operation(client, op).await, Some(Reload::Grants))
        }
        Cmd::Account => {
            let limits = async { Ok::<_, Error>((client.rate_limits().await?, client.context_limits().await?)) };
            let (limits, sessions) = tokio::join!(limits, client.list_auth_sessions(Some(LIST_PAGE), None));
            Event::Account {
                limits: limits.map_err(Into::into),
                sessions: sessions.map(|s| s.items).map_err(Into::into),
            }
        }
        Cmd::RevokeAuthSession(r) => {
            done("Login session revoked", client.revoke_auth_session(&r).await, Some(Reload::Account))
        }
        Cmd::Login(_) | Cmd::Logout | Cmd::Quit | Cmd::Copy { .. } | Cmd::SaveFile { .. } | Cmd::LoadFiles(_) => {
            return;
        }
    };
    out.send(event);
}

// ---------------------------------------------------------------------- login

async fn login(req: LoginRequest, data_dir: &std::path::Path, out: &Emitter) -> Result<(Conn, SessionInfo)> {
    let client = KsefClient::new(req.env.clone())?;
    let is_sandbox = matches!(req.credentials, Credentials::Sandbox);
    if is_sandbox && req.env != Environment::Test {
        bail!("the sandbox exists only in the TEST environment");
    }
    let context = match req.context {
        Some(c) if !is_sandbox => c,
        None if !is_sandbox => bail!("enter the NIP of the company"),
        _ => ContextIdentifier::nip(&Nip::random()),
    };
    out.send(Event::Progress(format!("Logging in to KSeF {} as {}…", req.env, context.value())));
    match req.credentials {
        Credentials::Token(token) => {
            client.authenticate_with_ksef_token(&context, &token).await?;
        }
        Credentials::TokenCommand(cmd) => {
            let token = token_from_command(&cmd).await?;
            client.authenticate_with_ksef_token(&context, &token).await?;
        }
        Credentials::Certificate { cert, key } => {
            let read = |p: PathBuf| {
                std::fs::read_to_string(&p).map(Zeroizing::new).with_context(|| format!("cannot read {}", p.display()))
            };
            let signer = XadesSigner::from_pem(&read(cert)?, &read(key)?)?;
            client.authenticate_with_xades(&context, SubjectIdentifierType::CertificateSubject, &signer).await?;
        }
        Credentials::Sandbox => {
            let signer = sandbox::self_signed_seal(&Nip::parse(context.value())?, "Sandbox Sp. z o.o.")?;
            client.authenticate_with_xades(&context, SubjectIdentifierType::CertificateSubject, &signer).await?;
            seed_sandbox(&client, &Nip::parse(context.value())?, out).await?;
        }
    }
    let store = Store::open(data_dir, &env_name(&req.env), context.value())?;
    let info = SessionInfo {
        access: Access::from_jwt(&client.access_token().await?),
        env: req.env,
        context,
        sandbox: is_sandbox,
        archive: store.root().to_owned(),
        cached: store.metadata()?,
        archived: store.archived(),
        checkpoints: store.checkpoints()?,
    };
    Ok((Conn::new(client, store)?, info))
}

fn env_name(env: &Environment) -> String {
    match env {
        Environment::Custom { .. } => "custom".to_owned(),
        other => other.to_string(),
    }
}

/// Runs the user's own command from the profile, e.g. a password manager.
async fn token_from_command(cmd: &str) -> Result<Zeroizing<String>> {
    let child = tokio::process::Command::new("sh")
        .args(["-c", cmd])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(Duration::from_secs(60), child).await.context("token_command timed out")??;
    if !output.status.success() {
        bail!("token_command failed: {}", clean(&String::from_utf8_lossy(&output.stderr)));
    }
    let stdout = Zeroizing::new(output.stdout);
    let first = std::str::from_utf8(&stdout).context("token_command printed invalid UTF-8")?.lines().next();
    match first.map(str::trim).filter(|t| !t.is_empty()) {
        Some(t) => Ok(Zeroizing::new(t.to_owned())),
        None => bail!("token_command printed nothing"),
    }
}

/// Fictitious invoices, so the sandbox has something to look at: three from a
/// random supplier and one issued by the sandbox company itself.
async fn seed_sandbox(client: &KsefClient, me: &Nip, out: &Emitter) -> Result<()> {
    use crate::sandbox::{Item, Sample};
    let supplier = Nip::random();
    out.send(Event::Progress("Creating a fictitious supplier…".into()));
    let other = KsefClient::new(Environment::Test)?;
    other
        .authenticate_with_xades(
            &ContextIdentifier::nip(&supplier),
            SubjectIdentifierType::CertificateSubject,
            &sandbox::self_signed_seal(&supplier, "Fikcyjny Dostawca S.A.")?,
        )
        .await?;
    let me = (me, "Sandbox Sp. z o.o.");
    let supplier = (&supplier, "Fikcyjny Dostawca S.A.");
    let baskets: [&[Item]; 3] = [
        &[
            Item { name: "Klawiatura mechaniczna", quantity: 2, price: 45900 },
            Item { name: "Kabel USB-C", quantity: 5, price: 2990 },
        ],
        &[Item { name: "Serwer dedykowany, abonament", quantity: 1, price: 89900 }],
        &[
            Item { name: "Kawa ziarnista 1 kg", quantity: 12, price: 7450 },
            Item { name: "Herbata Yerba Mate", quantity: 4, price: 3999 },
        ],
    ];
    let sample = |seller, buyer, number: String, items| {
        sandbox::invoice_xml(&Sample { seller, buyer, number, date: today(), items }).into_bytes()
    };
    let received = (1..).zip(baskets).map(|(n, items)| sample(supplier, me, format!("FV/{n}/2026"), items)).collect();
    let issued = vec![sample(me, supplier, "SBX/1/2026".into(), baskets[1])];
    out.send(Event::Progress("Sending sample invoices through KSeF TEST…".into()));
    tokio::try_join!(send_samples(&other, received), send_samples(client, issued))?;
    let _ = other.logout().await;
    // Accepted invoices need a few seconds to show up in the search.
    out.send(Event::Progress("Waiting for KSeF to index the invoices…".into()));
    tokio::time::sleep(Duration::from_secs(5)).await;
    Ok(())
}

async fn send_samples(client: &KsefClient, invoices: Vec<Vec<u8>>) -> Result<(), Error> {
    let session = client.open_online_session(FormCode::fa3()).await?;
    let mut sent = Vec::new();
    for xml in &invoices {
        sent.push(session.send_invoice(xml).await?);
    }
    for s in &sent {
        session.wait_for_invoice(s, None).await?;
    }
    session.close().await.map(drop)
}

// ------------------------------------------------------------------- invoices

/// Archive first, then KSeF. The archived bytes are the original ones.
async fn fetch_invoice(conn: &Conn, ksef_number: &str, hash: &str) -> Result<FetchedXml> {
    let matches = |xml: &[u8]| FileMetadata::of(xml).hash == hash;
    if let Some(xml) = conn.store.read_xml(ksef_number)
        && matches(xml.as_bytes())
    {
        return Ok(FetchedXml { xml, verified: true });
    }
    let mut xml = conn.client.get_invoice(ksef_number).await?;
    let mut verified = matches(xml.as_bytes());
    if !verified {
        // Decoding the response as text drops a byte order mark; put it back if that was it.
        let with_bom = format!("\u{feff}{xml}");
        if matches(with_bom.as_bytes()) {
            (xml, verified) = (with_bom, true);
        }
    }
    conn.store.save_xml(ksef_number, xml.as_bytes())?;
    Ok(FetchedXml { xml, verified })
}

/// Incremental download with bulk exports: one request per package instead of
/// one per invoice. The checkpoint moves only past data that is on disk.
async fn sync(conn: &Conn, role: Role, from: Timestamp, out: &Emitter) -> Result<SyncReport> {
    let now = Timestamp::now();
    let polling = PollingOptions { interval: Duration::from_secs(2), timeout: Duration::from_secs(1800) };
    let mut report = SyncReport::default();
    let mut start = from;
    while start < now {
        let end = start.checked_add(SYNC_CHUNK)?.min(now);
        let step = |message: String| out.send(Event::SyncProgress { role, message });
        step(format!("package {}: KSeF is preparing the export…", report.packages + 1));

        let range = DateRange::new(DateType::PermanentStorage, start, Some(end));
        let filters = InvoiceQueryFilters::new(role.subject(), range);
        let export = conn.client.start_invoice_export(&filters, ExportOptions::default()).await?;
        let status = conn.client.wait_for_export(&export.reference_number, Some(polling)).await?;
        let package = status.package.ok_or_else(|| anyhow!("KSeF finished the export without a package"))?;
        report.packages += 1;

        if !package.parts.is_empty() {
            step(format!("package {}: downloading {} invoices…", report.packages, package.invoice_count));
            let zip = conn.client.download_export(&package, &export.key).await?;
            let store = conn.store.clone();
            let (metadata, new) = tokio::task::spawn_blocking(move || store.import_package(role, zip)).await??;
            report.invoices += metadata.len();
            report.new += new;
        }

        let last = package.is_truncated.then_some(package.last_permanent_storage_date);
        let (next, checkpoint) = advance(start, end, last, package.permanent_storage_hwm_date)?;
        conn.store.set_checkpoint(role, checkpoint)?;
        report.checkpoint = Some(checkpoint);
        start = next;
    }
    Ok(report)
}

/// Where the next package starts, and the new checkpoint.
///
/// `truncated` holds the date of the last invoice that fitted into a truncated
/// package. KSeF guarantees completeness only up to the HWM date, which lags a
/// few minutes: newer invoices are kept, but the next sync looks there again.
fn advance(
    start: Timestamp,
    end: Timestamp,
    truncated: Option<Option<Timestamp>>,
    hwm: Option<Timestamp>,
) -> Result<(Timestamp, Timestamp)> {
    let next = match truncated {
        None => end,
        Some(last) => last
            .filter(|l| *l > start)
            .ok_or_else(|| anyhow!("KSeF truncated the export without saying where to continue"))?,
    };
    Ok((next, next.min(hwm.unwrap_or(start)).max(start)))
}

// -------------------------------------------------------------------- sending

/// A single XML file, or all `*.xml` files of a directory.
fn load_files(path: &std::path::Path) -> Result<Vec<Outgoing>> {
    let path = crate::config::expand_home(path);
    let mut paths = if path.is_dir() {
        std::fs::read_dir(&path)?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("xml")))
            .collect()
    } else {
        vec![path.clone()]
    };
    if paths.is_empty() {
        bail!("no *.xml files in {}", path.display());
    }
    paths.sort();
    paths.into_iter().map(load_file).collect()
}

fn load_file(path: PathBuf) -> Result<Outgoing> {
    let bytes = std::fs::read(&path).with_context(|| format!("cannot read {}", path.display()))?;
    let text = String::from_utf8_lossy(&bytes);
    let doc = invoice::parse(&text).unwrap_or_default();
    let nip = |p: &invoice::Party| p.id.strip_prefix("NIP ").unwrap_or_default().to_owned();
    Ok(Outgoing {
        hash: FileMetadata::of(&bytes).hash,
        form: invoice::form_code(&text).map_err(|e| format!("{e:#}")),
        number: doc.number,
        seller_nip: doc.parties.iter().find(|p| p.role == "Seller").map(nip).unwrap_or_default(),
        buyer: doc.parties.iter().find(|p| p.role == "Buyer").map(|p| p.name.clone()).unwrap_or_default(),
        total: if doc.total.is_empty() { "?".to_owned() } else { format!("{} {}", doc.total, doc.currency) },
        state: SendState::Ready,
        xml: Arc::new(bytes),
        path,
    })
}

fn common_form(files: &[Outgoing]) -> Result<FormCode> {
    let first = files.first().ok_or_else(|| anyhow!("nothing to send"))?;
    let form = first.form.clone().map_err(|e| anyhow!("{}: {e}", first.path.display()))?;
    match files.iter().find(|f| f.form.as_ref() != Ok(&form)) {
        Some(other) => bail!("{} uses another schema than {}", other.path.display(), first.path.display()),
        None => Ok(form),
    }
}

async fn send_online(client: &KsefClient, files: &[Outgoing], offline: bool, out: &Emitter) -> Result<()> {
    let set = |index, state| out.send(Event::SendState { index, state });
    let session = client.open_online_session(common_form(files)?).await?;
    out.send(Event::SendSession(session.reference_number().to_owned()));
    let options = SendInvoiceOptions { offline_mode: offline, ..SendInvoiceOptions::default() };

    let mut sent = Vec::new();
    for (index, file) in files.iter().enumerate() {
        set(index, SendState::Sending);
        match session.send_invoice_with(&file.xml, &options).await {
            Ok(s) => {
                set(index, SendState::Processing);
                sent.push((index, s));
            }
            // KSeF answered: the invoice was not taken.
            Err(e @ (Error::Api(_) | Error::InvalidInput(_) | Error::NotAuthenticated)) => {
                set(index, SendState::Rejected(describe(&e)));
            }
            Err(e) => set(index, SendState::Unknown(describe(&e))),
        }
    }
    for (index, s) in sent {
        set(
            index,
            match session.wait_for_invoice(&s, None).await {
                Ok(inv) => SendState::Accepted(inv.ksef_number.unwrap_or_default()),
                Err(e @ Error::OperationFailed { .. }) => SendState::Rejected(describe(&e)),
                Err(e) => SendState::Unknown(describe(&e)),
            },
        );
    }
    // Closing makes KSeF produce the collective UPO.
    session.close().await.context("the invoices were sent, but closing the session failed")?;
    Ok(())
}

async fn send_batch(client: &KsefClient, files: &[Outgoing], offline: bool, out: &Emitter) -> Result<()> {
    let set = |index, state| out.send(Event::SendState { index, state });
    let form = common_form(files)?;
    // Names only have to be unique inside the package.
    let package = BatchPackage::from_invoices(
        files.iter().enumerate().map(|(i, f)| (format!("{:05}.xml", i + 1), f.xml.as_slice())),
    )?;
    (0..files.len()).for_each(|i| set(i, SendState::Sending));
    let options = BatchOptions { offline_mode: offline, ..BatchOptions::default() };
    let reference = match client.send_batch(form, &package, &options).await {
        Ok(r) => r,
        Err(e) => {
            let state = match &e {
                Error::Api(_) | Error::InvalidInput(_) | Error::NotAuthenticated => {
                    SendState::Rejected("not sent".into())
                }
                _ => SendState::Unknown("check the Sessions tab before sending again".into()),
            };
            (0..files.len()).for_each(|i| set(i, state.clone()));
            return Err(e.into());
        }
    };
    out.send(Event::SendSession(reference.clone()));
    (0..files.len()).for_each(|i| set(i, SendState::Processing));
    // A failed session still has per-invoice results, so look at them first.
    let finished = client.wait_for_session(&reference, None).await;

    let mut by_hash: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, f) in files.iter().enumerate().rev() {
        by_hash.entry(&f.hash).or_default().push(i);
    }
    let mut cursor = None;
    loop {
        let page = client.session_invoices(&reference, Some(LIST_PAGE), cursor.as_deref()).await?;
        for inv in &page.invoices {
            let Some(index) = by_hash.get_mut(inv.invoice_hash.as_str()).and_then(Vec::pop) else { continue };
            set(
                index,
                match inv.status.code {
                    200 => SendState::Accepted(inv.ksef_number.clone().unwrap_or_default()),
                    300.. => SendState::Rejected(clean(&format!(
                        "{} {}: {}",
                        inv.status.code,
                        inv.status.description,
                        inv.status.details.join("; ")
                    ))),
                    _ => SendState::Processing,
                },
            );
        }
        cursor = page.continuation_token;
        if cursor.is_none() || page.invoices.is_empty() {
            break;
        }
    }
    let unresolved = if finished.is_ok() { "no result reported" } else { "no result, see the Sessions tab" };
    for i in by_hash.into_values().flatten() {
        set(i, SendState::Unknown(unresolved.into()));
    }
    finished?;
    Ok(())
}

async fn session_upo(conn: &Conn, reference: &str) -> Result<(String, String, PathBuf)> {
    let status = conn.client.session_status(reference).await?;
    let pages = status.upo.map(|u| u.pages).unwrap_or_default();
    let mut first = None;
    for (n, page) in pages.iter().enumerate() {
        let xml = conn.client.session_upo(reference, &page.reference_number).await?;
        let path = conn.store.save_upo(&format!("{reference}_{}", n + 1), &xml)?;
        first.get_or_insert((xml, path));
    }
    let (xml, path) = first.ok_or_else(|| anyhow!("no UPO yet: the session has to be closed and processed"))?;
    let more = if pages.len() > 1 { format!(" (page 1 of {})", pages.len()) } else { String::new() };
    Ok((format!("UPO {reference}{more}"), xml, path))
}

// ---------------------------------------------------------------- permissions

async fn own_permissions(client: &KsefClient) -> Result<(Vec<PersonalPermission>, Vec<String>), Error> {
    let (mut all, mut owner, mut page) = (Vec::new(), Vec::new(), 0);
    loop {
        let p = client
            .query_personal_permissions(&PersonalPermissionsQuery::default(), Some(page), Some(LIST_PAGE))
            .await?;
        all.extend(p.permissions);
        owner = if owner.is_empty() { p.owner_permissions } else { owner };
        page += 1;
        if !p.has_more || page >= 10 {
            return Ok((all, owner));
        }
    }
}

async fn finish_operation(client: &KsefClient, started: Result<String, Error>) -> Result<(), Error> {
    client.wait_for_permission_operation(&started?, None).await.map(drop)
}

// --------------------------------------------------------------------- errors

/// One readable line. For missing permissions KSeF says which ones are needed.
pub fn describe(e: &Error) -> String {
    if let Some(api) = e.api_error()
        && api.status == 403
        && let Ok(body) = serde_json::from_str::<serde_json::Value>(&api.raw_body)
        && let Some(needed) = body.pointer("/security/requiredAnyOfPermissions").and_then(|v| v.as_array())
    {
        let needed: Vec<_> = needed.iter().filter_map(|v| v.as_str()).collect();
        return clean(&format!("KSeF refused: this needs the {} permission", needed.join(" or ")));
    }
    if let Some(api) = e.api_error()
        && api.status == 429
    {
        let wait = api.retry_after.map(|d| format!(", try again in {} min", d.as_secs().div_ceil(60)));
        return format!("KSeF rate limit reached{}", wait.unwrap_or_default());
    }
    if let Error::OperationFailed { status, .. } = e {
        let text = format!("{} {}: {}", status.code, status.description, status.details.join("; "));
        return clean(text.trim_end_matches([':', ' ']));
    }
    if let Error::Http(source) = e {
        let mut root: &dyn std::error::Error = source;
        while let Some(next) = root.source() {
            root = next;
        }
        return clean(&format!("{e} ({root})"));
    }
    clean(&e.to_string())
}

/// Gross totals; different currencies must not be added up.
pub fn total_by_currency<'a>(rows: impl Iterator<Item = &'a InvoiceMetadata>) -> BTreeMap<String, i128> {
    let mut sums = BTreeMap::new();
    for m in rows {
        *sums.entry(clean(&m.currency)).or_default() += crate::text::cents(m.gross_amount);
    }
    sums
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::sample_metadata;

    fn t(s: &str) -> Timestamp {
        format!("2026-02-{s}:00Z").parse().unwrap()
    }

    #[test]
    fn checkpoint_never_passes_what_ksef_guarantees() {
        let (start, end) = (t("01T00:00"), t("10T00:00"));
        // Fresh range: watermark lags behind the end.
        assert_eq!(advance(start, end, None, Some(t("09T23:58"))).unwrap(), (end, t("09T23:58")));
        // Old range: the watermark is far ahead.
        assert_eq!(advance(start, end, None, Some(t("20T00:00"))).unwrap(), (end, end));
        // No watermark, or an older one: look at the whole range again next time.
        assert_eq!(advance(start, end, None, None).unwrap(), (end, start));
        assert_eq!(advance(t("05T00:00"), end, None, Some(start)).unwrap(), (end, t("05T00:00")));
    }

    #[test]
    fn truncated_export_continues_at_its_last_invoice() {
        let (start, end, last) = (t("01T00:00"), t("10T00:00"), t("04T12:00"));
        assert_eq!(advance(start, end, Some(Some(last)), Some(end)).unwrap(), (last, last));
        // Without progress the loop would never end.
        assert!(advance(start, end, Some(None), Some(end)).is_err());
        assert!(advance(start, end, Some(Some(start)), Some(end)).is_err());
    }

    #[test]
    fn missing_permission_is_explained() {
        let body = r#"{"title":"Forbidden","status":403,"security":{"requiredAnyOfPermissions":["InvoiceWrite","PefInvoiceWrite"]}}"#;
        let e = Error::from(ksef_rs::ApiError::from_response(403, body, None));
        assert_eq!(describe(&e), "KSeF refused: this needs the InvoiceWrite or PefInvoiceWrite permission");
        let e = Error::from(ksef_rs::ApiError::from_response(429, "", Some(Duration::from_secs(61))));
        assert_eq!(describe(&e), "KSeF rate limit reached, try again in 2 min");
        assert!(Failure::from(Error::NotAuthenticated).expired);
    }

    #[test]
    fn totals_do_not_mix_currencies() {
        let mut eur = sample_metadata(1, "A", 10.1);
        eur.currency = "EUR".into();
        let rows = [sample_metadata(2, "A", 0.1), sample_metadata(3, "A", 0.2), eur];
        let sums = total_by_currency(rows.iter());
        assert_eq!((sums["PLN"], sums["EUR"]), (30, 1010));
    }

    #[test]
    fn files_of_different_schemas_do_not_share_a_session() {
        let dir = tempfile::tempdir().unwrap();
        let header =
            |code: &str| format!("<F><KodFormularza kodSystemowy='{code}' wersjaSchemy='1-0E'>FA</KodFormularza></F>");
        std::fs::write(dir.path().join("1.xml"), header("FA (3)")).unwrap();
        std::fs::write(dir.path().join("2.XML"), header("FA (2)")).unwrap();
        std::fs::write(dir.path().join("notes.txt"), "x").unwrap();
        let files = load_files(dir.path()).unwrap();
        assert_eq!(files.len(), 2);
        assert!(common_form(&files).is_err());
        assert_eq!(common_form(&files[..1]).unwrap(), FormCode::fa3());
    }
}
