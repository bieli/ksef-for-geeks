//! End-to-end run against the public KSeF **TEST** environment. No secrets:
//! the sandbox makes up random companies and fictitious invoices.
//!
//! ```text
//! cargo test --test live_sandbox -- --ignored --nocapture
//! ```

use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use ksef_for_geeks::access::Capability;
use ksef_for_geeks::backend::{Backend, Cmd, Event, GrantView, SendState};
use ksef_for_geeks::config::{Credentials, LoginRequest};
use ksef_for_geeks::sandbox::{Item, Sample, invoice_xml};
use ksef_for_geeks::store::Role;
use ksef_for_geeks::{invoice, text};
use ksef_rs::invoices::{DateRange, DateType, InvoiceQueryFilters};
use ksef_rs::permissions::{EntityPermission, EntityPermissionType, EntityPermissionsGrant};
use ksef_rs::session::SessionType;
use ksef_rs::tokens::{GenerateTokenRequest, TokenPermission};
use ksef_rs::{Environment, Nip};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

type Rx = UnboundedReceiver<(u64, Event)>;

async fn next(rx: &mut Rx) -> Event {
    tokio::time::timeout(Duration::from_secs(240), rx.recv()).await.expect("event in time").expect("channel open").1
}

macro_rules! expect {
    ($rx:expr, $pat:pat => $out:expr) => {
        loop {
            match next($rx).await {
                $pat => break $out,
                Event::Progress(m) | Event::SyncProgress { message: m, .. } => println!("  … {m}"),
                Event::LoginFailed(m) => panic!("login failed: {m}"),
                _ => {}
            }
        }
    };
}

#[tokio::test]
#[ignore = "talks to the public KSeF TEST environment"]
async fn sandbox_lifecycle() {
    let dir = tempfile::tempdir().unwrap();
    let (tx, mut rx) = unbounded_channel();
    let mut b =
        Backend { tx, conn: None, data_dir: dir.path().join("data"), download_dir: dir.path().join("downloads") };
    let rx = &mut rx;

    let req = LoginRequest { env: Environment::Test, context: None, credentials: Credentials::Sandbox };
    b.dispatch(1, Cmd::Login(Box::new(req)));
    let (conn, info) = expect!(rx, Event::LoggedIn { conn, info } => (conn, info));
    b.conn = Some(conn);
    let me = Nip::parse(info.context.value()).unwrap();
    println!("logged in as {me}: {:?}", info.access);
    assert!(info.access.is_owner() && info.access.can(Capability::SendBatch));

    // Receiving: search, read, verify the hash.
    let filters = || {
        let from = Timestamp::now() - SignedDuration::from_hours(48);
        Box::new(InvoiceQueryFilters::new(
            Role::Received.subject(),
            DateRange::new(DateType::PermanentStorage, from, None),
        ))
    };
    let mut page = None;
    for _ in 0..5 {
        tokio::time::sleep(Duration::from_secs(5)).await;
        b.dispatch(1, Cmd::QueryInvoices { role: Role::Received, seq: 1, filters: filters(), page: 0 });
        let p = expect!(rx, Event::Invoices { result, .. } => result.unwrap());
        println!("received: {} (hwm {:?})", p.invoices.len(), p.permanent_storage_hwm_date);
        if p.invoices.len() == 3 {
            page = Some(p);
            break;
        }
    }
    let first = page.expect("sample invoices are visible").invoices.remove(0);
    b.dispatch(1, Cmd::FetchInvoice { ksef_number: first.ksef_number.clone(), hash: first.invoice_hash.clone() });
    let xml = expect!(rx, Event::InvoiceXml { result, .. } => result.unwrap());
    assert!(xml.verified, "hash matches the metadata");
    let doc = invoice::parse(&xml.xml).unwrap();
    assert_eq!(doc.number, first.invoice_number);
    assert_eq!(doc.total, format!("{:.2}", first.gross_amount));

    // Incremental sync through an encrypted export.
    let from = Timestamp::now() - SignedDuration::from_hours(48);
    for expected_new in [2, 0] {
        // The first search already put one XML into the archive.
        b.dispatch(1, Cmd::Sync { role: Role::Received, from });
        let (r, archived) = expect!(rx, Event::SyncDone { result, archived, .. } => (result.unwrap(), archived.len()));
        println!("sync: {r:?}");
        assert_eq!((r.invoices, r.new, archived), (3, expected_new, 3));
        assert!(r.checkpoint.unwrap() < Timestamp::now());
    }

    // Sending: one good and one broken file, online and batch.
    let out = dir.path().join("out");
    std::fs::create_dir(&out).unwrap();
    let buyer = Nip::random();
    for batch in [false, true] {
        let good = invoice_xml(&Sample {
            seller: (&me, "Sandbox"),
            buyer: (&buyer, "Kupujący"),
            number: format!("LIVE/{batch}/{}", Timestamp::now().as_millisecond()),
            date: text::today(),
            items: &[Item { name: "Test", quantity: 1, price: 10000 }],
        });
        std::fs::write(out.join("a.xml"), &good).unwrap();
        std::fs::write(out.join("b.xml"), good.replace("<P_15>123.00</P_15>", "")).unwrap();
        b.dispatch(1, Cmd::LoadFiles(out.clone()));
        let files = expect!(rx, Event::Files(r) => r.unwrap());
        assert_eq!(files.len(), 2);
        let mut states = vec![SendState::Ready; 2];
        b.dispatch(1, Cmd::Send { files, batch, offline: false });
        let mut session = String::new();
        let result = loop {
            match next(rx).await {
                Event::SendSession(s) => session = s,
                Event::SendState { index, state } => states[index] = state,
                Event::SendDone(r) => break r,
                _ => {}
            }
        };
        println!("batch={batch}: {result:?} {states:?}");
        assert!(matches!(&states[0], SendState::Accepted(n) if !n.is_empty()));
        assert!(matches!(&states[1], SendState::Rejected(_)));

        let kind = if batch { SessionType::Batch } else { SessionType::Online };
        b.dispatch(1, Cmd::Sessions { kind, cursor: None });
        let list = expect!(rx, Event::Sessions { result, .. } => result.unwrap());
        assert!(list.sessions.iter().any(|s| s.reference_number == session));
        b.dispatch(1, Cmd::SessionDetail { reference: session.clone(), cursor: None });
        let (_, invoices) = expect!(rx, Event::SessionDetail { result, .. } => result.unwrap());
        assert_eq!(invoices.invoices.len(), 2);
        let mut upo = Err(String::new());
        for _ in 0..10 {
            b.dispatch(1, Cmd::SessionUpo { reference: session.clone() });
            upo = expect!(rx, Event::Upo(r) => r.map_err(|f| f.message));
            if upo.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
        assert!(upo.unwrap().2.exists());
    }

    // Tokens and permissions.
    b.dispatch(
        1,
        Cmd::GenerateToken(GenerateTokenRequest {
            permissions: vec![TokenPermission::InvoiceRead],
            description: "live test".into(),
            valid_from: None,
            valid_to: None,
        }),
    );
    let token = expect!(rx, Event::TokenGenerated(r) => r.unwrap());
    b.dispatch(1, Cmd::Tokens { cursor: None });
    let tokens = expect!(rx, Event::Tokens { result, .. } => result.unwrap());
    assert!(tokens.tokens.iter().any(|t| t.reference_number == token.reference_number));

    b.dispatch(
        1,
        Cmd::GrantEntity(EntityPermissionsGrant {
            nip: buyer.to_string(),
            full_name: "Biuro Testowe".into(),
            permissions: vec![EntityPermission {
                permission_type: EntityPermissionType::InvoiceRead,
                can_delegate: false,
            }],
            description: "live test".into(),
        }),
    );
    let granted = expect!(rx, Event::Done { what, result, .. } => { println!("{what}"); result });
    granted.unwrap();
    for view in [GrantView::Granted, GrantView::Received] {
        b.dispatch(1, Cmd::Grants { view, page: 0 });
        let g = expect!(rx, Event::Grants { result, .. } => result.unwrap());
        println!("{view:?}: {:#?}", g.permissions);
        if view == GrantView::Granted {
            assert_eq!(g.permissions.len(), 1);
            b.dispatch(1, Cmd::RevokePermission(g.permissions[0].id.clone()));
            expect!(rx, Event::Done { result, .. } => result).unwrap();
        }
    }
    b.dispatch(1, Cmd::OwnPermissions);
    let (own, owner) = expect!(rx, Event::OwnPermissions(r) => r.unwrap());
    println!("own: {own:?}, owner: {owner:?}");
    b.dispatch(1, Cmd::Account);
    let (limits, sessions) = expect!(rx, Event::Account { limits, sessions } => (limits, sessions));
    limits.unwrap();
    assert!(sessions.unwrap().iter().any(|s| s.is_current));
    b.shutdown().await;
}
