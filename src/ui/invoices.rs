//! Invoice list, preview and reader.

use ksef_rs::invoices::InvoiceMetadata;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Style, Stylize as _};
use ratatui::text::{Line, Span};

use super::{ACCENT, BAD, DIM, GOOD, Hint, WARN, col, empty_text, input_spans, num, panel, scrolled, table};
use crate::app::App;
use crate::app::invoices::{Document, Source, company};
use crate::backend::total_by_currency;
use crate::invoice::InvoiceDoc;
use crate::store::Role;
use crate::text::{cents, clean, clock, datetime, fit, group, money, pad};

/// Below this width the list gets the whole screen.
const SPLIT_WIDTH: u16 = 120;

pub fn hints(app: &App, h: &mut Vec<Hint>) {
    let tab = &app.invoices;
    if tab.open.is_some() {
        h.extend([("←→", "prev/next"), ("v", "XML"), ("s", "save"), ("y", "copy number")]);
        if tab.bank_account().is_some() {
            h.push(("b", "copy account"));
        }
        h.extend([("c", "QR code"), ("Esc", "back")]);
        return;
    }
    h.extend([("Enter", "read"), ("←→", "role"), ("f", "search KSeF"), ("/", "filter"), ("S", "sync")]);
    if tab.view().next_page.is_some() {
        h.push(("n", "next page"));
    }
    h.extend([("o", "sort"), ("e", "CSV"), ("r", "refresh")]);
}

pub fn draw(f: &mut Frame<'_>, app: &mut App, area: Rect) {
    if app.invoices.open.is_some() {
        return draw_reader(f, app, area);
    }
    let [roles, body] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
    draw_roles(f, app, roles);
    if area.width >= SPLIT_WIDTH {
        let [list, preview] = Layout::horizontal([Constraint::Percentage(55), Constraint::Percentage(45)]).areas(body);
        draw_list(f, app, list);
        draw_preview(f, app, preview);
    } else {
        draw_list(f, app, body);
    }
}

fn draw_roles(f: &mut Frame<'_>, app: &App, area: Rect) {
    let tab = &app.invoices;
    let mut spans = vec![Span::raw("  ")];
    for r in Role::ALL {
        let style = if r == tab.role() { Style::new().fg(ACCENT).bold().underlined() } else { DIM };
        spans.extend([Span::styled(r.label(), style), Span::raw("   ")]);
    }
    if tab.searching || !tab.search.text().is_empty() {
        spans.push(Span::styled("/", Style::new().fg(ACCENT)));
        spans.extend(input_spans(tab.search.text(), tab.search.cursor, tab.searching, false, 30));
    }
    f.render_widget(Line::from(spans), area);
}

fn draw_list(f: &mut Frame<'_>, app: &mut App, area: Rect) {
    let limit = app.account.limits.as_ref().and_then(|l| l.as_ref().ok()).map(|l| l.0.invoice_metadata);
    let tab = &mut app.invoices;
    let (role, sort, searches) = (tab.role(), tab.sort, tab.searches_last_hour());
    let (summary, filtered) = (tab.filters.summary(), !tab.search.text().is_empty());
    let archived = &tab.archived;
    let view = tab.views.entry(role).or_default();

    let mut title = Line::from(vec![Span::raw(summary).bold()]);
    title.push_span(match (view.source, view.loading) {
        (_, true) => Span::styled("  searching…", DIM),
        (Source::Archive, _) => Span::styled("  local archive", WARN),
        (Source::Live(t), _) => Span::styled(format!("  KSeF at {}", clock(t)), DIM),
    });
    let mut block = panel(title, true);
    let totals: Vec<_> = total_by_currency(view.visible.iter().map(|i| &view.rows[*i]))
        .into_iter()
        .map(|(currency, sum)| format!("{} {currency}", money(sum)))
        .collect();
    let mut bottom = format!(" sort: {}", sort.label());
    if !totals.is_empty() {
        bottom = format!(" Σ {} ·{bottom}", totals.join(" + "));
    }
    if let Some(max) = limit.and_then(|l| l.hour_limit()) {
        bottom.push_str(&format!(" · searches {searches}/{max} per hour"));
    }
    if view.truncated {
        bottom.push_str(" · ⚠ 10 000 limit, narrow the dates");
    } else if view.next_page.is_some() {
        bottom.push_str(" · more: n");
    }
    block = block.title_bottom(Line::styled(fit(&bottom, area.width.saturating_sub(16).into()) + " ", DIM));
    if let Some(e) = view.error.as_ref().filter(|_| !view.rows.is_empty()) {
        let text = fit(e, area.width.saturating_sub(8).into());
        block = block.title_top(Line::styled(format!(" {text} "), BAD).right_aligned());
    }

    let cols = [
        col("", Constraint::Length(1)),
        col("Issued", Constraint::Length(10)),
        col(if role == Role::Issued { "Buyer" } else { "Seller" }, Constraint::Fill(3)),
        col("Number", Constraint::Fill(2)),
        col("Type", Constraint::Length(6)),
        num("Gross", 14),
        col("", Constraint::Length(3)),
    ];
    let nothing = if filtered && !view.rows.is_empty() {
        "Nothing on this list matches. Press Esc to clear the filter."
    } else {
        "No invoices. Press f to change the search."
    };
    let empty = empty_text(view.loading, view.error.as_deref(), nothing);
    let (rows, visible) = (&view.rows, &view.visible);
    table(f, area, block, &cols, (visible.len(), view.sel), &mut view.offset, empty, |i| {
        let m = &rows[visible[i]];
        let read = archived.contains(&m.ksef_number);
        let style = if read { Style::new() } else { Style::new().bold() };
        vec![
            if read { Span::raw(" ") } else { Span::styled("●", Style::new().fg(ACCENT)) },
            Span::raw(m.issue_date.to_string()),
            Span::styled(clean(company(role, m)), style),
            Span::styled(clean(&m.invoice_number), style),
            Span::styled(format!("{:?}", m.invoice_type).to_uppercase(), DIM),
            Span::styled(money(cents(m.gross_amount)), if m.gross_amount < 0.0 { BAD } else { style }),
            Span::styled(clean(&m.currency), DIM),
        ]
    });
}

fn draw_preview(f: &mut Frame<'_>, app: &App, area: Rect) {
    let block = panel("Preview", false);
    let width = block.inner(area).width.into();
    let Some(m) = app.invoices.current() else {
        f.render_widget(block, area);
        return;
    };
    let lines = match app.invoices.documents.get(&m.ksef_number) {
        Some(Document::Ready { doc: Ok(d), verified, .. }) => document(d, m, *verified, width),
        other => {
            let mut lines = metadata(m, width);
            lines.push(Line::default());
            lines.push(match other {
                Some(Document::Loading) => Line::styled("Loading…", DIM),
                Some(Document::Failed(e)) => Line::styled(e.clone(), BAD),
                Some(Document::Ready { .. }) => Line::styled("No summary for this schema. Enter: read the XML", DIM),
                None => Line::styled("Enter: download and read", Style::new().fg(ACCENT)),
            });
            lines
        }
    };
    scrolled(f, area, block, lines, 0);
}

fn draw_reader(f: &mut Frame<'_>, app: &mut App, area: Rect) {
    let Some(reader) = &app.invoices.open else { return };
    let block = panel(Span::raw(reader.ksef_number.clone()).bold(), true);
    let width: usize = block.inner(area).width.into();
    let lines: Vec<Line<'_>> = match (&reader.xml, app.invoices.documents.get(&reader.ksef_number)) {
        (Some(xml), _) => xml.iter().map(|l| xml_line(l)).collect(),
        (_, Some(Document::Ready { doc: Ok(d), verified, .. })) => match app.invoices.current() {
            Some(m) => document(d, m, *verified, width.min(110)),
            None => Vec::new(),
        },
        (_, Some(Document::Ready { doc: Err(e), .. } | Document::Failed(e))) => vec![Line::styled(e.clone(), BAD)],
        _ => vec![Line::styled("Downloading from KSeF…", DIM)],
    };
    let scroll = scrolled(f, area, block, lines, reader.scroll);
    if let Some(r) = &mut app.invoices.open {
        r.scroll = scroll;
    }
}

/// `  <Tag a="b">text</Tag>` with the tags dimmed, so the values stand out.
pub fn xml_line(line: &str) -> Line<'_> {
    let Some(open_end) = line.find('>') else { return Line::raw(line) };
    let (tag, rest) = line.split_at(open_end + 1);
    let mut spans = vec![Span::styled(tag, Style::new().fg(ACCENT).dim())];
    if let Some(close) = rest.rfind("</") {
        spans.push(Span::raw(&rest[..close]));
        spans.push(Span::styled(&rest[close..], Style::new().fg(ACCENT).dim()));
    }
    Line::from(spans)
}

fn field(label: &str, value: impl Into<Span<'static>>) -> Line<'static> {
    Line::from(vec![Span::styled(pad(label, 12, false), DIM), value.into()])
}

/// What KSeF tells about an invoice without downloading it.
fn metadata(m: &InvoiceMetadata, width: usize) -> Vec<Line<'static>> {
    let name = |n: &Option<String>| clean(n.as_deref().unwrap_or("-"));
    let buyer = m.buyer.identifier.value.as_deref().unwrap_or_default();
    let mut lines = vec![
        Line::from(vec![
            Span::raw(clean(&m.invoice_number)).bold(),
            Span::styled(format!("  {}", format!("{:?}", m.invoice_type).to_uppercase()), DIM),
        ]),
        field("KSeF", m.ksef_number.clone()),
        field("Issued", m.issue_date.to_string()),
        field("Accepted", datetime(m.invoicing_date)),
        field("Seller", fit(&format!("{} ({})", name(&m.seller.name), clean(&m.seller.nip)), width.saturating_sub(12))),
        field("Buyer", fit(&format!("{} ({})", name(&m.buyer.name), clean(buyer)), width.saturating_sub(12))),
        Line::default(),
    ];
    for (label, amount) in [("Net", m.net_amount), ("VAT", m.vat_amount), ("Gross", m.gross_amount)] {
        lines.push(field(label, format!("{:>14} {}", money(cents(amount)), clean(&m.currency))));
    }
    for (on, text) in [
        (m.has_attachment, "has an attachment"),
        (m.is_self_invoicing, "self-invoicing"),
        (m.hash_of_corrected_invoice.is_some(), "technical correction"),
    ] {
        if on {
            lines.push(field("Note", text));
        }
    }
    lines
}

/// The readable invoice.
fn document(d: &InvoiceDoc, m: &InvoiceMetadata, verified: bool, width: usize) -> Vec<Line<'static>> {
    let value_width = width.saturating_sub(12);
    let rule = || Line::styled("─".repeat(width), DIM);
    let hash = if verified {
        Span::styled("  ✔ matches KSeF", GOOD)
    } else {
        Span::styled("  ✘ does not match the hash in KSeF", BAD)
    };
    let mut lines = vec![
        Line::from(vec![Span::raw(d.number.clone()).bold(), Span::styled(format!("  {}", d.kind), DIM), hash]),
        field("KSeF", m.ksef_number.clone()),
        field("Issued", d.issue_date.clone()),
    ];
    if !d.sale_date.is_empty() {
        lines.push(field("Sold", d.sale_date.clone()));
    }
    lines.push(field("Accepted", datetime(m.invoicing_date)));
    for c in &d.corrects {
        lines.push(field("Corrects", fit(c, value_width)));
    }
    for p in &d.parties {
        lines.push(Line::default());
        let (label, note) =
            p.role.split_once(" (").map_or((p.role.as_str(), ""), |(a, b)| (a, b.trim_end_matches(')')));
        lines.push(field(label, Span::raw(fit(&p.name, value_width)).bold()));
        for s in [p.id.as_str(), &p.address, &p.contact, note] {
            if !s.is_empty() {
                lines.push(field("", fit(s, value_width)));
            }
        }
    }

    // number, name, quantity, unit price, value, VAT
    let widths = [3, width.saturating_sub(3 + 12 + 12 + 13 + 6 + 5), 12, 12, 13, 6];
    let row = |cells: [&str; 6]| -> String {
        let cells = cells.iter().zip(widths).enumerate();
        cells.map(|(i, (c, w))| pad(c, w, i >= 2)).collect::<Vec<_>>().join(" ")
    };
    lines.push(Line::default());
    let value = if d.gross_lines { "Gross" } else { "Net" };
    lines.push(Line::styled(row(["#", "Item", "Quantity", "Unit price", value, "VAT"]), DIM));
    lines.push(rule());
    for l in &d.lines {
        let quantity = format!("{} {}", l.quantity, l.unit);
        let name = if l.before { format!("[before] {}", l.name) } else { l.name.clone() };
        let text = row([&l.no, &name, quantity.trim(), &group(&l.unit_price), &group(&l.value), &l.vat]);
        lines.push(if l.before { Line::styled(text, DIM) } else { Line::raw(text) });
    }
    lines.push(rule());
    for v in &d.vat {
        lines.push(Line::raw(format!(
            "{}{}{}",
            pad(v.label, width.saturating_sub(48), false),
            pad(&format!("net {}", group(&v.net)), 24, true),
            pad(&if v.vat.is_empty() { String::new() } else { format!("VAT {}", group(&v.vat)) }, 24, true),
        )));
    }
    let total = format!("{} {}", group(&d.total), d.currency);
    lines.push(Line::raw(format!("TOTAL{}", pad(&total, width.saturating_sub(5), true))).bold());

    if !d.payment.is_empty() || !d.accounts.is_empty() {
        lines.push(Line::default());
    }
    for (label, value) in &d.payment {
        lines.push(field(label, fit(value, value_width)));
    }
    for a in &d.accounts {
        lines.push(field("Account", Span::raw(account(&a.number)).bold()));
        if !a.bank.is_empty() {
            lines.push(field("", fit(&a.bank, value_width)));
        }
    }
    if !d.notes.is_empty() {
        lines.push(Line::default());
    }
    for (key, value) in &d.notes {
        // Free text can be long: wrap it under its label.
        let mut label = fit(key, 11);
        for chunk in wrap(value, value_width.max(10)) {
            lines.push(field(&std::mem::take(&mut label), chunk));
        }
    }
    lines
}

/// Polish account numbers are read in groups: `61 1090 1014 ...`.
fn account(n: &str) -> String {
    if n.len() != 26 || !n.bytes().all(|b| b.is_ascii_digit()) {
        return n.to_owned();
    }
    let mut out = n[..2].to_owned();
    for i in (2..26).step_by(4) {
        out.push(' ');
        out.push_str(&n[i..i + 4]);
    }
    out
}

fn wrap(text: &str, width: usize) -> Vec<String> {
    use unicode_width::UnicodeWidthStr as _;
    let mut out = vec![String::new()];
    for word in text.split(' ') {
        let word = fit(word, width);
        let last = out.last_mut().expect("never empty");
        if last.is_empty() {
            *last = word;
        } else if last.width() + 1 + word.width() <= width {
            last.push(' ');
            last.push_str(&word);
        } else {
            out.push(word);
        }
    }
    out
}
