use std::sync::Arc;

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::invoices::{Document, Source};
use super::*;
use crate::access::{Access, fake_jwt};
use crate::backend::{FetchedXml, SyncReport};
use crate::store::{Role, sample_metadata};

fn info(env: Environment, permissions: &[&str]) -> SessionInfo {
    SessionInfo {
        env,
        context: ksef_rs::ContextIdentifier::Nip("5260250274".into()),
        access: Access::from_jwt(&fake_jwt(permissions)),
        sandbox: false,
        archive: "/tmp/archive".into(),
        cached: Default::default(),
        archived: Default::default(),
        checkpoints: Default::default(),
    }
}

fn logged_in(env: Environment, permissions: &[&str]) -> App {
    let mut app = App::new(Vec::new());
    let mut info = info(env, permissions);
    info.access.method = "Token".into();
    app.logged_in(info);
    app
}

fn press(app: &mut App, code: KeyCode) -> Vec<Cmd> {
    app.on_key(code.into())
}

fn type_text(app: &mut App, s: &str) {
    for c in s.chars() {
        press(app, KeyCode::Char(c));
    }
}

fn page(numbers: &[u32], has_more: bool) -> ksef_rs::invoices::InvoiceMetadataPage {
    let invoices: Vec<_> = numbers.iter().map(|n| sample_metadata(*n, "ACME", f64::from(*n))).collect();
    serde_json::from_value(serde_json::json!({ "hasMore": has_more, "isTruncated": false, "invoices": invoices }))
        .unwrap()
}

fn show_invoices(app: &mut App, numbers: &[u32], has_more: bool) {
    // Issue dates put the samples outside the default 30 days; the server decides here.
    let event = Event::Invoices { role: Role::Received, seq: 1, page: 0, result: Ok(page(numbers, has_more)) };
    app.on_event(0, event);
}

fn outgoing(name: &str, state: SendState) -> Outgoing {
    Outgoing {
        path: name.into(),
        xml: Arc::new(name.as_bytes().to_vec()),
        hash: name.into(),
        form: Ok(ksef_rs::FormCode::fa3()),
        number: name.into(),
        seller_nip: "5260250274".into(),
        buyer: "B".into(),
        total: "1.00 PLN".into(),
        state,
    }
}

fn screen(app: &mut App, w: u16, h: u16) -> String {
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| crate::ui::draw(f, app)).unwrap();
    let buffer = t.backend().buffer().clone();
    buffer.content.chunks(w.into()).map(|r| r.iter().map(|c| c.symbol()).collect::<String>() + "\n").collect()
}

#[test]
fn login_loads_received_invoices() {
    let mut app = App::new(Vec::new());
    let cmds = app.logged_in(info(Environment::Test, &["InvoiceRead"]));
    assert!(cmds.iter().any(|c| matches!(c, Cmd::QueryInvoices { role: Role::Received, page: 0, .. })));
    assert_eq!(app.tab, Tab::Invoices);
}

#[test]
fn session_without_invoice_access_starts_elsewhere_and_is_gated() {
    let mut app = App::new(Vec::new());
    let cmds = app.logged_in(info(Environment::Test, &["CredentialsRead"]));
    assert!(!cmds.iter().any(|c| matches!(c, Cmd::QueryInvoices { .. })), "no request that must fail");
    assert_eq!(app.tab, Tab::Tokens);
    assert!(press(&mut app, KeyCode::Char('1')).is_empty());
    assert!(press(&mut app, KeyCode::Char('r')).is_empty(), "keys of a forbidden tab do nothing");
    assert!(screen(&mut app, 100, 30).contains("InvoiceRead"));
    // May see permissions, may not grant them.
    press(&mut app, KeyCode::Char('5'));
    press(&mut app, KeyCode::Char('a'));
    assert!(app.modal.is_none());
}

#[test]
fn results_of_a_previous_login_are_ignored() {
    let mut app = logged_in(Environment::Test, &["Owner"]);
    show_invoices(&mut app, &[1], false);
    app.ask_logout();
    let cmds = press(&mut app, KeyCode::Char('y'));
    assert!(matches!(cmds[..], [Cmd::Logout]));
    assert!(app.session.is_none() && app.epoch == 1);
    show_invoices(&mut app, &[2], false); // epoch 0
    assert!(app.invoices.view().rows.is_empty());
}

#[test]
fn pages_are_appended_without_duplicates() {
    let mut app = logged_in(Environment::Test, &["Owner"]);
    show_invoices(&mut app, &[1, 2], true);
    let cmds = press(&mut app, KeyCode::Char('n'));
    let [Cmd::QueryInvoices { seq, page: 1, .. }] = cmds[..] else { panic!("expected the second page") };
    app.on_event(0, Event::Invoices { role: Role::Received, seq, page: 1, result: Ok(page(&[2, 3], false)) });
    assert_eq!(app.invoices.view().visible.len(), 3);
    assert_eq!(app.invoices.view().next_page, None);
}

#[test]
fn a_late_answer_to_an_old_search_is_ignored() {
    let mut app = logged_in(Environment::Test, &["Owner"]);
    app.invoices.set_filters(Default::default()); // seq 2
    show_invoices(&mut app, &[1], false); // seq 1
    assert!(app.invoices.view().rows.is_empty() && app.invoices.view().loading);
}

#[test]
fn failed_search_keeps_the_archive_on_screen() {
    let mut i = info(Environment::Test, &["Owner"]);
    let mut m = sample_metadata(1, "ACME", 5.0);
    m.invoicing_date = Timestamp::now();
    i.cached.entry(Role::Received).or_default().insert(m.ksef_number.clone(), m);
    let mut app = App::new(Vec::new());
    app.logged_in(i);
    let failure = Failure { message: "KSeF rate limit reached".into(), expired: false };
    app.on_event(0, Event::Invoices { role: Role::Received, seq: 1, page: 0, result: Err(failure) });
    assert_eq!(app.invoices.view().rows.len(), 1);
    assert_eq!(app.invoices.view().source, Source::Archive);
    let s = screen(&mut app, 100, 30);
    assert!(s.contains("rate limit") && s.contains("FV/1/2026"));
}

#[test]
fn local_search_matches_amounts_as_displayed() {
    let mut app = logged_in(Environment::Test, &["Owner"]);
    show_invoices(&mut app, &[1, 22], false);
    press(&mut app, KeyCode::Char('/'));
    type_text(&mut app, "22,00");
    assert_eq!(app.invoices.view().visible.len(), 1);
    // Shortcut letters are text while searching.
    type_text(&mut app, "q");
    assert_eq!(app.invoices.view().visible.len(), 0);
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.invoices.view().visible.len(), 2);
}

#[test]
fn preview_costs_no_request_unless_archived() {
    let mut app = logged_in(Environment::Test, &["Owner"]);
    show_invoices(&mut app, &[1, 2], false);
    assert!(press(&mut app, KeyCode::Down).is_empty());
    let number = app.invoices.current().unwrap().ksef_number.clone();
    app.invoices.archived.insert(number);
    assert!(matches!(app.load_preview()[..], [Cmd::FetchInvoice { .. }]));
    assert!(app.load_preview().is_empty(), "requested only once");
}

#[test]
fn a_failed_download_can_be_retried() {
    let mut app = logged_in(Environment::Test, &["Owner"]);
    show_invoices(&mut app, &[1], false);
    let cmds = press(&mut app, KeyCode::Enter);
    let [Cmd::FetchInvoice { ksef_number, .. }] = &cmds[..] else { panic!("expected a download") };
    let failure = Failure { message: "timeout".into(), expired: false };
    app.on_event(0, Event::InvoiceXml { ksef_number: ksef_number.clone(), result: Err(failure) });
    press(&mut app, KeyCode::Esc);
    assert!(matches!(press(&mut app, KeyCode::Enter)[..], [Cmd::FetchInvoice { .. }]));
}

#[test]
fn production_needs_the_nip_typed_before_sending() {
    let mut app = logged_in(Environment::Production, &["Owner"]);
    app.tab = Tab::Send;
    app.send.files = vec![outgoing("a", SendState::Ready)];
    press(&mut app, KeyCode::Char('s'));
    assert!(press(&mut app, KeyCode::Enter).is_empty(), "Enter alone must not send");
    assert!(press(&mut app, KeyCode::Char('y')).is_empty());
    press(&mut app, KeyCode::Backspace);
    type_text(&mut app, "5260250274");
    assert!(matches!(press(&mut app, KeyCode::Enter)[..], [Cmd::Send { .. }]));
}

#[test]
fn only_unsent_files_are_sent_and_results_land_on_the_right_rows() {
    let mut app = logged_in(Environment::Test, &["Owner"]);
    app.tab = Tab::Send;
    let sent = SendState::Accepted("X".into());
    app.send.files = vec![
        outgoing("a", sent.clone()),
        outgoing("b", SendState::Ready),
        outgoing("c", SendState::Unknown("timeout".into())),
        outgoing("d", SendState::Ready),
    ];
    press(&mut app, KeyCode::Char('s'));
    let cmds = press(&mut app, KeyCode::Char('y'));
    let [Cmd::Send { files, .. }] = &cmds[..] else { panic!("expected sending") };
    assert_eq!(files.iter().map(|f| f.number.as_str()).collect::<Vec<_>>(), ["b", "d"]);
    app.on_event(0, Event::SendState { index: 1, state: SendState::Accepted("D".into()) });
    assert_eq!(app.send.files[3].state, SendState::Accepted("D".into()));
    assert!(matches!(press(&mut app, KeyCode::Char('q'))[..], []), "quitting while sending asks first");
    app.modal = None;
    app.on_event(0, Event::SendDone(Ok(())));
    // Loading the directory again must not allow a duplicate.
    let again = ["a", "b", "c", "d"].map(|n| outgoing(n, SendState::Ready)).to_vec();
    app.on_event(0, Event::Files(Ok(again)));
    let ready = app.send.files.iter().filter(|f| f.state == SendState::Ready).count();
    assert_eq!((ready, &app.send.files[0].state), (1, &sent));
}

#[test]
fn files_that_are_not_invoices_block_sending() {
    let mut app = logged_in(Environment::Test, &["Owner"]);
    app.tab = Tab::Send;
    app.send.files = vec![outgoing("a", SendState::Ready)];
    app.send.files[0].form = Err("not an invoice".into());
    press(&mut app, KeyCode::Char('s'));
    assert!(app.modal.is_none());
}

#[test]
fn new_token_is_not_lost_by_one_escape() {
    let mut app = logged_in(Environment::Test, &["Owner"]);
    let t = serde_json::from_value(serde_json::json!({"referenceNumber": "R", "token": "SECRET"})).unwrap();
    app.on_event(0, Event::TokenGenerated(Ok(t)));
    press(&mut app, KeyCode::Esc);
    assert!(screen(&mut app, 100, 30).contains("SECRET"));
    assert!(matches!(&press(&mut app, KeyCode::Char('y'))[..], [Cmd::Copy { text, .. }] if text.as_str() == "SECRET"));
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Esc);
    assert!(app.modal.is_none());
    assert!(app.log.iter().all(|l| !l.text.contains("SECRET")), "the log never has secrets");
}

#[test]
fn generate_token_form_builds_the_request() {
    let mut app = logged_in(Environment::Test, &["Owner"]);
    app.tab = Tab::Tokens;
    press(&mut app, KeyCode::Char('a'));
    type_text(&mut app, "erp");
    press(&mut app, KeyCode::Enter);
    assert!(app.modal.is_some(), "description is too short");
    type_text(&mut app, " system");
    let cmds = press(&mut app, KeyCode::Enter);
    let [Cmd::GenerateToken(r)] = &cmds[..] else { panic!("expected a request") };
    assert_eq!((r.description.as_str(), &r.permissions[..]), ("erp system", &[TokenPermission::InvoiceRead][..]));
}

#[test]
fn granting_asks_for_confirmation() {
    let mut app = logged_in(Environment::Test, &["Owner"]);
    app.tab = Tab::Permissions;
    press(&mut app, KeyCode::Char('A'));
    for text in ["5260250274", "Biuro", "accounting"] {
        type_text(&mut app, text);
        press(&mut app, KeyCode::Tab);
    }
    assert!(press(&mut app, KeyCode::Enter).is_empty());
    assert!(matches!(app.modal, Some(Modal::Confirm(_))));
    assert!(matches!(press(&mut app, KeyCode::Char('y'))[..], [Cmd::GrantEntity(_)]));
}

#[test]
fn login_form_validates_and_clears_the_token() {
    let mut app = App::new(Vec::new());
    press(&mut app, KeyCode::Enter);
    app.login.form.set_text("context", "5260250274");
    assert!(press(&mut app, KeyCode::Enter).is_empty());
    assert!(app.login.error.as_ref().unwrap().contains("token"));
    app.login.form.focus_on("token");
    app.on_paste("SECRET\n");
    assert!(!screen(&mut app, 100, 30).contains("SECRET"));
    app.login.form.set_text("save", "acme");
    assert!(matches!(press(&mut app, KeyCode::Enter)[..], [Cmd::Login(_)]));
    let profile = app.save_profile.clone().unwrap();
    assert!(!toml::to_string(&profile).unwrap().contains("SECRET"));
    app.logged_in(info(Environment::Test, &["Owner"]));
    assert_eq!(app.login.form.value("token"), "");
}

#[test]
fn a_profile_with_a_typo_does_not_select_production() {
    let p = |env: &str| Profile {
        name: "x".into(),
        env: env.into(),
        context: "5260250274".into(),
        token_env: None,
        token_command: None,
        cert: None,
        key: None,
    };
    let mut app = App::new(vec![p("tets"), p("prod")]);
    app.use_profile(0);
    assert_eq!(app.login.form.selected("env"), 0);
    app.use_profile(1);
    assert_eq!(app.login.form.selected("env"), 2);
}

#[test]
fn sync_continues_from_the_exact_checkpoint() {
    let mut app = logged_in(Environment::Test, &["Owner"]);
    let at: Timestamp = "2026-02-01T10:20:30.123456Z".parse().unwrap();
    let report = SyncReport { checkpoint: Some(at), ..SyncReport::default() };
    app.on_event(
        0,
        Event::SyncDone { role: Role::Received, result: Ok(report), cached: None, archived: Default::default() },
    );
    press(&mut app, KeyCode::Char('S'));
    let cmds = press(&mut app, KeyCode::Enter);
    assert!(matches!(cmds[..], [Cmd::Sync { role: Role::Received, from }] if from == at));
}

/// Draws every screen and dialog in several sizes, with an invoice that tries
/// to mess with the terminal.
#[test]
fn everything_renders_and_stays_harmless() {
    let evil = "EVIL\u{1b}[2J\u{202e}\u{7}".repeat(30);
    for (w, h) in [(40, 10), (60, 16), (80, 24), (200, 60)] {
        let mut app = App::new(Vec::new());
        screen(&mut app, w, h);
        app = logged_in(Environment::Production, &["Owner"]);
        let mut p = page(&[1, 2, 3], true);
        for m in &mut p.invoices {
            m.invoice_number = evil.clone();
            m.seller.name = Some(evil.clone());
        }
        app.on_event(0, Event::Invoices { role: Role::Received, seq: 1, page: 0, result: Ok(p) });
        app.send.files = vec![outgoing("a", SendState::Rejected(clean(&evil)))];
        let mut seen = String::new();
        for tab in Tab::ALL {
            app.tab = tab;
            app.send.editing = false;
            seen += &screen(&mut app, w, h);
            press(&mut app, KeyCode::Char('?'));
            seen += &screen(&mut app, w, h);
            app.modal = None;
            for key in ['f', 'S', 'c', 'a', 'A', 's', 'x'] {
                press(&mut app, KeyCode::Char(key));
                seen += &screen(&mut app, w, h);
                app.modal = None;
                app.invoices.open = None;
            }
        }
        app.tab = Tab::Invoices;
        press(&mut app, KeyCode::Enter);
        let number = app.invoices.current().unwrap().ksef_number.clone();
        let xml = format!(
            "<Faktura><Podmiot1><DaneIdentyfikacyjne><Nazwa>{0}</Nazwa></DaneIdentyfikacyjne></Podmiot1>\
             <Fa><P_2>{0}</P_2><P_15>1</P_15><FaWiersz><P_7>{0}</P_7></FaWiersz>\
             <DodatkowyOpis><Klucz>{0}</Klucz><Wartosc>{0}</Wartosc></DodatkowyOpis></Fa></Faktura>",
            "EVIL&#x202E; ".repeat(30)
        );
        app.on_event(
            0,
            Event::InvoiceXml { ksef_number: number.clone(), result: Ok(FetchedXml { xml, verified: false }) },
        );
        assert!(matches!(app.invoices.documents[&number], Document::Ready { doc: Ok(_), .. }));
        for key in [KeyCode::End, KeyCode::Char('v'), KeyCode::End, KeyCode::Char('v'), KeyCode::Esc] {
            press(&mut app, key);
            seen += &screen(&mut app, w, h);
        }
        assert!(!seen.chars().any(|c| (c.is_control() && c != '\n') || c == '\u{202e}'));
    }
}
