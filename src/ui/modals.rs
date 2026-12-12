//! Dialogs on top of the current tab.

use qrcode::{Color as Module, EcLevel, QrCode};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style, Stylize as _};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};

use super::invoices::xml_line;
use super::{ACCENT, BAD, DIM, GOOD, WARN, centered, form_lines, input_spans, panel, popup, scrolled};
use crate::app::{App, Modal};

pub fn draw(f: &mut Frame<'_>, app: &mut App) {
    let area = f.area();
    let by_token = app.session.as_ref().is_some_and(|s| s.access.method == "Token");
    let width = area.width.saturating_sub(4);
    match &mut app.modal {
        None => {}
        Some(Modal::Help) => help(f, area),
        Some(Modal::Form(_, form)) => {
            let mut lines = form_lines(form, true);
            lines.extend([Line::default(), keys(&[("Enter", "OK"), ("Space", "toggle"), ("Esc", "cancel")])]);
            popup(f, centered(area, 92.min(width), lines.len() as u16 + 3), form.title, lines);
        }
        Some(Modal::Confirm(c)) => {
            let mut lines: Vec<Line<'_>> = c.lines.iter().map(|l| Line::raw(l.clone())).collect();
            lines.push(Line::default());
            if let Some((expected, input)) = &c.typed {
                let mut spans = vec![Span::raw("To confirm, type "), expected.clone().bold(), Span::raw(": ")];
                spans.extend(input_spans(input.text(), input.cursor, true, false, 30));
                lines.extend([Line::from(spans), Line::default(), keys(&[("Enter", "confirm"), ("Esc", "cancel")])]);
            } else {
                lines.push(keys(&[("y", "yes"), ("n", "no")]));
            }
            // Leave room for wrapped lines.
            popup(f, centered(area, 76.min(width), lines.len() as u16 + 4), &c.title, lines);
        }
        Some(Modal::Token { token, copied, closing }) => {
            let note = match (*closing, *copied) {
                (true, false) => Line::styled("Not copied yet! Press Esc again to close anyway.", BAD),
                (true, true) => Line::styled("Press Esc again to close.", WARN),
                (_, true) => Line::styled("Copied to the clipboard.", GOOD),
                _ => Line::default(),
            };
            let approval = if by_token {
                "You are logged in with a token, so the owner has to approve this one within 24 hours."
            } else {
                ""
            };
            let lines = vec![
                Line::styled("KSeF shows this token only once. Store it in a password manager now.", WARN),
                Line::raw(approval),
                Line::default(),
                Line::from(Span::raw(token.to_string()).bold()),
                Line::default(),
                note,
                keys(&[("y", "copy"), ("Esc", "close")]),
            ];
            popup(f, centered(area, 90.min(width), 12), "New KSeF token", lines);
        }
        Some(Modal::Text { title, lines, scroll }) => {
            let area = centered(area, width, area.height.saturating_sub(2));
            f.render_widget(Clear, area);
            let text = lines.iter().map(|l| xml_line(l)).collect();
            *scroll = scrolled(f, area, panel(Span::raw(title.clone()).bold(), true), text, *scroll);
        }
        Some(Modal::Qr { url, caption }) => qr(f, area, url, caption),
    }
}

fn keys(keys: &[(&'static str, &'static str)]) -> Line<'static> {
    let mut spans = Vec::new();
    for (key, label) in keys {
        spans.push(Span::styled(*key, Style::new().fg(ACCENT).bold()));
        spans.push(Span::styled(format!(" {label}   "), DIM));
    }
    Line::from(spans)
}

/// Two modules per character cell, always black on white so phones can read it.
pub(crate) fn qr_lines(data: &str) -> Option<Vec<String>> {
    const QUIET: usize = 2;
    let code = QrCode::with_error_correction_level(data, EcLevel::L).ok()?;
    let (size, modules) = (code.width(), code.to_colors());
    let dark = |x: usize, y: usize| {
        let inside = (QUIET..size + QUIET).contains(&x) && (QUIET..size + QUIET).contains(&y);
        inside && modules[(y - QUIET) * size + (x - QUIET)] == Module::Dark
    };
    let full = size + 2 * QUIET;
    let rows = (0..full).step_by(2).map(|y| {
        (0..full)
            .map(|x| match (dark(x, y), dark(x, y + 1)) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            })
            .collect()
    });
    Some(rows.collect())
}

fn qr(f: &mut Frame<'_>, area: Rect, url: &str, caption: &str) {
    let rows = qr_lines(url).unwrap_or_default();
    let (w, h) = (rows.first().map_or(0, |r| r.chars().count()) as u16, rows.len() as u16);
    if rows.is_empty() || w + 4 > area.width || h + 4 > area.height {
        let lines = vec![
            Line::raw("The terminal is too small for the QR code. Verification link:"),
            Line::default(),
            Line::raw(url.to_owned()),
        ];
        return popup(f, centered(area, area.width.saturating_sub(4), 10), caption, lines);
    }
    let popup_area = centered(area, (w + 4).max(44), h + 4);
    f.render_widget(Clear, popup_area);
    let block = panel("Verify in KSeF", true);
    let inner = block.inner(popup_area);
    f.render_widget(block, popup_area);
    let code = Rect { x: inner.x + (inner.width - w) / 2, y: inner.y, width: w, height: h };
    let style = Style::new().fg(Color::Black).bg(Color::White);
    f.render_widget(Paragraph::new(rows.into_iter().map(Line::raw).collect::<Vec<_>>()).style(style), code);
    let below = Rect { y: inner.y + h, height: 2.min(inner.height - h), ..inner };
    f.render_widget(Paragraph::new(caption.to_owned()).centered(), below);
}

fn help(f: &mut Frame<'_>, area: Rect) {
    let section = |s: &'static str| Line::styled(s, Style::new().fg(ACCENT).bold());
    let key = |k: &'static str, text: &'static str| Line::from(vec![format!("  {k:<12}").bold(), Span::raw(text)]);
    let lines = vec![
        section("Everywhere"),
        key("1-7, Tab", "switch tabs (crossed out = no permission)"),
        key("↑↓ jk g G", "move; PgUp/PgDn jump"),
        key("L / q", "log out / quit (both end the KSeF session)"),
        section("Invoices"),
        key("←→", "received / issued / third party / authorised"),
        key("Enter", "download and read; ● marks invoices not downloaded yet"),
        key("f", "search in KSeF (max 100 days, few searches per hour)"),
        key("/", "filter what is already on the screen"),
        key("S", "sync: bulk download of everything new to the archive"),
        key("v s y b c", "XML, save, copy number, copy account, QR code"),
        key("o  e", "change the order, export the list to CSV"),
        section("Sending"),
        key("p, then s", "choose a file or directory, then send"),
        key("t  o", "online or batch session, invoices issued offline"),
        section("Tokens and permissions"),
        key("a  A  x", "add (person), add (company), revoke"),
        Line::default(),
        Line::styled("Any key closes this window.", DIM),
    ];
    popup(f, centered(area, 78, lines.len() as u16 + 2), "Help", lines);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads the code back from the characters on the screen.
    #[test]
    fn qr_code_on_the_screen_can_be_scanned() {
        const SCALE: usize = 6;
        let url =
            "https://qr-test.ksef.mf.gov.pl/invoice/1410718571/12-12-2026/UtQp9Gpc51y-u3xApZjIjgkpZ01js-J8KflSPW8WzIE";
        let rows: Vec<Vec<char>> = qr_lines(url).unwrap().iter().map(|r| r.chars().collect()).collect();
        let dark = |x: usize, y: usize| match rows[y / 2][x] {
            '█' => true,
            '▀' => y.is_multiple_of(2),
            '▄' => !y.is_multiple_of(2),
            _ => false,
        };
        let (w, h) = (rows[0].len() * SCALE, rows.len() * 2 * SCALE);
        let pixel = |x: usize, y: usize| if dark(x / SCALE, y / SCALE) { 0 } else { 255 };
        let mut image = rqrr::PreparedImage::prepare_from_greyscale(w, h, pixel);
        let grids = image.detect_grids();
        assert_eq!(grids.len(), 1);
        assert_eq!(grids[0].decode().unwrap().1, url);
    }

    #[test]
    fn qr_code_has_finder_patterns() {
        let rows = qr_lines("https://qr-test.ksef.mf.gov.pl/invoice/1111111111/01-02-2026/abc").unwrap();
        let width = rows[0].chars().count();
        assert!(rows.iter().all(|r| r.chars().count() == width));
        // Quiet zone, then the top edge of the left finder pattern (7 modules).
        assert_eq!(rows[0].trim(), "");
        assert!(rows[1].starts_with("  █▀▀▀▀▀█ "));
    }
}
