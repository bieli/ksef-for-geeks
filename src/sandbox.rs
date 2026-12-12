//! A throwaway company in the KSeF TEST environment: random NIPs, self-signed
//! seals (accepted only by TEST) and fictitious invoices.

use anyhow::Result;
use jiff::civil::Date;
use ksef_rs::{Nip, XadesSigner};

pub fn self_signed_seal(nip: &Nip, name: &str) -> Result<XadesSigner> {
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)?;
    let mut params = rcgen::CertificateParams::new(Vec::<String>::new())?;
    let dn = &mut params.distinguished_name;
    dn.push(rcgen::DnType::CountryName, "PL");
    dn.push(rcgen::DnType::OrganizationName, name);
    dn.push(rcgen::DnType::CustomDnType(vec![2, 5, 4, 97]), format!("VATPL-{nip}"));
    dn.push(rcgen::DnType::CommonName, name);
    let cert = params.self_signed(&key)?;
    Ok(XadesSigner::from_pem(&cert.pem(), &key.serialize_pem())?)
}

pub struct Item {
    pub name: &'static str,
    pub quantity: i64,
    /// Net unit price in grosze.
    pub price: i64,
}

pub struct Sample<'a> {
    pub seller: (&'a Nip, &'a str),
    pub buyer: (&'a Nip, &'a str),
    pub number: String,
    pub date: Date,
    pub items: &'a [Item],
}

/// FA(3) with 23% VAT on everything.
pub fn invoice_xml(s: &Sample<'_>) -> String {
    let zl = |g: i64| format!("{}.{:02}", g / 100, g % 100);
    let net: i64 = s.items.iter().map(|i| i.quantity * i.price).sum();
    let vat = (net * 23 + 50) / 100;
    let party = |tag: &str, (nip, name): (&Nip, &str), extra: &str| {
        format!(
            "<{tag}><DaneIdentyfikacyjne><NIP>{nip}</NIP><Nazwa>{name}</Nazwa></DaneIdentyfikacyjne>\
             <Adres><KodKraju>PL</KodKraju><AdresL1>ul. Testowa 1</AdresL1><AdresL2>00-001 Warszawa</AdresL2></Adres>{extra}</{tag}>"
        )
    };
    let rows: String = s
        .items
        .iter()
        .enumerate()
        .map(|(n, i)| {
            format!(
                "<FaWiersz><NrWierszaFa>{}</NrWierszaFa><P_7>{}</P_7><P_8A>szt.</P_8A><P_8B>{}</P_8B>\
                 <P_9A>{}</P_9A><P_11>{}</P_11><P_12>23</P_12></FaWiersz>",
                n + 1,
                i.name,
                i.quantity,
                zl(i.price),
                zl(i.quantity * i.price)
            )
        })
        .collect();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Faktura xmlns=\"http://crd.gov.pl/wzor/2025/06/25/13775/\">\
         <Naglowek><KodFormularza kodSystemowy=\"FA (3)\" wersjaSchemy=\"1-0E\">FA</KodFormularza>\
         <WariantFormularza>3</WariantFormularza><DataWytworzeniaFa>{now:.0}</DataWytworzeniaFa>\
         <SystemInfo>sandbox</SystemInfo></Naglowek>{p1}{p2}\
         <Fa><KodWaluty>PLN</KodWaluty><P_1>{date}</P_1><P_2>{number}</P_2><P_6>{date}</P_6>\
         <P_13_1>{net}</P_13_1><P_14_1>{vat}</P_14_1><P_15>{gross}</P_15>\
         <Adnotacje><P_16>2</P_16><P_17>2</P_17><P_18>2</P_18><P_18A>2</P_18A>\
         <Zwolnienie><P_19N>1</P_19N></Zwolnienie><NoweSrodkiTransportu><P_22N>1</P_22N></NoweSrodkiTransportu>\
         <P_23>2</P_23><PMarzy><P_PMarzyN>1</P_PMarzyN></PMarzy></Adnotacje>\
         <RodzajFaktury>VAT</RodzajFaktury>{rows}\
         <Platnosc><TerminPlatnosci><Termin>{due}</Termin></TerminPlatnosci><FormaPlatnosci>6</FormaPlatnosci>\
         <RachunekBankowy><NrRB>61109010140000071219812874</NrRB><NazwaBanku>Bank Testowy</NazwaBanku></RachunekBankowy></Platnosc>\
         </Fa></Faktura>",
        now = jiff::Timestamp::now(),
        p1 = party("Podmiot1", s.seller, ""),
        p2 = party("Podmiot2", s.buyer, "<JST>2</JST><GV>2</GV>"),
        date = s.date,
        number = s.number,
        net = zl(net),
        vat = zl(vat),
        gross = zl(net + vat),
        due = s.date.saturating_add(jiff::Span::new().days(14)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_invoice_reads_back() {
        let (a, b) = (Nip::random(), Nip::random());
        let items = [Item { name: "Kawa", quantity: 3, price: 4999 }];
        let xml = invoice_xml(&Sample {
            seller: (&a, "A"),
            buyer: (&b, "B"),
            number: "FV/1".into(),
            date: jiff::civil::date(2026, 12, 12),
            items: &items,
        });
        let d = crate::invoice::parse(&xml).unwrap();
        assert_eq!(d.total, "184.46");
        assert_eq!(d.payment[0].1, "2026-12-26");
        assert_eq!(crate::invoice::form_code(&xml).unwrap(), ksef_rs::FormCode::fa3());
    }
}
