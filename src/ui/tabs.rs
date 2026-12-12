//! The other tabs.

use ksef_rs::limits::RateLimit;
use ksef_rs::session::SessionType;
use ksef_rs::tokens::TokenStatus;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Style, Stylize as _};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

use super::{ACCENT, BAD, DIM, GOOD, WARN, col, empty_text, input_spans, level_style, num, panel, scrolled, table};
use crate::access::Capability;
use crate::app::{App, List, PermissionsView, grantee};
use crate::backend::SendState;
use crate::grants::Grant;
use crate::text::{clean, clock, datetime, fit, group};

pub fn no_access(f: &mut Frame<'_>, app: &App, area: Rect, cap: Capability) {
    let has = app.session.as_ref().map(|s| s.access.describe()).unwrap_or_default();
    let lines = vec![
        Line::default(),
        Line::from(vec![
            app.tab.label().bold(),
            " needs the ".into(),
            cap.any_of().join(" or ").bold(),
            " permission.".into(),
        ]),
        Line::default(),
        Line::styled(format!("This session has: {has}"), DIM),
        Line::styled("Log in with a token or certificate that has it, or ask the owner to grant it.", DIM),
    ];
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }).block(panel("No access", false)), area);
}

fn status_style(code: i32) -> Style {
    match code {
        200 => GOOD,
        300.. => BAD,
        _ => WARN,
    }
}

pub fn send(f: &mut Frame<'_>, app: &mut App, area: Rect) {
    let s = &mut app.send;
    let [top, body, detail] =
        Layout::vertical([Constraint::Length(4), Constraint::Min(4), Constraint::Length(7)]).areas(area);

    let mut path = vec![Span::styled("File or directory  ", DIM)];
    path.extend(input_spans(s.path.text(), s.path.cursor, s.editing, false, usize::from(top.width).saturating_sub(24)));
    let on = |b: bool| if b { Style::new().fg(ACCENT).bold() } else { DIM };
    let mode = Line::from(vec![
        Span::styled("Session            ", DIM),
        Span::styled("online", on(!s.batch)),
        Span::styled(" / ", DIM),
        Span::styled("batch", on(s.batch)),
        Span::styled("     Issued offline  ", DIM),
        if s.offline { Span::styled("yes", WARN) } else { "no".into() },
    ]);
    f.render_widget(Paragraph::new(vec![Line::from(path), mode]).block(panel("Send invoices", s.editing)), top);

    let cols = [
        col("File", Constraint::Fill(2)),
        col("Number", Constraint::Fill(2)),
        col("Buyer", Constraint::Fill(2)),
        num("Total", 16),
        col("Status", Constraint::Fill(3)),
    ];
    let mut block = panel("Files", !s.editing);
    if let Some(session) = &s.session {
        block = block.title_bottom(Line::styled(format!(" session {session} "), DIM));
    }
    let empty = empty_text(s.loading, s.error.as_deref(), "Press p and enter a path to FA(3) XML files.");
    let files = &s.files;
    table(f, body, block, &cols, (files.len(), s.sel), &mut s.offset, empty, |i| {
        let x = &files[i];
        let file = x.path.file_name().unwrap_or_default().to_string_lossy();
        vec![
            Span::raw(clean(&file)),
            Span::raw(x.number.clone()),
            Span::raw(x.buyer.clone()),
            Span::raw(group_total(&x.total)),
            match (&x.state, &x.form) {
                (SendState::Ready, Err(e)) => Span::styled(e.clone(), BAD),
                (SendState::Ready, Ok(form)) => Span::styled(format!("ready, {}", form.system_code), DIM),
                (SendState::Sending, _) => Span::styled("sending…", WARN),
                (SendState::Processing, _) => Span::styled("KSeF is processing…", WARN),
                (SendState::Accepted(n), _) => Span::styled(format!("✔ {n}"), GOOD),
                (SendState::Rejected(e), _) => Span::styled(format!("✘ {e}"), BAD),
                (SendState::Unknown(e), _) => Span::styled(format!("? {e}"), WARN),
            },
        ]
    });

    // Rejection reasons are long: show the selected one in full.
    let text = match (s.files.get(s.sel).map(|x| &x.state), &s.error) {
        (Some(SendState::Rejected(e)), _) => Line::styled(e.clone(), BAD),
        (Some(SendState::Unknown(e)), _) => {
            Line::styled(format!("Result unknown: {e}. Check the Sessions tab before sending it again."), WARN)
        }
        (Some(SendState::Accepted(n)), _) => Line::raw(format!("KSeF number {n}")),
        (Some(_), Some(e)) => Line::styled(e.clone(), BAD),
        _ => Line::default(),
    };
    f.render_widget(Paragraph::new(text).wrap(Wrap { trim: true }).block(panel("Result", false)), detail);
}

fn group_total(total: &str) -> String {
    total.split_once(' ').map_or_else(|| group(total), |(n, c)| format!("{} {c}", group(n)))
}

pub fn sessions(f: &mut Frame<'_>, app: &mut App, area: Rect) {
    let tab = &mut app.sessions;
    if let Some(open) = &mut tab.open {
        let mut title = Line::from(Span::raw(clean(&open.reference)).bold());
        if let Some(s) = &open.status {
            title.push_span(Span::styled(
                format!("  {} {}", s.status.code, clean(&s.status.description)),
                status_style(s.status.code),
            ));
            let n = |v: Option<u32>| v.unwrap_or_default();
            let counts =
                format!("  {} accepted, {} rejected", n(s.successful_invoice_count), n(s.failed_invoice_count));
            title.push_span(Span::styled(counts, DIM));
        }
        let [list, detail] = Layout::vertical([Constraint::Min(4), Constraint::Length(6)]).areas(area);
        let cols = [
            num("#", 5),
            col("Number", Constraint::Fill(2)),
            col("KSeF number", Constraint::Length(36)),
            col("Status", Constraint::Fill(3)),
        ];
        let inv = &mut open.invoices;
        let empty = empty_text(inv.loading, inv.error.as_deref(), "No invoices in this session.");
        let rows = &inv.rows;
        table(f, list, panel(title, true), &cols, (rows.len(), inv.sel), &mut inv.offset, empty, |i| {
            let x = &rows[i];
            vec![
                Span::raw(x.ordinal_number.to_string()),
                Span::raw(clean(x.invoice_number.as_deref().unwrap_or("-"))),
                Span::raw(clean(x.ksef_number.as_deref().unwrap_or("-"))),
                Span::styled(clean(&x.status.description), status_style(x.status.code)),
            ]
        });
        let text = inv.selected().map(|x| {
            let details = x.status.details.iter().map(|d| clean(d)).collect::<Vec<_>>().join(" ");
            vec![
                Line::styled(
                    format!("{} {}", x.status.code, clean(&x.status.description)),
                    status_style(x.status.code),
                ),
                Line::raw(details),
            ]
        });
        let paragraph = Paragraph::new(text.unwrap_or_default()).wrap(Wrap { trim: true });
        f.render_widget(paragraph.block(panel("Status", false)), detail);
        return;
    }
    let online = tab.kind == SessionType::Online;
    let on = |b: bool| if b { Style::new().bold() } else { DIM };
    let title = Line::from(vec![Span::styled("Online", on(online)), " / ".into(), Span::styled("Batch", on(!online))]);
    let cols = [
        col("Created", Constraint::Length(16)),
        col("Reference", Constraint::Length(38)),
        num("Sent", 6),
        num("OK", 6),
        num("Failed", 6),
        col("Status", Constraint::Fill(1)),
    ];
    let l = &mut tab.list;
    let empty = empty_text(l.loading, l.error.as_deref(), "No sessions yet.");
    let rows = &l.rows;
    table(f, area, panel(title, true), &cols, (rows.len(), l.sel), &mut l.offset, empty, |i| {
        let s = &rows[i];
        let failed = s.failed_invoice_count;
        vec![
            Span::raw(datetime(s.date_created)),
            Span::raw(clean(&s.reference_number)),
            Span::raw(s.total_invoice_count.to_string()),
            Span::raw(s.successful_invoice_count.to_string()),
            Span::styled(failed.to_string(), if failed > 0 { BAD } else { DIM }),
            Span::styled(clean(&s.status.description), status_style(s.status.code)),
        ]
    });
}

pub fn tokens(f: &mut Frame<'_>, app: &mut App, area: Rect) {
    let l = &mut app.tokens;
    let wide = area.width >= 120;
    let mut cols = vec![
        col("Description", Constraint::Fill(2)),
        col("Permissions", Constraint::Fill(3)),
        col("Valid until", Constraint::Length(16)),
        col("Status", Constraint::Length(16)),
    ];
    if wide {
        cols.extend([col("Created", Constraint::Length(16)), col("Last used", Constraint::Length(16))]);
    }
    let empty = empty_text(l.loading, l.error.as_deref(), "No KSeF tokens. Press a to create one.");
    let rows = &l.rows;
    table(f, area, panel("KSeF tokens", true), &cols, (rows.len(), l.sel), &mut l.offset, empty, |i| {
        let t = &rows[i];
        let permissions: Vec<_> = t.requested_permissions.iter().map(|p| clean(&p.raw_code)).collect();
        let style = match t.status.code {
            TokenStatus::Active => GOOD,
            TokenStatus::Pending | TokenStatus::NotYetActive | TokenStatus::AwaitingApproval => WARN,
            TokenStatus::Failed => BAD,
            _ => DIM,
        };
        vec![
            Span::raw(clean(&t.description)),
            Span::raw(permissions.join(", ")),
            Span::raw(datetime(t.valid_to)),
            Span::styled(clean(&t.status.raw_code), style),
            Span::raw(datetime(t.date_created)),
            Span::raw(t.last_use_date.map_or("never".to_owned(), datetime)),
        ]
    });
}

pub fn permissions(f: &mut Frame<'_>, app: &mut App, area: Rect) {
    let p = &mut app.permissions;
    let mut title = Line::default();
    for (view, label) in [
        (PermissionsView::Own, "Mine"),
        (PermissionsView::Granted, "Granted by us"),
        (PermissionsView::Received, "Granted to us"),
    ] {
        title.push_span(Span::styled(label, if view == p.view { Style::new().bold() } else { DIM }));
        title.push_span(Span::styled("  ", DIM));
    }
    let block = panel(title, true);
    if p.view != PermissionsView::Own {
        let l = if p.view == PermissionsView::Granted { &mut p.granted } else { &mut p.received };
        return grants(f, area, block, l);
    }
    let [top, body] =
        Layout::vertical([Constraint::Length(if p.owner.is_empty() { 0 } else { 4 }), Constraint::Min(0)]).areas(area);
    if !p.owner.is_empty() {
        let text = p.owner.iter().map(|s| clean(s)).collect::<Vec<_>>().join(", ");
        f.render_widget(Paragraph::new(text).wrap(Wrap { trim: true }).block(panel("As the owner", false)), top);
    }
    let cols = [
        col("Permission", Constraint::Length(28)),
        col("Context", Constraint::Length(24)),
        col("Description", Constraint::Fill(1)),
        col("Since", Constraint::Length(16)),
        col("State", Constraint::Length(10)),
    ];
    let l = &mut p.own;
    let empty = empty_text(l.loading, l.error.as_deref(), "No permissions granted to this login separately.");
    let rows = &l.rows;
    table(f, body, block, &cols, (rows.len(), l.sel), &mut l.offset, empty, |i| {
        let x = &rows[i];
        let context = x.context_identifier.as_ref().and_then(|c| c.get("value")).and_then(|v| v.as_str());
        vec![
            Span::raw(clean(&x.permission_scope)),
            Span::raw(clean(context.unwrap_or("-"))),
            Span::raw(clean(&x.description)),
            Span::raw(datetime(x.start_date)),
            state(Some(&x.permission_state)),
        ]
    });
}

fn state(s: Option<&str>) -> Span<'static> {
    let s = clean(s.unwrap_or("Active"));
    let style = if s == "Active" { GOOD } else { DIM };
    Span::styled(s, style)
}

fn grants(f: &mut Frame<'_>, area: Rect, block: ratatui::widgets::Block<'_>, l: &mut List<Grant>) {
    let cols = [
        col("Who", Constraint::Fill(3)),
        col("Permission", Constraint::Length(28)),
        col("Description", Constraint::Fill(2)),
        col("Since", Constraint::Length(16)),
        col("State", Constraint::Length(10)),
    ];
    let empty = empty_text(l.loading, l.error.as_deref(), "No permissions.");
    let rows = &l.rows;
    table(f, area, block, &cols, (rows.len(), l.sel), &mut l.offset, empty, |i| {
        let g = &rows[i];
        let delegate = if g.can_delegate { " (can delegate)" } else { "" };
        vec![
            Span::raw(grantee(g)),
            Span::raw(format!("{}{delegate}", clean(&g.permission_scope))),
            Span::raw(clean(&g.description)),
            Span::raw(datetime(g.start_date)),
            state(g.permission_state.as_deref()),
        ]
    });
}

pub fn account(f: &mut Frame<'_>, app: &mut App, area: Rect) {
    let [top, body] = Layout::vertical([Constraint::Length(8), Constraint::Min(0)]).areas(area);
    let [limits_area, sessions_area] = Layout::horizontal([Constraint::Length(52), Constraint::Min(0)]).areas(body);

    if let Some(s) = &app.session {
        let width = usize::from(top.width).saturating_sub(18);
        let lines: Vec<Line<'_>> = [
            ("Context", format!("{} {}", s.context.type_name(), s.context.value())),
            ("Logged in as", format!("{} ({})", s.access.subject, s.access.method)),
            ("Permissions", s.access.describe()),
            ("API", s.env.api_base_url()),
            ("Local archive", format!("{} ({} invoices)", s.archive.display(), app.invoices.archived.len())),
        ]
        .into_iter()
        .map(|(k, v)| Line::from(vec![Span::styled(format!("{k:<14}"), DIM), Span::raw(fit(&v, width))]))
        .collect();
        f.render_widget(Paragraph::new(lines).block(panel("Session", false)), top);
    }

    let lines = match &app.account.limits {
        None => vec![Line::styled("Loading…", DIM)],
        Some(Err(e)) => vec![Line::styled(e.clone(), BAD)],
        Some(Ok((r, c))) => {
            let row = |name: &str, l: &RateLimit| {
                let v = |x: Option<u32>| x.map_or("-".to_owned(), |x| x.to_string());
                Line::raw(format!(
                    "{name:<20}{:>6}{:>8}{:>8}",
                    v(l.second_limit()),
                    v(l.minute_limit()),
                    v(l.hour_limit())
                ))
            };
            let mut lines =
                vec![Line::styled(format!("{:<20}{:>6}{:>8}{:>8}", "Requests per", "sec", "min", "hour"), DIM)];
            for (name, l) in [
                ("invoice search", &r.invoice_metadata),
                ("bulk export", &r.invoice_export),
                ("invoice download", &r.invoice_download),
                ("invoice sending", &r.invoice_send),
                ("online sessions", &r.online_session),
                ("batch sessions", &r.batch_session),
                ("session list", &r.session_list),
                ("other", &r.other),
            ] {
                lines.push(row(name, l));
            }
            lines.push(Line::default());
            for (name, l) in [("online session", &c.online_session), ("batch session", &c.batch_session)] {
                lines.push(Line::raw(format!(
                    "{name:<20}{} invoices, {} MB each",
                    l.max_invoices, l.max_invoice_size_mb
                )));
            }
            lines
        }
    };
    scrolled(f, limits_area, panel("KSeF limits", false), lines, 0);

    let cols = [
        col("Since", Constraint::Length(16)),
        col("Method", Constraint::Fill(1)),
        col("Valid until", Constraint::Length(16)),
        col("", Constraint::Length(7)),
    ];
    let l = &mut app.account.sessions;
    let empty = empty_text(l.loading, l.error.as_deref(), "No active logins.");
    let rows = &l.rows;
    let block = panel("Active logins", true);
    table(f, sessions_area, block, &cols, (rows.len(), l.sel), &mut l.offset, empty, |i| {
        let s = &rows[i];
        vec![
            Span::raw(datetime(s.start_date)),
            Span::raw(clean(&s.authentication_method_info.display_name)),
            Span::raw(s.refresh_token_valid_until.map_or("-".to_owned(), datetime)),
            if s.is_current { Span::styled("current", GOOD) } else { Span::raw("") },
        ]
    });
}

pub fn log(f: &mut Frame<'_>, app: &mut App, area: Rect) {
    let lines: Vec<Line<'_>> = app
        .log
        .iter()
        .map(|l| {
            Line::from(vec![
                Span::styled(format!("{}  ", clock(l.at)), DIM),
                Span::styled(l.text.clone(), level_style(l.level)),
            ])
        })
        .collect();
    app.log_scroll = scrolled(f, area, panel("Log", true), lines, app.log_scroll);
}
