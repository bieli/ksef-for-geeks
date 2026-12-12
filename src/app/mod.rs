//! Application state. No I/O: keys and [`Event`]s go in, [`Cmd`]s come out.

pub mod filters;
pub mod form;
pub mod invoices;

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use jiff::Timestamp;
use ksef_rs::auth::AuthenticationSession;
use ksef_rs::limits::{ContextLimits, RateLimits};
use ksef_rs::permissions::{
    EntityPermission, EntityPermissionType, EntityPermissionsGrant, PersonIdentifier, PersonName, PersonPermission,
    PersonPermissionsGrant, PersonalPermission,
};
use ksef_rs::session::{SessionInvoice, SessionStatus, SessionSummary, SessionType};
use ksef_rs::tokens::{GenerateTokenRequest, TokenInfoDetails, TokenPermission, TokenStatus};
use ksef_rs::{Environment, Nip};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use zeroize::Zeroizing;

use crate::access::Capability;
use crate::backend::{Cmd, Event, Failure, GrantView, Outcome, Outgoing, Reload, SendState, SessionInfo};
use crate::config::{Credentials, LoginRequest, Profile, parse_context};
use crate::grants::Grant;
use crate::invoice::pretty_xml;
use crate::text::clean;
use form::{Form, FormEvent, TextInput};
use invoices::InvoicesTab;

const TOAST_TIME: Duration = Duration::from_secs(8);
const LOG_LINES: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Invoices,
    Send,
    Sessions,
    Tokens,
    Permissions,
    Account,
    Log,
}

impl Tab {
    pub const ALL: [Self; 7] =
        [Self::Invoices, Self::Send, Self::Sessions, Self::Tokens, Self::Permissions, Self::Account, Self::Log];

    pub fn label(self) -> &'static str {
        match self {
            Self::Invoices => "Invoices",
            Self::Send => "Send",
            Self::Sessions => "Sessions",
            Self::Tokens => "Tokens",
            Self::Permissions => "Permissions",
            Self::Account => "Account",
            Self::Log => "Log",
        }
    }

    /// What the tab needs to be of any use.
    pub fn capability(self) -> Option<Capability> {
        match self {
            Self::Invoices => Some(Capability::ReadInvoices),
            Self::Send => Some(Capability::SendOnline),
            Self::Sessions => Some(Capability::ViewSessions),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Ok,
    Error,
}

pub struct LogLine {
    pub at: Timestamp,
    pub level: Level,
    pub text: String,
}

/// A remote list with a cursor for its next page.
pub struct List<T> {
    pub rows: Vec<T>,
    pub sel: usize,
    pub offset: usize,
    pub loading: bool,
    pub loaded: bool,
    pub error: Option<String>,
    pub next: Option<String>,
}

impl<T> Default for List<T> {
    fn default() -> Self {
        Self { rows: Vec::new(), sel: 0, offset: 0, loading: false, loaded: false, error: None, next: None }
    }
}

impl<T> List<T> {
    pub fn selected(&self) -> Option<&T> {
        self.rows.get(self.sel)
    }

    fn apply(&mut self, append: bool, result: Result<(Vec<T>, Option<String>), String>) {
        self.loading = false;
        self.loaded = true;
        match result {
            Ok((rows, next)) => {
                self.error = None;
                self.next = next.filter(|_| !rows.is_empty());
                if append {
                    self.rows.extend(rows);
                } else {
                    self.rows = rows;
                }
                self.sel = self.sel.min(self.rows.len().saturating_sub(1));
            }
            Err(e) => self.error = Some(e),
        }
    }
}

/// Applies a navigation key to a cursor. Returns false for other keys.
pub fn navigate(key: KeyCode, sel: &mut usize, len: usize) -> bool {
    let last = len.saturating_sub(1);
    *sel = match key {
        KeyCode::Down | KeyCode::Char('j') => (*sel + 1).min(last),
        KeyCode::Up | KeyCode::Char('k') => sel.saturating_sub(1),
        KeyCode::PageDown => (*sel + 10).min(last),
        KeyCode::PageUp => sel.saturating_sub(10),
        KeyCode::Home | KeyCode::Char('g') => 0,
        KeyCode::End | KeyCode::Char('G') => last,
        _ => return false,
    };
    true
}

// --------------------------------------------------------------------- login

pub struct Login {
    pub profiles: Vec<Profile>,
    /// Profiles, then "new connection", then "sandbox".
    pub sel: usize,
    pub form: Form,
    pub in_form: bool,
    pub busy: Option<String>,
    pub error: Option<String>,
}

const ENVS: [&str; 3] = ["test", "demo", "prod"];

impl Login {
    fn new(profiles: Vec<Profile>) -> Self {
        let form = Form::new("New connection")
            .choice("env", "Environment", &["TEST", "DEMO", "PRODUCTION"], 0)
            .choice("method", "Log in with", &["KSeF token", "certificate (XAdES)"], 0)
            .text("context", "NIP", "also NIP-XXXXX (internal id) or NIP-VAT UE", "")
            .secret("token", "KSeF token", "never stored")
            .only_if("method", 0)
            .text("cert", "Certificate", "PEM file", "")
            .only_if("method", 1)
            .text("key", "Private key", "unencrypted PKCS#8 PEM file", "")
            .only_if("method", 1)
            .text("save", "Save as", "optional profile name; the token is not saved", "");
        Self { profiles, sel: 0, form, in_form: false, busy: None, error: None }
    }

    pub fn entries(&self) -> usize {
        self.profiles.len() + 2
    }

    fn profile_from_form(&self) -> Profile {
        let f = &self.form;
        let path = |key: &str| (f.selected("method") == 1).then(|| f.value(key).into());
        Profile {
            name: f.value("save").to_owned(),
            env: ENVS[f.selected("env")].to_owned(),
            context: f.value("context").to_owned(),
            token_env: None,
            token_command: None,
            cert: path("cert"),
            key: path("key"),
        }
    }

    fn fill_form(&mut self, p: &Profile) {
        let mut form = Self::new(Vec::new()).form;
        for (key, index) in [
            // A typo must not end up as PRODUCTION.
            (
                "env",
                match crate::config::parse_env(&p.env) {
                    Ok(Environment::Production) => 2,
                    Ok(Environment::Demo) => 1,
                    _ => 0,
                },
            ),
            ("method", usize::from(p.cert.is_some())),
        ] {
            if let Some(form::Input::Choice { selected, .. }) =
                form.fields.iter_mut().find(|f| f.key == key).map(|f| &mut f.input)
            {
                *selected = index;
            }
        }
        form.set_text("context", &p.context);
        form.focus_on("token");
        self.form = form;
    }
}

// ---------------------------------------------------------------------- tabs

#[derive(Default)]
pub struct SendTab {
    pub path: TextInput,
    pub editing: bool,
    pub files: Vec<Outgoing>,
    pub sel: usize,
    pub offset: usize,
    pub batch: bool,
    pub offline: bool,
    pub loading: bool,
    /// Indexes of the files being sent; empty when idle.
    pub sending: Vec<usize>,
    pub session: Option<String>,
    pub error: Option<String>,
}

pub struct SessionsTab {
    pub kind: SessionType,
    pub list: List<SessionSummary>,
    pub open: Option<OpenSession>,
}

pub struct OpenSession {
    pub reference: String,
    pub status: Option<SessionStatus>,
    pub invoices: List<SessionInvoice>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionsView {
    Own,
    Granted,
    Received,
}

pub struct PermissionsTab {
    pub view: PermissionsView,
    pub own: List<PersonalPermission>,
    pub owner: Vec<String>,
    pub granted: List<Grant>,
    pub received: List<Grant>,
}

impl PermissionsTab {
    fn grants(&mut self, view: GrantView) -> &mut List<Grant> {
        match view {
            GrantView::Granted => &mut self.granted,
            GrantView::Received => &mut self.received,
        }
    }
}

#[derive(Default)]
pub struct AccountTab {
    pub limits: Option<Result<(RateLimits, ContextLimits), String>>,
    pub sessions: List<AuthenticationSession>,
}

// -------------------------------------------------------------------- modals

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormKind {
    Filters,
    Sync,
    GenerateToken,
    GrantPerson,
    GrantEntity,
}

pub struct Confirm {
    pub title: String,
    pub lines: Vec<String>,
    /// Text the user has to type: used for anything legally binding.
    pub typed: Option<(String, TextInput)>,
    action: Option<Action>,
}

enum Action {
    Run(Cmd),
    Send { files: Vec<usize> },
    Logout,
    Quit,
}

pub enum Modal {
    Help,
    Confirm(Confirm),
    Form(FormKind, Form),
    /// A freshly generated KSeF token. KSeF shows it only once.
    Token {
        token: Zeroizing<String>,
        copied: bool,
        closing: bool,
    },
    Qr {
        url: String,
        caption: String,
    },
    Text {
        title: String,
        lines: Vec<String>,
        scroll: usize,
    },
}

pub struct App {
    pub epoch: u64,
    pub login: Login,
    pub session: Option<SessionInfo>,
    pub tab: Tab,
    pub modal: Option<Modal>,
    pub toast: Option<(Level, String, Instant)>,
    pub log: VecDeque<LogLine>,
    pub log_scroll: usize,
    pub tick: usize,
    pub invoices: InvoicesTab,
    pub send: SendTab,
    pub sessions: SessionsTab,
    pub tokens: List<TokenInfoDetails>,
    pub permissions: PermissionsTab,
    pub account: AccountTab,
    /// A profile waiting to be written to the config after a successful login.
    pub save_profile: Option<Profile>,
}

impl App {
    pub fn new(profiles: Vec<Profile>) -> Self {
        let mut app = Self {
            epoch: 0,
            login: Login::new(profiles),
            session: None,
            tab: Tab::Invoices,
            modal: None,
            toast: None,
            log: VecDeque::new(),
            log_scroll: 0,
            tick: 0,
            invoices: InvoicesTab::default(),
            send: SendTab::default(),
            sessions: SessionsTab { kind: SessionType::Online, list: List::default(), open: None },
            tokens: List::default(),
            permissions: PermissionsTab {
                view: PermissionsView::Own,
                own: List::default(),
                owner: Vec::new(),
                granted: List::default(),
                received: List::default(),
            },
            account: AccountTab::default(),
            save_profile: None,
        };
        app.note(Level::Info, "KSeF For Geeks started");
        app
    }

    // ------------------------------------------------------------- messages

    pub fn note(&mut self, level: Level, text: impl Into<String>) {
        if self.log.len() == LOG_LINES {
            self.log.pop_front();
        }
        self.log.push_back(LogLine { at: Timestamp::now(), level, text: text.into() });
    }

    pub fn toast(&mut self, level: Level, text: impl Into<String>) {
        let text = text.into();
        self.note(level, text.clone());
        self.toast = Some((level, text, Instant::now()));
    }

    /// Reports a failure and returns its message for the place it belongs to.
    fn failed(&mut self, what: &str, f: &Failure) -> String {
        let message = if f.expired { "the KSeF session has expired, press L to log in again" } else { &f.message };
        let message = message.to_owned();
        self.toast(Level::Error, format!("{what}: {message}"));
        message
    }

    fn unwrap<T>(&mut self, what: &str, result: Outcome<T>) -> Result<T, String> {
        result.map_err(|f| self.failed(what, &f))
    }

    pub fn can(&self, cap: Capability) -> bool {
        self.session.as_ref().is_some_and(|s| s.access.can(cap))
    }

    /// Checks a permission, telling the user what is missing.
    fn require(&mut self, cap: Capability) -> bool {
        let ok = self.can(cap);
        if !ok {
            self.toast(Level::Error, format!("This needs the {} permission", cap.any_of().join(" or ")));
        }
        ok
    }

    /// Something is in progress (drives the spinner).
    pub fn is_busy(&self) -> bool {
        self.login.busy.is_some()
            || self.invoices.is_busy()
            || self.send.loading
            || !self.send.sending.is_empty()
            || self.sessions.list.loading
            || self.sessions.open.as_ref().is_some_and(|o| o.invoices.loading)
            || self.tokens.loading
            || self.permissions.own.loading
            || self.permissions.granted.loading
            || self.permissions.received.loading
            || self.account.sessions.loading
    }

    /// Returns true if the screen has to be redrawn.
    pub fn on_tick(&mut self) -> bool {
        self.tick = self.tick.wrapping_add(1);
        let expired = self.toast.as_ref().is_some_and(|t| t.2.elapsed() > TOAST_TIME);
        if expired {
            self.toast = None;
        }
        expired || self.is_busy()
    }

    // --------------------------------------------------------------- events

    pub fn on_event(&mut self, epoch: u64, event: Event) -> Vec<Cmd> {
        if epoch != self.epoch {
            return Vec::new();
        }
        match event {
            Event::Progress(m) => {
                self.note(Level::Info, m.clone());
                self.login.busy = Some(m);
            }
            Event::LoginFailed(m) => {
                self.note(Level::Error, format!("Login failed: {m}"));
                self.login.busy = None;
                self.login.error = Some(m);
                self.save_profile = None;
            }
            Event::LoggedIn { info, .. } => return self.logged_in(*info),
            Event::Invoices { role, seq, page, result } => {
                let result = self.unwrap("Search", result);
                self.invoices.on_page(role, seq, page, result);
                return self.load_preview();
            }
            Event::InvoiceXml { ksef_number, result } => {
                let result = self.unwrap("Invoice", result);
                if result.as_ref().is_ok_and(|x| !x.verified) {
                    self.toast(Level::Error, format!("{ksef_number}: content does not match the hash in KSeF"));
                }
                self.invoices.on_xml(ksef_number, result);
            }
            Event::SyncProgress { role, message } => {
                self.note(Level::Info, format!("Sync {}: {message}", role.label()));
                self.invoices.sync = Some((role, message));
            }
            Event::SyncDone { role, result, cached, archived } => {
                // Even a failed sync may have stored some packages.
                self.invoices.on_sync(role, result.as_ref().ok(), cached, archived);
                if let Ok(r) = self.unwrap("Sync", result) {
                    self.toast(
                        Level::Ok,
                        format!("Synced {}: {} invoices, {} new in the archive", role.label(), r.invoices, r.new),
                    );
                }
                return self.load_preview();
            }
            Event::Files(result) => {
                self.send.loading = false;
                match self.unwrap("Files", result) {
                    Ok(files) => self.files_loaded(files),
                    Err(e) => self.send.error = Some(e),
                }
            }
            Event::SendSession(s) => {
                self.note(Level::Info, format!("Opened session {s}"));
                self.send.session = Some(s);
            }
            Event::SendState { index, state } => {
                if let Some(file) = self.send.sending.get(index).and_then(|i| self.send.files.get_mut(*i)) {
                    file.state = state;
                }
            }
            Event::SendDone(result) => {
                let count = |f: fn(&SendState) -> bool| {
                    self.send.sending.iter().filter(|i| f(&self.send.files[**i].state)).count()
                };
                let (ok, all) = (count(|s| matches!(s, SendState::Accepted(_))), self.send.sending.len());
                self.send.sending.clear();
                self.sessions.list.loaded = false;
                match self.unwrap("Sending", result) {
                    Ok(()) => {
                        let level = if ok == all { Level::Ok } else { Level::Error };
                        self.toast(level, format!("KSeF accepted {ok} of {all} invoices"));
                    }
                    Err(e) => self.send.error = Some(e),
                }
            }
            Event::Sessions { kind, append, result } => {
                let result = self.unwrap("Sessions", result).map(|l| (l.sessions, l.continuation_token));
                if kind == self.sessions.kind {
                    self.sessions.list.apply(append, result);
                }
            }
            Event::SessionDetail { reference, append, result } => {
                let result = self.unwrap("Session", result);
                if let Some(open) = self.sessions.open.as_mut().filter(|o| o.reference == reference) {
                    let invoices = result.map(|(status, inv)| {
                        open.status = status.or(open.status.take());
                        (inv.invoices, inv.continuation_token)
                    });
                    open.invoices.apply(append, invoices);
                }
            }
            Event::Upo(result) => {
                if let Ok((title, xml, path)) = self.unwrap("UPO", result) {
                    self.toast(Level::Ok, format!("Saved {}", path.display()));
                    self.modal = Some(Modal::Text { title, lines: pretty_xml(&xml), scroll: 0 });
                }
            }
            Event::Tokens { append, result } => {
                let result = self.unwrap("Tokens", result).map(|l| (l.tokens, l.continuation_token));
                self.tokens.apply(append, result);
            }
            Event::TokenGenerated(result) => {
                if let Ok(t) = self.unwrap("New token", result) {
                    self.note(Level::Ok, format!("Generated KSeF token {}", t.reference_number));
                    self.modal = Some(Modal::Token { token: Zeroizing::new(t.token), copied: false, closing: false });
                    return self.reload_tokens();
                }
            }
            Event::OwnPermissions(result) => {
                let result = self.unwrap("Permissions", result).map(|(own, owner)| {
                    self.permissions.owner = owner;
                    (own, None)
                });
                self.permissions.own.apply(false, result);
            }
            Event::Grants { view, append, result } => {
                let result = self.unwrap("Permissions", result);
                let list = self.permissions.grants(view);
                let pages = if append { list.next.as_deref().and_then(|n| n.parse().ok()).unwrap_or(0) } else { 0 };
                let result = result.map(|p| (p.permissions, p.has_more.then(|| (pages + 1_u32).to_string())));
                list.apply(append, result);
            }
            Event::Account { limits, sessions } => {
                self.account.limits = Some(self.unwrap("Limits", limits));
                let sessions = self.unwrap("Login sessions", sessions).map(|s| (s, None));
                self.account.sessions.apply(false, sessions);
            }
            Event::Done { what, result, reload } => match result {
                Ok(()) => {
                    self.toast(Level::Ok, what);
                    return match reload {
                        Some(Reload::Tokens) => self.reload_tokens(),
                        Some(Reload::Grants) => {
                            self.permissions.granted.loaded = false;
                            self.permissions.own.loaded = false;
                            self.load_tab()
                        }
                        Some(Reload::Account) => self.reload_account(),
                        None => Vec::new(),
                    };
                }
                Err(f) => {
                    self.failed(&what, &f);
                }
            },
        }
        Vec::new()
    }

    fn logged_in(&mut self, info: SessionInfo) -> Vec<Cmd> {
        let who = format!("{} {}", info.env, info.context.value());
        self.login.busy = None;
        self.login.error = None;
        // The token must not stay in memory longer than needed.
        self.login.form.set_text("token", "");
        self.login.in_form = false;
        self.invoices = InvoicesTab::new(&info);
        self.tab =
            Tab::ALL.into_iter().find(|t| t.capability().is_none_or(|c| info.access.can(c))).unwrap_or(Tab::Account);
        self.toast(Level::Ok, format!("Logged in to {who}; permissions: {}", info.access.describe()));
        self.session = Some(info);
        let mut cmds = self.reload_account();
        cmds.extend(self.load_tab());
        cmds
    }

    fn files_loaded(&mut self, mut files: Vec<Outgoing>) {
        self.send.error = None;
        // Reloading a directory must not make sent invoices sendable again.
        for f in &mut files {
            let known = self.send.files.iter().find(|o| o.hash == f.hash).map(|o| &o.state);
            if let Some(s @ (SendState::Accepted(_) | SendState::Unknown(_))) = known {
                f.state = s.clone();
            }
        }
        self.note(Level::Info, format!("Loaded {} invoice files", files.len()));
        self.send.files = files;
        self.send.sel = 0;
    }

    // -------------------------------------------------------------- loading

    /// Loads the current tab on its first visit.
    fn load_tab(&mut self) -> Vec<Cmd> {
        if let Some(cap) = self.tab.capability()
            && !self.can(cap)
        {
            return Vec::new();
        }
        match self.tab {
            Tab::Invoices => {
                let mut cmds = self.invoices.load_if_new();
                cmds.extend(self.load_preview());
                cmds
            }
            Tab::Sessions if !self.sessions.list.loaded && !self.sessions.list.loading => self.reload_sessions(),
            Tab::Tokens if !self.tokens.loaded && !self.tokens.loading => self.reload_tokens(),
            Tab::Permissions => {
                let p = &self.permissions;
                let loaded = match p.view {
                    PermissionsView::Own => p.own.loaded || p.own.loading,
                    PermissionsView::Granted => p.granted.loaded || p.granted.loading,
                    PermissionsView::Received => p.received.loaded || p.received.loading,
                };
                if loaded { Vec::new() } else { self.reload_permissions() }
            }
            Tab::Account if !self.account.sessions.loaded => self.reload_account(),
            _ => Vec::new(),
        }
    }

    fn load_preview(&mut self) -> Vec<Cmd> {
        self.invoices.load_preview()
    }

    fn reload_sessions(&mut self) -> Vec<Cmd> {
        if self.sessions.list.loading {
            return Vec::new();
        }
        self.sessions.list.loading = true;
        vec![Cmd::Sessions { kind: self.sessions.kind, cursor: None }]
    }

    fn reload_tokens(&mut self) -> Vec<Cmd> {
        self.tokens.loading = true;
        vec![Cmd::Tokens { cursor: None }]
    }

    fn reload_account(&mut self) -> Vec<Cmd> {
        if self.account.sessions.loading {
            return Vec::new();
        }
        self.account.sessions.loading = true;
        vec![Cmd::Account]
    }

    fn reload_permissions(&mut self) -> Vec<Cmd> {
        let view = match self.permissions.view {
            PermissionsView::Own => {
                self.permissions.own.loading = true;
                return vec![Cmd::OwnPermissions];
            }
            PermissionsView::Granted => GrantView::Granted,
            PermissionsView::Received => GrantView::Received,
        };
        if !self.require(Capability::ViewGrants) {
            let list = self.permissions.grants(view);
            list.loaded = true;
            list.error = Some("this session may not view permissions".into());
            return Vec::new();
        }
        self.permissions.grants(view).loading = true;
        vec![Cmd::Grants { view, page: 0 }]
    }

    // ----------------------------------------------------------------- keys

    pub fn on_paste(&mut self, s: &str) {
        match &mut self.modal {
            Some(Modal::Form(_, f)) => f.paste(s),
            Some(Modal::Confirm(Confirm { typed: Some((_, input)), .. })) => input.insert(s),
            Some(_) => {}
            None if self.session.is_none() => {
                if self.login.in_form {
                    self.login.form.paste(s);
                }
            }
            None if self.tab == Tab::Send && self.send.editing => self.send.path.insert(s),
            None if self.tab == Tab::Invoices && self.invoices.searching => {
                self.invoices.search.insert(s);
                self.invoices.refilter();
            }
            None => {}
        }
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Vec<Cmd> {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return self.ask_quit();
        }
        if self.modal.is_some() {
            return self.on_modal_key(key);
        }
        if self.session.is_none() {
            return self.on_login_key(key);
        }
        // Text inputs get every key before the global shortcuts do.
        if self.tab == Tab::Send && self.send.editing {
            return self.on_path_key(key);
        }
        if self.tab == Tab::Invoices && self.invoices.searching {
            self.invoices.on_search_key(key);
            return self.load_preview();
        }
        match key.code {
            KeyCode::Char('q') => return self.ask_quit(),
            KeyCode::Char('?') | KeyCode::F(1) => self.modal = Some(Modal::Help),
            KeyCode::Char('L') => self.ask_logout(),
            KeyCode::Char(c @ '1'..='7') => return self.switch_tab(Tab::ALL[c as usize - '1' as usize]),
            KeyCode::Tab | KeyCode::BackTab => {
                let n = Tab::ALL.len();
                let i = Tab::ALL.iter().position(|t| *t == self.tab).unwrap_or(0);
                let step = if key.code == KeyCode::Tab { 1 } else { n - 1 };
                return self.switch_tab(Tab::ALL[(i + step) % n]);
            }
            _ => {
                if self.tab.capability().is_some_and(|c| !self.can(c)) {
                    return Vec::new();
                }
                return match self.tab {
                    Tab::Invoices => self.on_invoices_key(key.code),
                    Tab::Send => self.on_send_key(key.code),
                    Tab::Sessions => self.on_sessions_key(key.code),
                    Tab::Tokens => self.on_tokens_key(key.code),
                    Tab::Permissions => self.on_permissions_key(key.code),
                    Tab::Account => self.on_account_key(key.code),
                    Tab::Log => {
                        navigate(key.code, &mut self.log_scroll, self.log.len());
                        Vec::new()
                    }
                };
            }
        }
        Vec::new()
    }

    fn switch_tab(&mut self, tab: Tab) -> Vec<Cmd> {
        self.tab = tab;
        if tab == Tab::Log {
            self.log_scroll = self.log.len().saturating_sub(1);
        }
        if tab == Tab::Send && self.send.files.is_empty() && self.can(Capability::SendOnline) {
            self.send.editing = true;
        }
        self.load_tab()
    }

    fn confirm(&mut self, title: impl Into<String>, lines: Vec<String>, action: Action) {
        self.modal = Some(Modal::Confirm(Confirm { title: title.into(), lines, typed: None, action: Some(action) }));
    }

    fn is_production(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.env == Environment::Production)
    }

    fn ask_quit(&mut self) -> Vec<Cmd> {
        if self.send.sending.is_empty() {
            return vec![Cmd::Quit];
        }
        self.confirm(
            "Quit while sending?",
            vec!["Invoices are being sent. If you quit now, check the session later.".into()],
            Action::Quit,
        );
        Vec::new()
    }

    fn ask_logout(&mut self) {
        let line = if self.send.sending.is_empty() {
            "The KSeF session will be closed. The local archive stays."
        } else {
            "Invoices are still being sent! Their results will be lost from view."
        };
        self.confirm("Log out?", vec![line.into()], Action::Logout);
    }

    fn logout(&mut self) -> Vec<Cmd> {
        let profiles = std::mem::take(&mut self.login.profiles);
        let log = std::mem::take(&mut self.log);
        let epoch = self.epoch + 1;
        *self = Self::new(profiles);
        self.log = log;
        self.epoch = epoch;
        self.note(Level::Info, "Logged out");
        vec![Cmd::Logout]
    }

    // ---------------------------------------------------------------- login

    /// Starts logging in, e.g. with credentials from the command line.
    pub fn start_login(&mut self, request: LoginRequest) -> Vec<Cmd> {
        self.epoch += 1;
        self.login.error = None;
        self.login.busy = Some(format!("Connecting to KSeF {}…", request.env));
        vec![Cmd::Login(Box::new(request))]
    }

    /// Selects a profile and logs in, or asks for the token if it has none.
    pub fn use_profile(&mut self, index: usize) -> Vec<Cmd> {
        let Some(profile) = self.login.profiles.get(index).cloned() else { return Vec::new() };
        self.login.sel = index;
        match profile.login_request() {
            Ok(Some(request)) => self.start_login(request),
            Ok(None) => {
                self.login.fill_form(&profile);
                self.login.in_form = true;
                self.login.error = None;
                Vec::new()
            }
            Err(e) => {
                self.login.error = Some(format!("{e:#}"));
                Vec::new()
            }
        }
    }

    fn on_login_key(&mut self, key: KeyEvent) -> Vec<Cmd> {
        if self.login.busy.is_some() {
            if key.code == KeyCode::Esc {
                // Results of the abandoned attempt belong to an old epoch.
                self.epoch += 1;
                self.login.busy = None;
                self.save_profile = None;
            }
            return Vec::new();
        }
        if self.login.in_form {
            match self.login.form.on_key(key) {
                FormEvent::Cancel => self.login.in_form = false,
                FormEvent::Submit => return self.submit_login(),
                FormEvent::Nothing => {}
            }
            return Vec::new();
        }
        let (count, entries) = (self.login.profiles.len(), self.login.entries());
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => return vec![Cmd::Quit],
            KeyCode::Char('?') => self.modal = Some(Modal::Help),
            KeyCode::Enter | KeyCode::Right if self.login.sel < count => return self.use_profile(self.login.sel),
            KeyCode::Enter | KeyCode::Right if self.login.sel == count => {
                self.login.error = None;
                self.login.in_form = true;
            }
            KeyCode::Enter => {
                return self.start_login(LoginRequest {
                    env: Environment::Test,
                    context: None,
                    credentials: Credentials::Sandbox,
                });
            }
            code => {
                navigate(code, &mut self.login.sel, entries);
            }
        }
        Vec::new()
    }

    fn submit_login(&mut self) -> Vec<Cmd> {
        let profile = self.login.profile_from_form();
        let token = Zeroizing::new(self.login.form.value("token").to_owned());
        let request = || -> anyhow::Result<LoginRequest> {
            let context = parse_context(&profile.context)?;
            if profile.cert.is_none() {
                anyhow::ensure!(!token.is_empty(), "enter the KSeF token");
                let env = crate::config::parse_env(&profile.env)?;
                return Ok(LoginRequest { env, context: Some(context), credentials: Credentials::Token(token) });
            }
            let empty = |p: &Option<std::path::PathBuf>| p.as_ref().is_none_or(|p| p.as_os_str().is_empty());
            anyhow::ensure!(!empty(&profile.cert) && !empty(&profile.key), "enter the certificate and key files");
            profile.login_request()?.ok_or_else(|| anyhow::anyhow!("incomplete credentials"))
        };
        match request() {
            Ok(request) => {
                if self.login.profiles.iter().any(|p| p.name == profile.name) {
                    self.login.error = Some(format!("a profile named `{}` already exists", profile.name));
                    return Vec::new();
                }
                self.save_profile = (!profile.name.is_empty()).then_some(profile);
                self.start_login(request)
            }
            Err(e) => {
                self.login.error = Some(clean(&format!("{e:#}")));
                Vec::new()
            }
        }
    }

    // --------------------------------------------------------------- modals

    fn on_modal_key(&mut self, key: KeyEvent) -> Vec<Cmd> {
        let Some(mut modal) = self.modal.take() else { return Vec::new() };
        let mut cmds = Vec::new();
        let keep = match &mut modal {
            Modal::Help | Modal::Qr { .. } => false,
            Modal::Text { lines, scroll, .. } => {
                navigate(key.code, scroll, lines.len())
                    || !matches!(key.code, KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q'))
            }
            Modal::Token { token, copied, closing } => match key.code {
                KeyCode::Char('y') => {
                    *copied = true;
                    *closing = false;
                    cmds.push(Cmd::Copy { what: "KSeF token", text: token.clone() });
                    true
                }
                // One stray Esc must not lose a secret that cannot be shown again.
                KeyCode::Esc if !*closing => {
                    *closing = true;
                    true
                }
                KeyCode::Esc => false,
                _ => true,
            },
            Modal::Confirm(c) => match (&mut c.typed, key.code) {
                (_, KeyCode::Esc) => false,
                (Some((expected, input)), KeyCode::Enter) => {
                    let matches = input.text().trim() == expected;
                    if matches && let Some(action) = c.action.take() {
                        return self.perform(action);
                    }
                    true
                }
                (Some((_, input)), _) => {
                    input.on_key(key);
                    true
                }
                (None, KeyCode::Char('y' | 'Y') | KeyCode::Enter) => {
                    return c.action.take().map(|a| self.perform(a)).unwrap_or_default();
                }
                (None, KeyCode::Char('n' | 'N')) => false,
                (None, _) => true,
            },
            Modal::Form(kind, form) => match form.on_key(key) {
                FormEvent::Cancel => false,
                FormEvent::Nothing => true,
                FormEvent::Submit => match self.submit_form(*kind, form) {
                    Ok(c) => {
                        cmds = c;
                        false
                    }
                    Err(e) => {
                        form.error = Some(e);
                        true
                    }
                },
            },
        };
        // `submit_form` may have opened a follow-up dialog.
        if keep && self.modal.is_none() {
            self.modal = Some(modal);
        }
        cmds
    }

    fn perform(&mut self, action: Action) -> Vec<Cmd> {
        match action {
            Action::Run(cmd) => vec![cmd],
            Action::Quit => vec![Cmd::Quit],
            Action::Logout => self.logout(),
            Action::Send { files } => {
                self.send.error = None;
                self.send.session = None;
                let outgoing = files.iter().map(|i| self.send.files[*i].clone()).collect();
                self.note(Level::Info, format!("Sending {} invoices", files.len()));
                self.send.sending = files;
                vec![Cmd::Send { files: outgoing, batch: self.send.batch, offline: self.send.offline }]
            }
        }
    }

    fn submit_form(&mut self, kind: FormKind, f: &Form) -> Result<Vec<Cmd>, String> {
        let description = |f: &Form| match f.value("description").chars().count() {
            5..=256 => Ok(f.value("description").to_owned()),
            _ => Err("the description needs 5 to 256 characters".to_owned()),
        };
        match kind {
            FormKind::Filters => {
                let filters = filters::Filters::from_form(f)?;
                Ok(self.invoices.set_filters(filters))
            }
            FormKind::Sync => self.invoices.start_sync(f.value("from")),
            FormKind::GenerateToken => {
                let permissions: Vec<_> = TOKEN_PERMISSIONS.iter().filter(|p| f.checked(p.0)).map(|p| p.2).collect();
                if permissions.is_empty() {
                    return Err("select at least one permission".into());
                }
                let days: i64 = match f.value("days") {
                    "" => 90,
                    d => d.parse().ok().filter(|d| (1..=365).contains(d)).ok_or("validity: 1 to 365 days")?,
                };
                // A little less than the limit, so the clocks may differ.
                let valid_to =
                    Timestamp::now() + jiff::SignedDuration::from_hours(days * 24) - jiff::SignedDuration::from_mins(5);
                let request = GenerateTokenRequest {
                    permissions,
                    description: description(f)?,
                    valid_from: None,
                    valid_to: Some(valid_to),
                };
                Ok(vec![Cmd::GenerateToken(request)])
            }
            FormKind::GrantPerson => {
                let id = f.value("id").to_owned();
                let subject = if f.selected("id_type") == 0 {
                    if id.len() != 11 || !id.bytes().all(|b| b.is_ascii_digit()) {
                        return Err("PESEL has 11 digits".into());
                    }
                    PersonIdentifier::Pesel(id)
                } else {
                    PersonIdentifier::Nip(Nip::parse(&id).map_err(|_| "invalid NIP")?.to_string())
                };
                let permissions: Vec<_> = PERSON_PERMISSIONS.iter().filter(|p| f.checked(p.0)).map(|p| p.2).collect();
                let name =
                    PersonName { first_name: f.value("first").to_owned(), last_name: f.value("last").to_owned() };
                if name.first_name.is_empty() || name.last_name.is_empty() {
                    return Err("enter the first and last name".into());
                }
                if permissions.is_empty() {
                    return Err("select at least one permission".into());
                }
                let who = format!("{} {}", name.first_name, name.last_name);
                let what = PERSON_PERMISSIONS.iter().filter(|p| f.checked(p.0)).map(|p| p.0).collect::<Vec<_>>();
                let grant = PersonPermissionsGrant { subject, name, permissions, description: description(f)? };
                self.confirm_grant(&who, f.value("id"), &what, Cmd::GrantPerson(grant));
                Ok(Vec::new())
            }
            FormKind::GrantEntity => {
                let nip = Nip::parse(f.value("id")).map_err(|_| "invalid NIP")?.to_string();
                let full_name = f.value("name").to_owned();
                if full_name.is_empty() {
                    return Err("enter the company name".into());
                }
                let can_delegate = f.checked("delegate");
                let (mut permissions, mut what) = (Vec::new(), Vec::new());
                for (key, permission_type) in [
                    ("InvoiceRead", EntityPermissionType::InvoiceRead),
                    ("InvoiceWrite", EntityPermissionType::InvoiceWrite),
                ] {
                    if f.checked(key) {
                        permissions.push(EntityPermission { permission_type, can_delegate });
                        what.push(key);
                    }
                }
                if permissions.is_empty() {
                    return Err("select at least one permission".into());
                }
                if can_delegate {
                    what.push("with the right to pass them on");
                }
                let grant = EntityPermissionsGrant {
                    nip: nip.clone(),
                    full_name: full_name.clone(),
                    permissions,
                    description: description(f)?,
                };
                self.confirm_grant(&full_name, &nip, &what, Cmd::GrantEntity(grant));
                Ok(Vec::new())
            }
        }
    }

    fn confirm_grant(&mut self, who: &str, id: &str, what: &[&str], cmd: Cmd) {
        let lines = vec![format!("{who} ({id})"), what.join(", ")];
        self.confirm("Grant these permissions?", lines, Action::Run(cmd));
    }

    // ------------------------------------------------------------- tab keys

    fn on_invoices_key(&mut self, code: KeyCode) -> Vec<Cmd> {
        match code {
            KeyCode::Char('f') => {
                self.modal = Some(Modal::Form(FormKind::Filters, self.invoices.filters.form()));
                Vec::new()
            }
            KeyCode::Char('S') => {
                if self.invoices.sync.is_some() {
                    self.toast(Level::Info, "A sync is already running");
                } else {
                    self.modal = Some(Modal::Form(FormKind::Sync, self.invoices.sync_form()));
                }
                Vec::new()
            }
            KeyCode::Char('c') => {
                let Some(m) = self.invoices.current() else { return Vec::new() };
                let Some(session) = &self.session else { return Vec::new() };
                match Nip::parse(&m.seller.nip) {
                    Ok(nip) => {
                        let hash = &m.invoice_hash;
                        let url =
                            ksef_rs::qr::invoice_verification_url_from_hash(&session.env, &nip, m.issue_date, hash);
                        self.modal = Some(Modal::Qr { url, caption: m.ksef_number.clone() });
                    }
                    Err(_) => self.toast(Level::Error, "The seller has no valid NIP"),
                }
                Vec::new()
            }
            KeyCode::Char('e') if self.invoices.open.is_none() => match self.invoices.csv() {
                Some((stem, csv)) => vec![Cmd::SaveFile { stem, ext: "csv", content: csv.into_bytes() }],
                None => {
                    self.toast(Level::Info, "Nothing to export");
                    Vec::new()
                }
            },
            KeyCode::Char('b') => match self.invoices.bank_account() {
                Some(text) => vec![Cmd::Copy { what: "Bank account", text: Zeroizing::new(text) }],
                None => {
                    self.toast(Level::Info, "Open an invoice with a bank account first");
                    Vec::new()
                }
            },
            code => self.invoices.on_key(code),
        }
    }

    fn on_path_key(&mut self, key: KeyEvent) -> Vec<Cmd> {
        match key.code {
            KeyCode::Esc => self.send.editing = false,
            KeyCode::Enter if !self.send.path.text().trim().is_empty() => {
                self.send.editing = false;
                return self.load_files();
            }
            KeyCode::Tab => return self.switch_tab(Tab::Sessions),
            KeyCode::BackTab => return self.switch_tab(Tab::Invoices),
            _ => {
                self.send.path.on_key(key);
            }
        }
        Vec::new()
    }

    fn load_files(&mut self) -> Vec<Cmd> {
        self.send.loading = true;
        self.send.error = None;
        vec![Cmd::LoadFiles(self.send.path.text().trim().into())]
    }

    fn on_send_key(&mut self, code: KeyCode) -> Vec<Cmd> {
        if navigate(code, &mut self.send.sel, self.send.files.len()) {
            return Vec::new();
        }
        if !self.send.sending.is_empty() {
            self.toast(Level::Info, "Wait until sending is finished");
            return Vec::new();
        }
        match code {
            KeyCode::Char('p') | KeyCode::Enter => self.send.editing = true,
            KeyCode::Char('r') if !self.send.path.text().trim().is_empty() => return self.load_files(),
            KeyCode::Char('t') => {
                if self.send.batch || self.require(Capability::SendBatch) {
                    self.send.batch = !self.send.batch;
                }
            }
            KeyCode::Char('o') => self.send.offline = !self.send.offline,
            KeyCode::Char('x') if !self.send.files.is_empty() => {
                self.send.files.remove(self.send.sel);
                self.send.sel = self.send.sel.min(self.send.files.len().saturating_sub(1));
            }
            KeyCode::Char('s') => self.ask_send(),
            _ => {}
        }
        Vec::new()
    }

    fn ask_send(&mut self) {
        let Some(session) = &self.session else { return };
        let ready: Vec<usize> =
            (0..self.send.files.len()).filter(|i| self.send.files[*i].state == SendState::Ready).collect();
        let files = || ready.iter().map(|i| &self.send.files[*i]);
        if ready.is_empty() {
            self.toast(Level::Info, "No files are waiting to be sent");
            return;
        }
        if let Some(bad) = files().find(|f| f.form.is_err()) {
            let name = clean(&bad.path.display().to_string());
            self.toast(Level::Error, format!("{name} is not a KSeF invoice, remove it with x"));
            return;
        }
        let mut lines = vec![
            format!("{} invoices as {} to KSeF {}", ready.len(), session.context.value(), session.env),
            format!(
                "{} session{}",
                if self.send.batch { "batch" } else { "online" },
                if self.send.offline { ", issued in OFFLINE mode" } else { "" }
            ),
        ];
        let foreign = files().filter(|f| !session.context.value().starts_with(&f.seller_nip)).count();
        if foreign > 0 {
            lines.push(format!("⚠ {foreign} of them have another seller NIP than your context"));
        }
        let mut typed = None;
        if self.is_production() {
            lines.push("⚠ PRODUCTION: accepted invoices are legally binding and cannot be withdrawn.".into());
            typed = Some((session.context.value().to_owned(), TextInput::default()));
        }
        self.confirm("Send to KSeF?", lines, Action::Send { files: ready });
        if let Some(Modal::Confirm(c)) = &mut self.modal {
            c.typed = typed;
        }
    }

    fn on_sessions_key(&mut self, code: KeyCode) -> Vec<Cmd> {
        if let Some(open) = &mut self.sessions.open {
            if navigate(code, &mut open.invoices.sel, open.invoices.rows.len()) {
                return Vec::new();
            }
            let reference = open.reference.clone();
            match code {
                KeyCode::Esc | KeyCode::Backspace | KeyCode::Left => self.sessions.open = None,
                KeyCode::Char('r') => {
                    open.invoices.loading = true;
                    return vec![Cmd::SessionDetail { reference, cursor: None }];
                }
                KeyCode::Char('n') if open.invoices.next.is_some() && !open.invoices.loading => {
                    open.invoices.loading = true;
                    return vec![Cmd::SessionDetail { reference, cursor: open.invoices.next.clone() }];
                }
                KeyCode::Char('U') => return vec![Cmd::SessionUpo { reference }],
                KeyCode::Char('u') => {
                    if let Some(inv) = open.invoices.selected() {
                        let name = inv.ksef_number.clone().unwrap_or_else(|| inv.reference_number.clone());
                        let invoice = inv.reference_number.clone();
                        return vec![Cmd::InvoiceUpo { session: reference, invoice, name }];
                    }
                }
                KeyCode::Char('y') => {
                    if let Some(n) = open.invoices.selected().and_then(|i| i.ksef_number.clone()) {
                        return vec![Cmd::Copy { what: "KSeF number", text: Zeroizing::new(n) }];
                    }
                }
                _ => {}
            }
            return Vec::new();
        }
        let list = &mut self.sessions.list;
        if navigate(code, &mut list.sel, list.rows.len()) {
            return Vec::new();
        }
        match code {
            KeyCode::Char('r') => return self.reload_sessions(),
            KeyCode::Char('t') => {
                self.sessions.kind = match self.sessions.kind {
                    SessionType::Online => SessionType::Batch,
                    _ => SessionType::Online,
                };
                self.sessions.list = List::default();
                return self.reload_sessions();
            }
            KeyCode::Char('n') if list.next.is_some() && !list.loading => {
                list.loading = true;
                return vec![Cmd::Sessions { kind: self.sessions.kind, cursor: list.next.clone() }];
            }
            KeyCode::Char('U') => {
                if let Some(s) = list.selected() {
                    return vec![Cmd::SessionUpo { reference: s.reference_number.clone() }];
                }
            }
            KeyCode::Enter | KeyCode::Right => {
                if let Some(s) = list.selected() {
                    let reference = s.reference_number.clone();
                    let invoices = List { loading: true, ..List::default() };
                    self.sessions.open = Some(OpenSession { reference: reference.clone(), status: None, invoices });
                    return vec![Cmd::SessionDetail { reference, cursor: None }];
                }
            }
            _ => {}
        }
        Vec::new()
    }

    fn on_tokens_key(&mut self, code: KeyCode) -> Vec<Cmd> {
        if navigate(code, &mut self.tokens.sel, self.tokens.rows.len()) {
            return Vec::new();
        }
        match code {
            KeyCode::Char('r') => return self.reload_tokens(),
            KeyCode::Char('n') if self.tokens.next.is_some() && !self.tokens.loading => {
                self.tokens.loading = true;
                return vec![Cmd::Tokens { cursor: self.tokens.next.clone() }];
            }
            KeyCode::Char('a') => {
                let mut form = Form::new("New KSeF token")
                    .text("description", "Description", "what is it for? (5-256 characters)", "")
                    .text("days", "Valid for", "days, at most 365", "90");
                for (key, hint, _) in TOKEN_PERMISSIONS {
                    form = form.check(key, key, hint, key == "InvoiceRead");
                }
                self.modal = Some(Modal::Form(FormKind::GenerateToken, form));
            }
            KeyCode::Char('x') => {
                if let Some(t) = self.tokens.selected() {
                    if matches!(t.status.code, TokenStatus::Revoked | TokenStatus::Expired | TokenStatus::Failed) {
                        self.toast(Level::Info, "This token is not active any more");
                        return Vec::new();
                    }
                    let lines = vec![
                        clean(&t.description),
                        t.reference_number.clone(),
                        "Systems that use this token will lose access.".into(),
                    ];
                    let cmd = Cmd::RevokeToken(t.reference_number.clone());
                    self.confirm("Revoke this token?", lines, Action::Run(cmd));
                }
            }
            _ => {}
        }
        Vec::new()
    }

    fn on_permissions_key(&mut self, code: KeyCode) -> Vec<Cmd> {
        let p = &mut self.permissions;
        let (sel, len) = match p.view {
            PermissionsView::Own => (&mut p.own.sel, p.own.rows.len()),
            PermissionsView::Granted => (&mut p.granted.sel, p.granted.rows.len()),
            PermissionsView::Received => (&mut p.received.sel, p.received.rows.len()),
        };
        if navigate(code, sel, len) {
            return Vec::new();
        }
        const VIEWS: [PermissionsView; 3] = [PermissionsView::Own, PermissionsView::Granted, PermissionsView::Received];
        match code {
            KeyCode::Left | KeyCode::Right => {
                let i = VIEWS.iter().position(|v| *v == p.view).unwrap_or(0);
                p.view = VIEWS[if code == KeyCode::Right { (i + 1) % 3 } else { (i + 2) % 3 }];
                return self.load_tab();
            }
            KeyCode::Char('r') => return self.reload_permissions(),
            KeyCode::Char('n') if p.view != PermissionsView::Own => {
                let view = if p.view == PermissionsView::Granted { GrantView::Granted } else { GrantView::Received };
                let list = p.grants(view);
                if let Some(page) = list.next.as_deref().and_then(|n| n.parse().ok())
                    && !list.loading
                {
                    list.loading = true;
                    return vec![Cmd::Grants { view, page }];
                }
            }
            KeyCode::Char('a') if self.require(Capability::ManageGrants) => {
                let mut form = Form::new("Grant permissions to a person")
                    .choice("id_type", "Identifier", &["PESEL", "NIP"], 0)
                    .text("id", "Number", "", "")
                    .text("first", "First name", "", "")
                    .text("last", "Last name", "", "")
                    .text("description", "Description", "5-256 characters", "");
                for (key, hint, _) in PERSON_PERMISSIONS {
                    form = form.check(key, key, hint, false);
                }
                self.modal = Some(Modal::Form(FormKind::GrantPerson, form));
            }
            KeyCode::Char('A') if self.require(Capability::ManageGrants) => {
                let form = Form::new("Grant permissions to a company (e.g. an accounting office)")
                    .text("id", "NIP", "", "")
                    .text("name", "Company name", "", "")
                    .text("description", "Description", "5-256 characters", "")
                    .check("InvoiceRead", "InvoiceRead", "read invoices", true)
                    .check("InvoiceWrite", "InvoiceWrite", "send invoices", false)
                    .check("delegate", "Can delegate", "may pass these permissions on", false);
                self.modal = Some(Modal::Form(FormKind::GrantEntity, form));
            }
            KeyCode::Char('x') => {
                if self.permissions.view != PermissionsView::Granted {
                    self.toast(Level::Info, "Switch to `Granted by us` to revoke a permission");
                    return Vec::new();
                }
                if !self.require(Capability::ManageGrants) {
                    return Vec::new();
                }
                if let Some(g) = self.permissions.granted.selected() {
                    let lines = vec![grantee(g), clean(&g.permission_scope), clean(&g.description)];
                    let cmd = Cmd::RevokePermission(g.id.clone());
                    self.confirm("Revoke this permission?", lines, Action::Run(cmd));
                }
            }
            _ => {}
        }
        Vec::new()
    }

    fn on_account_key(&mut self, code: KeyCode) -> Vec<Cmd> {
        let list = &mut self.account.sessions;
        if navigate(code, &mut list.sel, list.rows.len()) {
            return Vec::new();
        }
        match code {
            KeyCode::Char('r') => return self.reload_account(),
            KeyCode::Char('x') => {
                if let Some(s) = list.selected() {
                    if s.is_current {
                        self.toast(Level::Info, "This is the current session, use L to log out");
                        return Vec::new();
                    }
                    let lines = vec![s.reference_number.clone(), clean(&s.authentication_method_info.display_name)];
                    let cmd = Cmd::RevokeAuthSession(s.reference_number.clone());
                    self.confirm("Revoke this login session?", lines, Action::Run(cmd));
                }
            }
            _ => {}
        }
        Vec::new()
    }
}

/// Name and identifier of whoever holds a granted permission.
pub fn grantee(g: &Grant) -> String {
    let name = match (&g.subject_person_details, &g.subject_entity_details) {
        (Some(p), _) => format!("{} {}", p.first_name, p.last_name),
        (_, Some(e)) => e.full_name.clone(),
        _ => String::new(),
    };
    let id = g.authorized_identifier.as_ref().or(g.context_identifier.as_ref());
    let id = id.map(|i| format!("{} {}", i.kind, i.value.as_deref().unwrap_or_default())).unwrap_or_default();
    clean(&if name.is_empty() { id } else { format!("{name} ({id})") })
}

const TOKEN_PERMISSIONS: [(&str, &str, TokenPermission); 7] = [
    ("InvoiceRead", "read invoices", TokenPermission::InvoiceRead),
    ("InvoiceWrite", "send invoices", TokenPermission::InvoiceWrite),
    ("Introspection", "view all sending sessions", TokenPermission::Introspection),
    ("CredentialsRead", "view permissions", TokenPermission::CredentialsRead),
    ("CredentialsManage", "manage permissions", TokenPermission::CredentialsManage),
    ("SubunitManage", "manage subunits", TokenPermission::SubunitManage),
    ("EnforcementOperations", "bailiffs only", TokenPermission::EnforcementOperations),
];

const PERSON_PERMISSIONS: [(&str, &str, PersonPermission); 6] = [
    ("InvoiceRead", "read invoices", PersonPermission::InvoiceRead),
    ("InvoiceWrite", "send invoices", PersonPermission::InvoiceWrite),
    ("Introspection", "view all sending sessions", PersonPermission::Introspection),
    ("CredentialsRead", "view permissions", PersonPermission::CredentialsRead),
    ("CredentialsManage", "manage permissions", PersonPermission::CredentialsManage),
    ("SubunitManage", "manage subunits", PersonPermission::SubunitManage),
];

#[cfg(test)]
mod tests;
