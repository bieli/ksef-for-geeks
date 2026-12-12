//! Reads structured invoices (FA) into something a human can review.
//!
//! Only FA(2)/FA(3) get the summary view. Any other schema (PEF, FA_RR) is
//! still readable through [`pretty_xml`].

use anyhow::{Context as _, Result, anyhow};
use ksef_rs::FormCode;
use roxmltree::{Document, Node};

use crate::text::clean;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Party {
    pub role: String,
    pub name: String,
    pub id: String,
    pub address: String,
    pub contact: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Line {
    pub no: String,
    pub name: String,
    pub quantity: String,
    pub unit: String,
    pub unit_price: String,
    pub value: String,
    pub vat: String,
    /// The line shows the state before a correction.
    pub before: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct VatRow {
    pub label: &'static str,
    pub net: String,
    pub vat: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Account {
    pub number: String,
    pub bank: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct InvoiceDoc {
    pub number: String,
    pub kind: String,
    pub issue_date: String,
    pub sale_date: String,
    pub currency: String,
    pub total: String,
    pub parties: Vec<Party>,
    /// Line values are gross (P_11A) instead of net (P_11).
    pub gross_lines: bool,
    pub lines: Vec<Line>,
    pub vat: Vec<VatRow>,
    pub payment: Vec<(&'static str, String)>,
    pub accounts: Vec<Account>,
    pub corrects: Vec<String>,
    /// Flags such as split payment, and free-text notes.
    pub notes: Vec<(String, String)>,
}

fn child<'a, 'i>(n: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    n.children().find(|c| c.is_element() && c.tag_name().name() == name)
}

fn children<'a, 'i: 'a>(n: Node<'a, 'i>, name: &'a str) -> impl Iterator<Item = Node<'a, 'i>> + 'a {
    n.children().filter(move |c| c.is_element() && c.tag_name().name() == name)
}

/// Cleaned text at a path of element names, empty if missing.
fn text(n: Node<'_, '_>, path: &[&str]) -> String {
    let mut cur = n;
    for p in path {
        match child(cur, p) {
            Some(c) => cur = c,
            None => return String::new(),
        }
    }
    clean(cur.text().unwrap_or_default())
}

fn join(parts: impl IntoIterator<Item = String>, sep: &str) -> String {
    parts.into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(sep)
}

/// The form code declared in the document header, needed to open a session.
pub fn form_code(xml: &str) -> Result<FormCode> {
    let doc = Document::parse(xml).context("not well-formed XML")?;
    let node = doc
        .descendants()
        .find(|n| n.tag_name().name() == "KodFormularza")
        .ok_or_else(|| anyhow!("no <KodFormularza>: this is not a KSeF invoice"))?;
    let attr = |k: &str| node.attribute(k).map(clean).ok_or_else(|| anyhow!("<KodFormularza> has no `{k}`"));
    Ok(FormCode::new(attr("kodSystemowy")?, attr("wersjaSchemy")?, clean(node.text().unwrap_or_default())))
}

pub fn parse(xml: &str) -> Result<InvoiceDoc> {
    let doc = Document::parse(xml).context("not well-formed XML")?;
    let root = doc.root_element();
    let fa = child(root, "Fa").ok_or_else(|| anyhow!("no <Fa> section: not an FA invoice"))?;

    let mut parties = Vec::new();
    for n in root.children().filter(Node::is_element) {
        let role = match n.tag_name().name() {
            "Podmiot1" => "Seller".to_owned(),
            "Podmiot2" => "Buyer".to_owned(),
            "Podmiot3" => format!("Third party{}", third_party_role(&text(n, &["Rola"]))),
            "PodmiotUpowazniony" => "Authorised".to_owned(),
            _ => continue,
        };
        parties.push(party(role, n));
    }

    let rows: Vec<_> = children(fa, "FaWiersz").collect();
    let gross_lines = rows.iter().any(|r| child(*r, "P_11").is_none() && child(*r, "P_11A").is_some());
    let lines = rows.iter().map(|r| line(*r, gross_lines)).collect();

    let mut out = InvoiceDoc {
        number: text(fa, &["P_2"]),
        kind: text(fa, &["RodzajFaktury"]),
        issue_date: text(fa, &["P_1"]),
        sale_date: text(fa, &["P_6"]),
        currency: text(fa, &["KodWaluty"]),
        total: text(fa, &["P_15"]),
        parties,
        gross_lines,
        lines,
        vat: vat_rows(fa),
        ..InvoiceDoc::default()
    };
    if out.sale_date.is_empty()
        && let Some(period) = child(fa, "OkresFa")
    {
        out.sale_date = format!("{} – {}", text(period, &["P_6_Od"]), text(period, &["P_6_Do"]));
    }
    for c in children(fa, "DaneFaKorygowanej") {
        out.corrects.push(join(
            [text(c, &["NrFaKorygowanej"]), text(c, &["DataWystFaKorygowanej"]), text(c, &["NrKSeFFaKorygowanej"])],
            " · ",
        ));
    }
    let reason = text(fa, &["PrzyczynaKorekty"]);
    if !reason.is_empty() {
        out.notes.push(("Correction reason".into(), reason));
    }
    payment(fa, &mut out);
    notes(root, fa, &mut out);
    Ok(out)
}

fn third_party_role(code: &str) -> &'static str {
    match code {
        "1" => " (factor)",
        "2" => " (recipient)",
        "3" => " (original entity)",
        "4" => " (additional buyer)",
        "5" => " (issuer)",
        "6" => " (payer)",
        "7" => " (local government, issuer)",
        "8" => " (local government, recipient)",
        "9" => " (VAT group member, issuer)",
        "10" => " (VAT group member, recipient)",
        "11" => " (employee)",
        _ => "",
    }
}

fn party(role: String, n: Node<'_, '_>) -> Party {
    let id = child(n, "DaneIdentyfikacyjne");
    let get = |k: &str| id.map(|i| text(i, &[k])).unwrap_or_default();
    let ident = if !get("NIP").is_empty() {
        format!("NIP {}", get("NIP"))
    } else if !get("NrVatUE").is_empty() {
        format!("VAT UE {}{}", get("KodUE"), get("NrVatUE"))
    } else if !get("IDWew").is_empty() {
        format!("ID {}", get("IDWew"))
    } else if !get("NrID").is_empty() {
        join([get("KodKraju"), get("NrID")], " ")
    } else {
        "no identifier".to_owned()
    };
    let contact = children(n, "DaneKontaktowe").flat_map(|c| [text(c, &["Email"]), text(c, &["Telefon"])]);
    Party {
        role,
        name: get("Nazwa"),
        id: ident,
        address: join(["AdresL1", "AdresL2", "KodKraju"].map(|k| text(n, &["Adres", k])), ", "),
        contact: join(contact, ", "),
    }
}

fn line(r: Node<'_, '_>, gross: bool) -> Line {
    let t = |k: &str| text(r, &[k]);
    let pick = |a: &str, b: &str| if t(a).is_empty() { t(b) } else { t(a) };
    Line {
        no: t("NrWierszaFa"),
        name: t("P_7"),
        quantity: t("P_8B"),
        unit: t("P_8A"),
        unit_price: if gross { pick("P_9B", "P_9A") } else { pick("P_9A", "P_9B") },
        value: if gross { pick("P_11A", "P_11") } else { pick("P_11", "P_11A") },
        vat: match t("P_12").as_str() {
            v if !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()) => format!("{v}%"),
            v => v.to_owned(),
        },
        before: t("StanPrzed") == "1",
    }
}

fn vat_rows(fa: Node<'_, '_>) -> Vec<VatRow> {
    const RATES: [(&str, &str, &str); 13] = [
        ("23% / 22%", "P_13_1", "P_14_1"),
        ("8% / 7%", "P_13_2", "P_14_2"),
        ("5%", "P_13_3", "P_14_3"),
        ("taxi flat rate", "P_13_4", "P_14_4"),
        ("OSS", "P_13_5", "P_14_5"),
        ("0% domestic", "P_13_6_1", ""),
        ("0% intra-EU", "P_13_6_2", ""),
        ("0% export", "P_13_6_3", ""),
        ("exempt", "P_13_7", ""),
        ("outside Poland", "P_13_8", ""),
        ("art. 100(1)(4)", "P_13_9", ""),
        ("reverse charge", "P_13_10", ""),
        ("margin scheme", "P_13_11", ""),
    ];
    RATES
        .into_iter()
        .map(|(label, net, vat)| VatRow { label, net: text(fa, &[net]), vat: text(fa, &[vat]) })
        .filter(|r| !r.net.is_empty() || !r.vat.is_empty())
        .collect()
}

fn payment(fa: Node<'_, '_>, out: &mut InvoiceDoc) {
    let Some(p) = child(fa, "Platnosc") else { return };
    let mut add = |label, value: String| {
        if !value.is_empty() {
            out.payment.push((label, value));
        }
    };
    if text(p, &["Zaplacono"]) == "1" {
        add("Paid on", text(p, &["DataZaplaty"]));
    }
    for part in children(p, "ZaplataCzesciowa") {
        add(
            "Partly paid",
            join([text(part, &["KwotaZaplatyCzesciowej"]), text(part, &["DataZaplatyCzesciowej"])], " on "),
        );
    }
    for t in children(p, "TerminPlatnosci") {
        let described = child(t, "TerminOpis")
            .map(|d| join(["Ilosc", "Jednostka", "ZdarzeniePoczatkowe"].map(|k| text(d, &[k])), " "))
            .unwrap_or_default();
        add("Due", join([text(t, &["Termin"]), described], ", "));
    }
    let form = match text(p, &["FormaPlatnosci"]).as_str() {
        "1" => "cash".to_owned(),
        "2" => "card".to_owned(),
        "3" => "voucher".to_owned(),
        "4" => "cheque".to_owned(),
        "5" => "credit".to_owned(),
        "6" => "bank transfer".to_owned(),
        "7" => "mobile".to_owned(),
        _ => text(p, &["OpisPlatnosci"]),
    };
    add("Method", form);
    for kind in ["RachunekBankowy", "RachunekBankowyFaktora"] {
        for a in children(p, kind) {
            out.accounts.push(Account {
                number: text(a, &["NrRB"]),
                bank: join(["NazwaBanku", "SWIFT", "OpisRachunku"].map(|k| text(a, &[k])), ", "),
            });
        }
    }
}

fn notes(root: Node<'_, '_>, fa: Node<'_, '_>, out: &mut InvoiceDoc) {
    for (code, label) in [
        ("P_16", "cash accounting"),
        ("P_17", "self-invoicing"),
        ("P_18", "reverse charge"),
        ("P_18A", "split payment (MPP) required"),
    ] {
        if text(fa, &["Adnotacje", code]) == "1" {
            out.notes.push(("Note".into(), label.into()));
        }
    }
    for d in children(fa, "DodatkowyOpis") {
        out.notes.push((text(d, &["Klucz"]), text(d, &["Wartosc"])));
    }
    if let Some(footer) = child(root, "Stopka") {
        for i in children(footer, "Informacje") {
            out.notes.push(("Footer".into(), text(i, &["StopkaFaktury"])));
        }
    }
}

/// Indented XML for the screen, one element per line. Text is cleaned, so this
/// is for reading: the archived file keeps the original bytes.
pub fn pretty_xml(xml: &str) -> Vec<String> {
    let Ok(doc) = Document::parse(xml) else {
        return xml.lines().map(clean).collect();
    };
    let mut out = Vec::new();
    write_node(doc.root_element(), 0, &mut out);
    out
}

fn write_node(n: Node<'_, '_>, depth: usize, out: &mut Vec<String>) {
    let pad = "  ".repeat(depth.min(40));
    let name = n.tag_name().name();
    let attrs: String = n.attributes().map(|a| format!(" {}=\"{}\"", a.name(), clean(a.value()))).collect();
    let elements: Vec<_> = n.children().filter(Node::is_element).collect();
    if elements.is_empty() {
        out.push(match clean(n.text().unwrap_or_default()) {
            t if t.is_empty() => format!("{pad}<{name}{attrs}/>"),
            t => format!("{pad}<{name}{attrs}>{t}</{name}>"),
        });
        return;
    }
    out.push(format!("{pad}<{name}{attrs}>"));
    for c in elements {
        write_node(c, depth + 1, out);
    }
    out.push(format!("{pad}</{name}>"));
}

#[cfg(test)]
mod tests {
    use super::*;

    const CORRECTION: &str = r#"<?xml version="1.0"?>
<Faktura xmlns="http://crd.gov.pl/wzor/2025/06/25/13775/">
 <Naglowek><KodFormularza kodSystemowy="FA (3)" wersjaSchemy="1-0E">FA</KodFormularza></Naglowek>
 <Podmiot1><DaneIdentyfikacyjne><NIP>5265877635</NIP><Nazwa>ACME&#x202E; Sp. z o.o.</Nazwa></DaneIdentyfikacyjne>
  <Adres><KodKraju>PL</KodKraju><AdresL1>ul. Długa 1</AdresL1></Adres></Podmiot1>
 <Podmiot2><DaneIdentyfikacyjne><KodUE>DE</KodUE><NrVatUE>123456789</NrVatUE><Nazwa>Käufer</Nazwa></DaneIdentyfikacyjne></Podmiot2>
 <Podmiot3><DaneIdentyfikacyjne><NIP>5260250274</NIP><Nazwa>Faktor</Nazwa></DaneIdentyfikacyjne><Rola>1</Rola></Podmiot3>
 <Fa><KodWaluty>EUR</KodWaluty><P_1>2026-02-01</P_1><P_2>KOR/1</P_2>
  <P_13_1>-10.00</P_13_1><P_14_1>-2.30</P_14_1><P_13_6_2>5.00</P_13_6_2><P_15>-7.30</P_15>
  <Adnotacje><P_16>2</P_16><P_18A>1</P_18A></Adnotacje><RodzajFaktury>KOR</RodzajFaktury>
  <PrzyczynaKorekty>Zwrot</PrzyczynaKorekty>
  <DaneFaKorygowanej><DataWystFaKorygowanej>2026-01-01</DataWystFaKorygowanej><NrFaKorygowanej>FV/1</NrFaKorygowanej></DaneFaKorygowanej>
  <FaWiersz><NrWierszaFa>1</NrWierszaFa><P_7>Towar</P_7><P_11>10</P_11><P_12>23</P_12><StanPrzed>1</StanPrzed></FaWiersz>
  <FaWiersz><NrWierszaFa>1</NrWierszaFa><P_7>Towar</P_7><P_11>0</P_11><P_12>np I</P_12></FaWiersz>
  <Platnosc><TerminPlatnosci><Termin>2026-02-15</Termin></TerminPlatnosci><FormaPlatnosci>6</FormaPlatnosci>
   <RachunekBankowy><NrRB>61109010140000071219812874</NrRB><NazwaBanku>Bank</NazwaBanku></RachunekBankowy></Platnosc>
 </Fa></Faktura>"#;

    #[test]
    fn parses_a_correction() {
        let d = parse(CORRECTION).unwrap();
        assert_eq!((d.number.as_str(), d.kind.as_str(), d.total.as_str()), ("KOR/1", "KOR", "-7.30"));
        assert_eq!(d.parties[0].name, "ACME Sp. z o.o.", "bidi override removed");
        assert_eq!(d.parties[1].id, "VAT UE DE123456789");
        assert_eq!(d.parties[2].role, "Third party (factor)");
        assert_eq!(d.vat.len(), 2);
        assert!(d.lines[0].before && !d.lines[1].before);
        assert_eq!((d.lines[0].vat.as_str(), d.lines[1].vat.as_str()), ("23%", "np I"));
        assert_eq!(d.corrects, ["FV/1 · 2026-01-01"]);
        assert_eq!(d.payment, [("Due", "2026-02-15".to_owned()), ("Method", "bank transfer".to_owned())]);
        assert_eq!(d.accounts[0].number, "61109010140000071219812874");
        assert!(d.notes.iter().any(|n| n.1.contains("split payment")));
    }

    #[test]
    fn detects_form_code() {
        assert_eq!(form_code(CORRECTION).unwrap(), FormCode::fa3());
        assert!(form_code("<a/>").is_err());
        assert!(form_code("<a>").is_err());
    }

    #[test]
    fn pretty_prints_anything() {
        assert_eq!(pretty_xml("<a x='1'><b>t</b><c/></a>"), ["<a x=\"1\">", "  <b>t</b>", "  <c/>", "</a>"]);
        assert_eq!(pretty_xml("not\u{1b} xml"), ["not xml"]);
    }
}
