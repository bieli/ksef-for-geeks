//! Rendering. Reads the state, changes nothing but scroll offsets.

mod invoices;
mod modals;
mod tabs;

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize as _};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Cell, Clear, Paragraph, Row, Table, Wrap};

use crate::app::form::{Form, Input};
use crate::app::{App, Level, PermissionsView, Tab};
use crate::text::{clean, fit};
use ksef_rs::Environment;

// Only the 16 ANSI colours, so the terminal theme stays in charge.
pub(crate) const ACCENT: Color = Color::Cyan;
pub(crate) const DIM: Style = Style::new().fg(Color::DarkGray);
pub(crate) const BAD: Style = Style::new().fg(Color::Red);
pub(crate) const GOOD: Style = Style::new().fg(Color::Green);
pub(crate) const WARN: Style = Style::new().fg(Color::Yellow);

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const MIN_SIZE: (u16, u16) = (60, 16);

pub fn draw(f: &mut Frame<'_>, app: &mut App) {
    let area = f.area();
    if area.width < MIN_SIZE.0 || area.height < MIN_SIZE.1 {
        let text = format!("Please enlarge the terminal to at least {}x{}", MIN_SIZE.0, MIN_SIZE.1);
        f.render_widget(Paragraph::new(text).wrap(Wrap { trim: true }), area);
        return;
    }
    let [header, body, status, footer] =
        Layout::vertical([Constraint::Length(2), Constraint::Min(0), Constraint::Length(1), Constraint::Length(1)])
            .areas(area);
    draw_header(f, app, header);
    if app.session.is_none() {
        draw_login(f, app, body);
    } else if let Some(cap) = app.tab.capability().filter(|c| !app.can(*c)) {
        tabs::no_access(f, app, body, cap);
    } else {
        match app.tab {
            Tab::Invoices => invoices::draw(f, app, body),
            Tab::Send => tabs::send(f, app, body),
            Tab::Sessions => tabs::sessions(f, app, body),
            Tab::Tokens => tabs::tokens(f, app, body),
            Tab::Permissions => tabs::permissions(f, app, body),
            Tab::Account => tabs::account(f, app, body),
            Tab::Log => tabs::log(f, app, body),
        }
    }
    draw_status(f, app, status);
    draw_hints(f, &hints(app), footer);
    modals::draw(f, app);
}

fn env_badge(env: &Environment) -> Span<'static> {
    let style = match env {
        Environment::Production => Style::new().fg(Color::White).bg(Color::Red).bold(),
        Environment::Demo => Style::new().fg(Color::Black).bg(Color::Yellow),
        _ => Style::new().fg(Color::Black).bg(Color::Green),
    };
    Span::styled(format!(" {env} "), style)
}

fn draw_header(f: &mut Frame<'_>, app: &App, area: Rect) {
    let mut line = Line::from(vec![Span::styled(" KSeF For Geeks ", Style::new().fg(ACCENT).bold()), " ".into()]);
    if let Some(s) = &app.session {
        line.push_span(env_badge(&s.env));
        line.push_span(Span::raw(format!(" {} ", s.context.value())).bold());
        if s.sandbox {
            line.push_span(Span::styled("sandbox ", WARN));
        }
        line.push_span(Span::styled(format!("{} · {}", s.access.subject, s.access.describe()), DIM));
    } else {
        line.push_span(Span::styled("terminal client for the Polish National e-Invoice System", DIM));
    }
    let tabs = if app.session.is_some() {
        let mut spans = vec![Span::raw(" ")];
        for (i, t) in Tab::ALL.into_iter().enumerate() {
            let allowed = t.capability().is_none_or(|c| app.can(c));
            let style = match (t == app.tab, allowed) {
                (true, _) => Style::new().fg(Color::Black).bg(ACCENT).bold(),
                (_, false) => DIM.add_modifier(Modifier::CROSSED_OUT),
                _ => Style::new(),
            };
            spans.push(Span::styled(format!(" {} {} ", i + 1, t.label()), style));
        }
        Line::from(spans)
    } else {
        Line::default()
    };
    f.render_widget(Paragraph::new(vec![line, tabs]), area);
}

fn draw_status(f: &mut Frame<'_>, app: &App, area: Rect) {
    let mut spans = vec![Span::raw(" ")];
    if app.is_busy() {
        spans.push(Span::styled(format!("{} ", SPINNER[app.tick % SPINNER.len()]), Style::new().fg(ACCENT)));
    }
    if let Some((level, text, _)) = &app.toast {
        spans.push(Span::styled(fit(text, area.width.saturating_sub(4).into()), level_style(*level)));
    } else if let Some((role, message)) = &app.invoices.sync {
        spans.push(format!("sync {}: {message}", role.label()).into());
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

pub(crate) fn level_style(level: Level) -> Style {
    match level {
        Level::Info => Style::new(),
        Level::Ok => GOOD,
        Level::Error => BAD,
    }
}

type Hint = (&'static str, &'static str);

/// Keys for the current screen. Only what works right now.
pub fn hints(app: &App) -> Vec<Hint> {
    if app.session.is_none() {
        return match (&app.login.busy, app.login.in_form) {
            (Some(_), _) => vec![("Esc", "cancel")],
            (_, true) => vec![("↑↓", "field"), ("←→", "change"), ("Enter", "log in"), ("Esc", "back")],
            _ => vec![("↑↓", "select"), ("Enter", "open"), ("?", "help"), ("q", "quit")],
        };
    }
    let mut h: Vec<Hint> = vec![("?", "help")];
    if app.tab.capability().is_none_or(|c| app.can(c)) {
        match app.tab {
            Tab::Invoices if app.invoices.searching => return vec![("Enter", "keep"), ("Esc", "clear")],
            Tab::Invoices => invoices::hints(app, &mut h),
            Tab::Send if app.send.editing => {
                return vec![("Enter", "load file or directory"), ("Esc", "cancel"), ("Tab", "next tab")];
            }
            Tab::Send => {
                h.push(("p", "path"));
                if !app.send.files.is_empty() {
                    h.extend([
                        ("s", "send"),
                        ("t", "online/batch"),
                        ("o", "offline"),
                        ("x", "remove"),
                        ("r", "reload"),
                    ]);
                }
            }
            Tab::Sessions => match &app.sessions.open {
                Some(o) => {
                    h.extend([("u", "invoice UPO"), ("U", "session UPO"), ("y", "copy number"), ("r", "refresh")]);
                    more(&mut h, o.invoices.next.is_some());
                    h.push(("Esc", "back"));
                }
                None => {
                    h.extend([("Enter", "open"), ("t", "online/batch"), ("U", "UPO"), ("r", "refresh")]);
                    more(&mut h, app.sessions.list.next.is_some());
                }
            },
            Tab::Tokens => {
                h.extend([("a", "new token"), ("x", "revoke"), ("r", "refresh")]);
                more(&mut h, app.tokens.next.is_some());
            }
            Tab::Permissions => {
                h.push(("←→", "view"));
                if app.can(crate::access::Capability::ManageGrants) {
                    h.extend([("a", "grant to person"), ("A", "grant to company")]);
                    if app.permissions.view == PermissionsView::Granted {
                        h.push(("x", "revoke"));
                    }
                }
                h.push(("r", "refresh"));
            }
            Tab::Account => h.extend([("x", "revoke login"), ("r", "refresh")]),
            Tab::Log => h.push(("↑↓", "scroll")),
        }
    }
    h.extend([("L", "log out"), ("q", "quit")]);
    h
}

fn more(h: &mut Vec<Hint>, available: bool) {
    if available {
        h.push(("n", "next page"));
    }
}

fn draw_hints(f: &mut Frame<'_>, hints: &[Hint], area: Rect) {
    let mut spans = vec![Span::raw(" ")];
    let mut used = 1;
    for (key, label) in hints {
        used += key.chars().count() + label.chars().count() + 3;
        if used > area.width.into() {
            break;
        }
        spans.push(Span::styled(*key, Style::new().fg(ACCENT).bold()));
        spans.push(Span::styled(format!(" {label}  "), DIM));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

// --------------------------------------------------------------------- login

fn draw_login(f: &mut Frame<'_>, app: &App, area: Rect) {
    let login = &app.login;
    let [left, right] = Layout::horizontal([Constraint::Length(34), Constraint::Min(0)]).areas(area);

    let mut items: Vec<Line<'_>> = login
        .profiles
        .iter()
        .map(|p| Line::from(vec![Span::raw(clean(&p.name)), Span::styled(format!("  {}", clean(&p.env)), DIM)]))
        .collect();
    items.push(Line::from("＋ New connection"));
    items.push(Line::from(vec!["⚗ Sandbox".into(), Span::styled("  no account needed", DIM)]));
    let items: Vec<_> = items
        .into_iter()
        .enumerate()
        .map(|(i, l)| if i == login.sel { l.style(selected(!login.in_form)) } else { l })
        .collect();
    f.render_widget(Paragraph::new(items).block(panel("Connect", !login.in_form)), left);

    let mut lines = Vec::new();
    if login.in_form || login.sel == login.profiles.len() {
        lines = form_lines(&login.form, login.in_form);
    } else if let Some(p) = login.profiles.get(login.sel) {
        let how = match (&p.token_env, &p.token_command, &p.cert) {
            (Some(v), ..) => format!("KSeF token from ${v}"),
            (_, Some(c), _) => format!("KSeF token from `{c}`"),
            (_, _, Some(c)) => format!("certificate {}", c.display()),
            _ => "KSeF token, typed in".to_owned(),
        };
        for (label, value) in [("Environment", &p.env), ("Context", &p.context), ("Log in with", &how)] {
            lines.push(Line::from(vec![Span::styled(format!("{label:<14}"), DIM), clean(value).into()]));
        }
    } else {
        lines.extend(
            [
                "Creates a random company in the public KSeF TEST environment,",
                "logs in with a self-signed seal, and sends itself a few",
                "fictitious invoices, so there is something to look at.",
                "",
                "Nothing here is real. TEST data is shared between integrators,",
                "so never put real data into it.",
            ]
            .map(Line::from),
        );
    }
    if let Some(e) = &login.error {
        lines.extend([Line::default(), Line::styled(e.clone(), BAD)]);
    }
    if let Some(b) = &login.busy {
        let spin = SPINNER[app.tick % SPINNER.len()];
        lines.extend([Line::default(), Line::styled(format!("{spin} {b}"), Style::new().fg(ACCENT))]);
    }
    let block = panel("", login.in_form);
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).block(block), right);
}

// ------------------------------------------------------------------- widgets

pub(crate) fn panel<'a>(title: impl Into<Line<'a>>, active: bool) -> Block<'a> {
    let mut title = title.into();
    if title.width() > 0 {
        title.spans.insert(0, " ".into());
        title.push_span(" ");
    }
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(if active { Style::new().fg(ACCENT) } else { DIM })
        .title(title)
        .padding(ratatui::widgets::Padding::horizontal(1))
}

pub(crate) fn selected(active: bool) -> Style {
    if active { Style::new().add_modifier(Modifier::REVERSED) } else { Style::new().add_modifier(Modifier::BOLD) }
}

pub(crate) struct Col {
    title: &'static str,
    width: Constraint,
    right: bool,
}

pub(crate) const fn col(title: &'static str, width: Constraint) -> Col {
    Col { title, width, right: false }
}

pub(crate) const fn num(title: &'static str, width: u16) -> Col {
    Col { title, width: Constraint::Length(width), right: true }
}

/// What a table shows instead of rows.
pub(crate) fn empty_text(loading: bool, error: Option<&str>, nothing: &str) -> Line<'static> {
    match (error, loading) {
        (Some(e), _) => Line::styled(e.to_owned(), BAD),
        (_, true) => Line::styled("Loading…", DIM),
        _ => Line::styled(nothing.to_owned(), DIM),
    }
}

/// A table that builds only the rows on the screen.
#[allow(clippy::too_many_arguments)]
pub(crate) fn table<'a>(
    f: &mut Frame<'_>,
    area: Rect,
    mut block: Block<'_>,
    cols: &[Col],
    (len, sel): (usize, usize),
    offset: &mut usize,
    empty: Line<'_>,
    row: impl Fn(usize) -> Vec<Span<'a>>,
) {
    if len == 0 {
        f.render_widget(Paragraph::new(empty).wrap(Wrap { trim: true }).block(block), area);
        return;
    }
    block = block.title_bottom(Line::styled(format!(" {}/{len} ", sel + 1), DIM).alignment(Alignment::Right));
    let height = usize::from(block.inner(area).height.saturating_sub(1)).max(1);
    *offset = (*offset).min(sel).max((sel + 1).saturating_sub(height)).min(len.saturating_sub(height));
    let align = |c: &Col, s: Span<'a>| {
        Cell::from(Line::from(s).alignment(if c.right { Alignment::Right } else { Alignment::Left }))
    };
    let rows = (*offset..len.min(*offset + height)).map(|i| {
        let cells = row(i).into_iter().zip(cols).map(|(s, c)| align(c, s));
        Row::new(cells).style(if i == sel { selected(true) } else { Style::new() })
    });
    let header = Row::new(cols.iter().map(|c| align(c, Span::styled(c.title, DIM))));
    f.render_widget(Table::new(rows, cols.iter().map(|c| c.width)).header(header).block(block), area);
}

/// Scrollable text. Returns the clamped scroll position.
pub(crate) fn scrolled(
    f: &mut Frame<'_>,
    area: Rect,
    mut block: Block<'_>,
    lines: Vec<Line<'_>>,
    scroll: usize,
) -> usize {
    let (height, len) = (usize::from(block.inner(area).height), lines.len());
    let scroll = scroll.min(len.saturating_sub(height));
    if len > height {
        let shown = format!(" {}-{} of {len} ", scroll + 1, (scroll + height).min(len));
        block = block.title_bottom(Line::styled(shown, DIM).alignment(Alignment::Right));
    }
    let visible: Vec<_> = lines.into_iter().skip(scroll).take(height).collect();
    f.render_widget(Paragraph::new(visible).block(block), area);
    scroll
}

pub(crate) fn centered(area: Rect, width: u16, height: u16) -> Rect {
    area.centered(Constraint::Length(width.min(area.width)), Constraint::Length(height.min(area.height)))
}

pub(crate) fn popup(f: &mut Frame<'_>, area: Rect, title: &str, lines: Vec<Line<'_>>) {
    f.render_widget(Clear, area);
    let block = panel(Span::raw(title.to_owned()).bold(), true);
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).block(block), area);
}

pub(crate) fn form_lines(form: &Form, active: bool) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for (i, field) in form.fields.iter().enumerate().filter(|(_, f)| form.is_visible(f)) {
        let focused = active && i == form.focus;
        let marker = if focused { "▸ " } else { "  " };
        let label_style = if focused { Style::new().fg(ACCENT).bold() } else { Style::new() };
        let mut spans = vec![Span::styled(marker, label_style)];
        match &field.input {
            Input::Text { input, secret } => {
                spans.push(Span::styled(format!("{:<22}", field.label), label_style));
                spans.extend(input_spans(input.text(), input.cursor, focused, *secret, 40));
            }
            Input::Choice { options, selected } => {
                spans.push(Span::styled(format!("{:<22}", field.label), label_style));
                for (n, o) in options.iter().enumerate() {
                    let on = n == *selected;
                    spans.push(Span::styled(format!(" {o} "), if on { self::selected(true) } else { DIM }));
                }
            }
            Input::Check(on) => {
                spans.push(Span::styled(format!("[{}] {:<24}", if *on { "x" } else { " " }, field.label), label_style));
            }
        }
        if !field.hint.is_empty() {
            spans.push(Span::styled(format!("  {}", field.hint), DIM));
        }
        lines.push(Line::from(spans));
    }
    if let Some(e) = &form.error {
        lines.extend([Line::default(), Line::styled(e.clone(), BAD)]);
    }
    lines
}

/// The end of the text around the cursor, secrets as dots.
pub(crate) fn input_spans(text: &str, cursor: usize, focused: bool, secret: bool, width: usize) -> Vec<Span<'static>> {
    let shown: Vec<char> = if secret { vec!['•'; text.chars().count()] } else { clean_keep_len(text) };
    if !focused {
        let s: String = shown.iter().collect();
        return vec![Span::raw(fit(&s, width))];
    }
    let start = (cursor + 1).saturating_sub(width);
    let part = |a: usize, b: usize| shown.iter().take(b).skip(a).collect::<String>();
    let at = shown.get(cursor).map_or(" ".to_owned(), char::to_string);
    vec![
        Span::styled(part(start, cursor), Style::new().underlined()),
        Span::styled(at, Style::new().add_modifier(Modifier::REVERSED)),
        Span::styled(part(cursor + 1, start + width), Style::new().underlined()),
    ]
}

/// Like [`clean`], but one output character per input character.
fn clean_keep_len(s: &str) -> Vec<char> {
    s.chars().map(|c| if clean(&c.to_string()).is_empty() && c != ' ' { '·' } else { c }).collect()
}
