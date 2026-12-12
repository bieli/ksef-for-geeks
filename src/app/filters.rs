//! Invoice search criteria: the form, the API query, and the same rules
//! applied to the local archive.

use jiff::civil::Date;
use jiff::{Span, Timestamp};
use ksef_rs::Nip;
use ksef_rs::invoices::{
    AmountFilter, AmountType, BuyerIdentifier, BuyerIdentifierType, DateRange, DateType, InvoiceMetadata,
    InvoiceQueryFilters, InvoiceType,
};

use super::form::Form;
use crate::store::{Role, is_ksef_number};
use crate::text::{today, warsaw};

const MAX_DAYS: i32 = 100;

const DATE_TYPES: [DateType; 3] = [DateType::Invoicing, DateType::Issue, DateType::PermanentStorage];
const KINDS: [Option<InvoiceType>; 8] = [
    None,
    Some(InvoiceType::Vat),
    Some(InvoiceType::Kor),
    Some(InvoiceType::Zal),
    Some(InvoiceType::Roz),
    Some(InvoiceType::Upr),
    Some(InvoiceType::KorZal),
    Some(InvoiceType::KorRoz),
];

#[derive(Debug, Clone, PartialEq)]
pub struct Filters {
    pub date_type: DateType,
    pub from: Date,
    /// Inclusive; `None` means "until now".
    pub to: Option<Date>,
    pub invoice_number: String,
    pub ksef_number: String,
    pub seller_nip: String,
    pub buyer_nip: String,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub currency: String,
    pub kind: Option<InvoiceType>,
}

impl Default for Filters {
    fn default() -> Self {
        Self {
            date_type: DateType::Invoicing,
            from: today().saturating_sub(Span::new().days(30)),
            to: None,
            invoice_number: String::new(),
            ksef_number: String::new(),
            seller_nip: String::new(),
            buyer_nip: String::new(),
            min: None,
            max: None,
            currency: String::new(),
            kind: None,
        }
    }
}

fn start_of(d: Date) -> Timestamp {
    d.to_zoned_datetime(warsaw()).map(|z| z.timestamp()).unwrap_or(Timestamp::MIN)
}

impl Filters {
    pub fn form(&self) -> Form {
        let opt = |v: Option<f64>| v.map(|x| x.to_string()).unwrap_or_default();
        Form::new("Search KSeF")
            .choice(
                "date_type",
                "Date",
                &["accepted by KSeF", "issue date", "stored in KSeF"],
                DATE_TYPES.iter().position(|d| *d == self.date_type).unwrap_or(0),
            )
            .text("from", "From", "YYYY-MM-DD, or days back, e.g. 30", &self.from.to_string())
            .text("to", "To", "YYYY-MM-DD, empty = now", &self.to.map(|d| d.to_string()).unwrap_or_default())
            .text("number", "Invoice number", "exact", &self.invoice_number)
            .text("ksef", "KSeF number", "exact", &self.ksef_number)
            .text("seller", "Seller NIP", "", &self.seller_nip)
            .text("buyer", "Buyer NIP", "", &self.buyer_nip)
            .text("min", "Gross from", "", &opt(self.min))
            .text("max", "Gross to", "", &opt(self.max))
            .text("currency", "Currency", "e.g. PLN", &self.currency)
            .choice(
                "kind",
                "Type",
                &["any", "VAT", "KOR", "ZAL", "ROZ", "UPR", "KOR_ZAL", "KOR_ROZ"],
                KINDS.iter().position(|k| *k == self.kind).unwrap_or(0),
            )
    }

    pub fn from_form(f: &Form) -> Result<Self, String> {
        let date = |key: &str| -> Result<Option<Date>, String> {
            match f.value(key) {
                "" => Ok(None),
                v => v.parse().map(Some).map_err(|_| format!("`{v}` is not a date (YYYY-MM-DD)")),
            }
        };
        let amount = |key: &str| -> Result<Option<f64>, String> {
            match f.value(key).replace(' ', "").replace(',', ".").as_str() {
                "" => Ok(None),
                v => match v.parse::<f64>() {
                    Ok(x) if x.is_finite() => Ok(Some(x)),
                    _ => Err(format!("`{v}` is not an amount")),
                },
            }
        };
        let nip = |key: &str| match f.value(key) {
            "" => Ok(String::new()),
            v => Nip::parse(v).map(|n| n.to_string()).map_err(|_| format!("`{v}` is not a valid NIP")),
        };
        let from = match f.value("from").parse::<u16>() {
            Ok(days) => today().saturating_sub(Span::new().days(days)),
            Err(_) => date("from")?.ok_or("enter the start date")?,
        };
        let to = date("to")?;
        let last = to.unwrap_or_else(today);
        if last < from {
            return Err("the end date is before the start date".into());
        }
        if from.until(last).map_or(i32::MAX, |s| s.get_days()) >= MAX_DAYS {
            return Err(format!("KSeF searches at most {MAX_DAYS} days at once; use sync (S) for longer periods"));
        }
        let ksef_number = f.value("ksef").to_uppercase();
        if !ksef_number.is_empty() && !is_ksef_number(&ksef_number) {
            return Err("a KSeF number has 35 characters: NIP-YYYYMMDD-XXXXXXXXXXXX-XX".into());
        }
        let currency = f.value("currency").to_uppercase();
        if !currency.is_empty() && (currency.len() != 3 || !currency.bytes().all(|b| b.is_ascii_uppercase())) {
            return Err(format!("`{currency}` is not a currency code"));
        }
        Ok(Self {
            date_type: DATE_TYPES[f.selected("date_type")],
            from,
            to,
            invoice_number: f.value("number").to_owned(),
            ksef_number,
            seller_nip: nip("seller")?,
            buyer_nip: nip("buyer")?,
            min: amount("min")?,
            max: amount("max")?,
            currency,
            kind: KINDS[f.selected("kind")],
        })
    }

    fn end(&self) -> Option<Timestamp> {
        self.to.map(|d| start_of(d.saturating_add(Span::new().days(1))) - Span::new().milliseconds(1))
    }

    pub fn query(&self, role: Role) -> InvoiceQueryFilters {
        let opt = |s: &String| (!s.is_empty()).then(|| s.clone());
        let range = DateRange::new(self.date_type, start_of(self.from), self.end());
        let mut q = InvoiceQueryFilters::new(role.subject(), range);
        q.invoice_number = opt(&self.invoice_number);
        q.ksef_number = opt(&self.ksef_number);
        q.seller_nip = opt(&self.seller_nip);
        q.buyer_identifier =
            opt(&self.buyer_nip).map(|v| BuyerIdentifier { identifier_type: BuyerIdentifierType::Nip, value: Some(v) });
        if self.min.is_some() || self.max.is_some() {
            q.amount = Some(AmountFilter { amount_type: AmountType::Brutto, from: self.min, to: self.max });
        }
        q.currency_codes = opt(&self.currency).into_iter().collect();
        q.invoice_types = self.kind.into_iter().collect();
        q
    }

    pub fn matches(&self, m: &InvoiceMetadata) -> bool {
        let in_range = match self.date_type {
            DateType::Issue => m.issue_date >= self.from && self.to.is_none_or(|t| m.issue_date <= t),
            kind => {
                let t = if kind == DateType::Invoicing { m.invoicing_date } else { m.permanent_storage_date };
                t >= start_of(self.from) && self.end().is_none_or(|e| t <= e)
            }
        };
        let same = |want: &str, have: &str| want.is_empty() || want == have;
        in_range
            && same(&self.invoice_number, &m.invoice_number)
            && same(&self.ksef_number, &m.ksef_number)
            && same(&self.seller_nip, &m.seller.nip)
            && same(&self.buyer_nip, m.buyer.identifier.value.as_deref().unwrap_or_default())
            && same(&self.currency, &m.currency)
            && self.min.is_none_or(|x| m.gross_amount >= x)
            && self.max.is_none_or(|x| m.gross_amount <= x)
            && self.kind.is_none_or(|k| k == m.invoice_type)
    }

    /// One line for the list title.
    pub fn summary(&self) -> String {
        let mut out = format!("{} → {}", self.from, self.to.map_or("now".to_owned(), |d| d.to_string()));
        let extra = [&self.invoice_number, &self.ksef_number, &self.seller_nip, &self.buyer_nip, &self.currency]
            .into_iter()
            .filter(|s| !s.is_empty())
            .count()
            + usize::from(self.min.is_some() || self.max.is_some())
            + usize::from(self.kind.is_some());
        if extra > 0 {
            out.push_str(&format!(" +{extra} filter{}", if extra == 1 { "" } else { "s" }));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::sample_metadata;

    fn set(f: &mut Form, key: &str, v: &str) {
        f.set_text(key, v);
    }

    #[test]
    fn form_round_trip() {
        let f = Filters { min: Some(10.5), kind: Some(InvoiceType::Kor), ..Filters::default() };
        assert_eq!(Filters::from_form(&f.form()).unwrap(), f);
    }

    #[test]
    fn rejects_what_the_api_would_reject() {
        for (key, value) in [
            ("from", "2020-01-01"),
            ("from", "soon"),
            ("from", ""),
            ("to", "2001-01-01"),
            ("seller", "1234567890"),
            ("min", "lots"),
            ("min", "inf"),
            ("ksef", "123"),
            ("currency", "złoty"),
        ] {
            let mut form = Filters::default().form();
            set(&mut form, key, value);
            assert!(Filters::from_form(&form).is_err(), "{key}={value}");
        }
    }

    #[test]
    fn accepts_human_input() {
        let mut form = Filters::default().form();
        set(&mut form, "from", "7");
        set(&mut form, "min", "1 234,50");
        set(&mut form, "seller", "526-587-76-35");
        let f = Filters::from_form(&form).unwrap();
        assert_eq!(f.from, today().saturating_sub(Span::new().days(7)));
        assert_eq!((f.min, f.seller_nip.as_str()), (Some(1234.5), "5265877635"));
    }

    #[test]
    fn days_are_polish_days() {
        let f = Filters {
            from: "2026-02-01".parse().unwrap(),
            to: Some("2026-02-01".parse().unwrap()),
            ..Filters::default()
        };
        let q = f.query(Role::Received);
        assert_eq!(q.date_range.from.to_string(), "2026-01-31T23:00:00Z");
        assert_eq!(q.date_range.to.unwrap().to_string(), "2026-02-01T22:59:59.999Z");
    }

    #[test]
    fn local_matching_follows_the_query() {
        let m = sample_metadata(1, "A", 100.0);
        let base = Filters { from: "2026-01-15".parse().unwrap(), ..Filters::default() };
        assert!(base.matches(&m));
        assert!(!Filters { to: Some("2026-01-31".parse().unwrap()), ..base.clone() }.matches(&m));
        assert!(!Filters { min: Some(100.01), ..base.clone() }.matches(&m));
        assert!(!Filters { kind: Some(InvoiceType::Kor), ..base.clone() }.matches(&m));
        assert!(Filters { buyer_nip: "5260250274".into(), ..base }.matches(&m));
    }
}
