//! The invoices tab: lists per role, local search, the reader, sync.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use jiff::{SignedDuration, Timestamp};
use ksef_rs::invoices::{InvoiceMetadata, InvoiceMetadataPage};
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use zeroize::Zeroizing;

use super::filters::Filters;
use super::form::{Form, TextInput};
use super::navigate;
use crate::backend::{Cmd, FetchedXml, SessionInfo, SyncReport};
use crate::invoice::{InvoiceDoc, parse, pretty_xml};
use crate::store::{MetadataCache, Role, csv};
use crate::text::{datetime, today, warsaw};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Source {
    #[default]
    Archive,
    Live(Timestamp),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Sort {
    #[default]
    Newest,
    Amount,
    Company,
}

impl Sort {
    pub fn label(self) -> &'static str {
        match self {
            Self::Newest => "newest",
            Self::Amount => "amount",
            Self::Company => "company",
        }
    }
}

#[derive(Default)]
pub struct RoleView {
    pub rows: Vec<InvoiceMetadata>,
    /// Indexes into `rows` after local search and sorting.
    pub visible: Vec<usize>,
    pub sel: usize,
    pub offset: usize,
    pub source: Source,
    pub loading: bool,
    pub error: Option<String>,
    pub next_page: Option<u32>,
    /// KSeF stops at 10 000 results.
    pub truncated: bool,
    /// Number of the latest query: older answers are ignored.
    seq: u64,
    queried: bool,
}

pub enum Document {
    Loading,
    Ready { doc: Result<Box<InvoiceDoc>, String>, xml: String, verified: bool },
    Failed(String),
}

pub struct Reader {
    pub ksef_number: String,
    /// Lines of the XML view; `None` shows the summary.
    pub xml: Option<Vec<String>>,
    pub scroll: usize,
}

#[derive(Default)]
pub struct InvoicesTab {
    pub role: Option<Role>,
    pub views: BTreeMap<Role, RoleView>,
    pub filters: Filters,
    pub search: TextInput,
    pub searching: bool,
    pub sort: Sort,
    pub open: Option<Reader>,
    pub documents: HashMap<String, Document>,
    pub archived: BTreeSet<String>,
    pub sync: Option<(Role, String)>,
    pub checkpoints: BTreeMap<Role, Timestamp>,
    /// Times of recent metadata searches: KSeF allows few of them per hour.
    pub searches: Vec<Timestamp>,
    cache: MetadataCache,
}

/// The other side of the invoice.
pub fn company(role: Role, m: &InvoiceMetadata) -> &str {
    let name = if role == Role::Issued { &m.buyer.name } else { &m.seller.name };
    let id = if role == Role::Issued { m.buyer.identifier.value.as_deref().unwrap_or("-") } else { &m.seller.nip };
    name.as_deref().unwrap_or(id)
}

impl InvoicesTab {
    pub fn new(info: &SessionInfo) -> Self {
        let mut tab = Self {
            cache: info.cached.clone(),
            archived: info.archived.clone(),
            checkpoints: info.checkpoints.clone(),
            ..Self::default()
        };
        Role::ALL.into_iter().for_each(|r| tab.show_archive(r));
        tab
    }

    pub fn role(&self) -> Role {
        self.role.unwrap_or(Role::Received)
    }

    pub fn view(&self) -> &RoleView {
        static EMPTY: std::sync::OnceLock<RoleView> = std::sync::OnceLock::new();
        self.views.get(&self.role()).unwrap_or_else(|| EMPTY.get_or_init(RoleView::default))
    }

    pub fn view_mut(&mut self) -> &mut RoleView {
        self.views.entry(self.role()).or_default()
    }

    pub fn current(&self) -> Option<&InvoiceMetadata> {
        let v = self.view();
        v.visible.get(v.sel).map(|i| &v.rows[*i])
    }

    pub fn is_busy(&self) -> bool {
        self.sync.is_some()
            || self.views.values().any(|v| v.loading)
            || self.documents.values().any(|d| matches!(d, Document::Loading))
    }

    pub fn searches_last_hour(&self) -> usize {
        let hour_ago = Timestamp::now() - SignedDuration::from_hours(1);
        self.searches.iter().filter(|t| **t > hour_ago).count()
    }

    // ----------------------------------------------------------------- data

    fn show_archive(&mut self, role: Role) {
        let rows: Vec<_> = self
            .cache
            .get(&role)
            .map(|m| m.values().filter(|m| self.filters.matches(m)).cloned().collect())
            .unwrap_or_default();
        let view = self.views.entry(role).or_default();
        view.rows = rows;
        view.source = Source::Archive;
        view.next_page = None;
        view.truncated = false;
        self.refilter_role(role);
    }

    pub fn refilter(&mut self) {
        self.refilter_role(self.role());
    }

    fn refilter_role(&mut self, role: Role) {
        let needle = self.search.text().trim().to_lowercase();
        let sort = self.sort;
        let view = self.views.entry(role).or_default();
        let selected = view.visible.get(view.sel).and_then(|i| view.rows.get(*i)).map(|m| m.ksef_number.clone());
        let amount = needle.replace(' ', "").replace(',', ".");
        let hit = |m: &InvoiceMetadata| {
            needle.is_empty()
                || format!("{:.2}", m.gross_amount).contains(&amount)
                || [
                    m.invoice_number.as_str(),
                    &m.ksef_number,
                    &m.seller.nip,
                    m.seller.name.as_deref().unwrap_or_default(),
                    m.buyer.name.as_deref().unwrap_or_default(),
                    m.buyer.identifier.value.as_deref().unwrap_or_default(),
                ]
                .iter()
                .any(|s| s.to_lowercase().contains(&needle))
        };
        let rows = &view.rows;
        let mut visible: Vec<usize> = (0..rows.len()).filter(|i| hit(&rows[*i])).collect();
        visible.sort_by(|a, b| {
            let (a, b) = (&rows[*a], &rows[*b]);
            let newest = b.issue_date.cmp(&a.issue_date).then_with(|| b.invoicing_date.cmp(&a.invoicing_date));
            match sort {
                Sort::Newest => newest,
                Sort::Amount => b.gross_amount.total_cmp(&a.gross_amount).then(newest),
                Sort::Company => company(role, a).to_lowercase().cmp(&company(role, b).to_lowercase()).then(newest),
            }
        });
        // Keep the cursor on the same invoice when the list around it changes.
        view.sel = selected
            .and_then(|n| visible.iter().position(|i| rows[*i].ksef_number == n))
            .unwrap_or(0)
            .min(visible.len().saturating_sub(1));
        view.visible = visible;
    }

    fn query(&mut self, page: u32) -> Vec<Cmd> {
        let (role, filters) = (self.role(), Box::new(self.filters.query(self.role())));
        let view = self.view_mut();
        view.seq += 1;
        view.loading = true;
        view.queried = true;
        let seq = view.seq;
        self.searches.push(Timestamp::now());
        vec![Cmd::QueryInvoices { role, seq, filters, page }]
    }

    pub fn load_if_new(&mut self) -> Vec<Cmd> {
        if self.view().queried { Vec::new() } else { self.query(0) }
    }

    pub fn set_filters(&mut self, filters: Filters) -> Vec<Cmd> {
        self.filters = filters;
        self.open = None;
        for role in Role::ALL {
            self.show_archive(role);
            self.views.entry(role).or_default().queried = false;
        }
        self.query(0)
    }

    pub fn on_page(&mut self, role: Role, seq: u64, page: u32, result: Result<InvoiceMetadataPage, String>) {
        let view = self.views.entry(role).or_default();
        if view.seq != seq {
            return;
        }
        view.loading = false;
        match result {
            Err(e) => view.error = Some(e),
            Ok(p) => {
                view.error = None;
                view.source = Source::Live(Timestamp::now());
                view.truncated = p.is_truncated;
                view.next_page = (p.has_more && !p.is_truncated).then_some(page + 1);
                let cache = self.cache.entry(role).or_default();
                cache.extend(p.invoices.iter().map(|m| (m.ksef_number.clone(), m.clone())));
                if page == 0 {
                    view.rows = p.invoices;
                } else {
                    // New invoices shift the pages, so the same row may come twice.
                    let known: BTreeSet<_> = view.rows.iter().map(|m| m.ksef_number.clone()).collect();
                    view.rows.extend(p.invoices.into_iter().filter(|m| !known.contains(&m.ksef_number)));
                }
                self.refilter_role(role);
            }
        }
    }

    pub fn on_xml(&mut self, ksef_number: String, result: Result<FetchedXml, String>) {
        let document = match result {
            Ok(f) => {
                self.archived.insert(ksef_number.clone());
                let doc = parse(&f.xml).map(Box::new).map_err(|e| format!("{e:#}"));
                // Without a summary the XML is the only thing to show.
                if doc.is_err()
                    && let Some(r) = self.open.as_mut().filter(|r| r.ksef_number == ksef_number)
                {
                    r.xml = Some(pretty_xml(&f.xml));
                }
                Document::Ready { doc, xml: f.xml, verified: f.verified }
            }
            Err(e) => Document::Failed(e),
        };
        self.documents.insert(ksef_number, document);
    }

    pub fn on_sync(
        &mut self,
        role: Role,
        report: Option<&SyncReport>,
        cached: Option<MetadataCache>,
        archived: BTreeSet<String>,
    ) {
        self.sync = None;
        self.archived = archived;
        if let Some(at) = report.and_then(|r| r.checkpoint) {
            self.checkpoints.insert(role, at);
        }
        if let Some(cached) = cached {
            self.cache = cached;
            self.show_archive(role);
        }
    }

    /// Shows the content of the selected invoice if that costs no request.
    pub fn load_preview(&mut self) -> Vec<Cmd> {
        match self.current() {
            Some(m) if self.archived.contains(&m.ksef_number) => self.fetch(false),
            _ => Vec::new(),
        }
    }

    fn fetch(&mut self, retry: bool) -> Vec<Cmd> {
        let Some(m) = self.current() else { return Vec::new() };
        let (ksef_number, hash) = (m.ksef_number.clone(), m.invoice_hash.clone());
        match self.documents.get(&ksef_number) {
            Some(Document::Failed(_)) if retry => {}
            Some(_) => return Vec::new(),
            None => {}
        }
        self.documents.insert(ksef_number.clone(), Document::Loading);
        vec![Cmd::FetchInvoice { ksef_number, hash }]
    }

    pub fn bank_account(&self) -> Option<String> {
        match self.documents.get(&self.current()?.ksef_number)? {
            Document::Ready { doc: Ok(d), .. } => {
                d.accounts.first().map(|a| a.number.clone()).filter(|n| !n.is_empty())
            }
            _ => None,
        }
    }

    /// File name and content with the rows on the screen.
    pub fn csv(&self) -> Option<(String, String)> {
        let v = self.view();
        if v.visible.is_empty() {
            return None;
        }
        let to = self.filters.to.unwrap_or_else(today);
        let role = self.role().label().to_lowercase();
        Some((format!("ksef-{role}-{}-{to}", self.filters.from), csv(v.visible.iter().map(|i| &v.rows[*i]))))
    }

    // ----------------------------------------------------------------- sync

    pub fn sync_form(&self) -> Form {
        let from = match self.checkpoints.get(&self.role()) {
            Some(t) => datetime(*t),
            None => self.filters.from.to_string(),
        };
        Form::new("Download all invoices to the local archive").text(
            "from",
            "Stored in KSeF since",
            "YYYY-MM-DD [HH:MM]; the default continues the last sync",
            &from,
        )
    }

    pub fn start_sync(&mut self, from: &str) -> Result<Vec<Cmd>, String> {
        let role = self.role();
        let last = self.checkpoints.get(&role).copied();
        // Minutes on screen hide the exact checkpoint: keep using it if untouched.
        let from = match last.filter(|t| datetime(*t) == from) {
            Some(t) => t,
            None => {
                let text = if from.contains(' ') { from.to_owned() } else { format!("{from} 00:00") };
                jiff::civil::DateTime::strptime("%Y-%m-%d %H:%M", &text)
                    .and_then(|d| d.to_zoned_datetime(warsaw()))
                    .map(|z| z.timestamp())
                    .map_err(|_| format!("`{from}` is not a date"))?
            }
        };
        if from >= Timestamp::now() {
            return Err("the date is in the future".into());
        }
        self.sync = Some((role, "starting…".into()));
        Ok(vec![Cmd::Sync { role, from }])
    }

    // ----------------------------------------------------------------- keys

    pub fn on_search_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Enter | KeyCode::Down | KeyCode::Up => self.searching = false,
            KeyCode::Esc => {
                self.search = TextInput::default();
                self.searching = false;
                self.refilter();
            }
            _ => {
                if self.search.on_key(key) {
                    self.refilter();
                }
            }
        }
    }

    pub fn on_key(&mut self, code: KeyCode) -> Vec<Cmd> {
        // Keys that work on an invoice, both in the list and in the reader.
        match code {
            KeyCode::Char('y') => {
                let number = self.current().map(|m| m.ksef_number.clone());
                return number
                    .map(|n| Cmd::Copy { what: "KSeF number", text: Zeroizing::new(n) })
                    .into_iter()
                    .collect();
            }
            KeyCode::Char('s') => {
                let Some(m) = self.current() else { return Vec::new() };
                if !self.archived.contains(&m.ksef_number) {
                    return self.open_current();
                }
                let name = format!("{} {}", m.issue_date, m.invoice_number);
                return vec![Cmd::SaveXml { ksef_number: m.ksef_number.clone(), name }];
            }
            _ => {}
        }
        if self.open.is_some() {
            return self.on_reader_key(code);
        }
        let view = self.view_mut();
        if navigate(code, &mut view.sel, view.visible.len()) {
            return self.load_preview();
        }
        match code {
            KeyCode::Enter => return self.open_current(),
            KeyCode::Left | KeyCode::Right => {
                let i = Role::ALL.iter().position(|r| *r == self.role()).unwrap_or(0);
                let step = if code == KeyCode::Right { 1 } else { Role::ALL.len() - 1 };
                self.role = Some(Role::ALL[(i + step) % Role::ALL.len()]);
                self.refilter();
                let mut cmds = self.load_if_new();
                cmds.extend(self.load_preview());
                return cmds;
            }
            KeyCode::Char('/') => self.searching = true,
            KeyCode::Esc => {
                self.search = TextInput::default();
                self.refilter();
            }
            KeyCode::Char('o') => {
                self.sort = match self.sort {
                    Sort::Newest => Sort::Amount,
                    Sort::Amount => Sort::Company,
                    Sort::Company => Sort::Newest,
                };
                self.refilter();
            }
            KeyCode::Char('r') if !self.view().loading => return self.query(0),
            KeyCode::Char('n') if !self.view().loading => {
                if let Some(page) = self.view().next_page {
                    return self.query(page);
                }
            }
            _ => {}
        }
        Vec::new()
    }

    fn open_current(&mut self) -> Vec<Cmd> {
        let Some(number) = self.current().map(|m| m.ksef_number.clone()) else { return Vec::new() };
        let xml = match self.documents.get(&number) {
            Some(Document::Ready { doc: Err(_), xml, .. }) => Some(pretty_xml(xml)),
            _ => None,
        };
        self.open = Some(Reader { ksef_number: number, xml, scroll: 0 });
        self.fetch(true)
    }

    fn on_reader_key(&mut self, code: KeyCode) -> Vec<Cmd> {
        let Some(reader) = &mut self.open else { return Vec::new() };
        match code {
            KeyCode::Esc | KeyCode::Enter | KeyCode::Backspace | KeyCode::Char('q') => self.open = None,
            KeyCode::Char('v') => {
                reader.scroll = 0;
                reader.xml = match (&reader.xml, self.documents.get(&reader.ksef_number)) {
                    (None, Some(Document::Ready { xml, .. })) => Some(pretty_xml(xml)),
                    (Some(_), Some(Document::Ready { doc: Err(_), .. })) => return Vec::new(),
                    _ => None,
                };
            }
            KeyCode::Left | KeyCode::Right => {
                let view = self.view_mut();
                let step = if code == KeyCode::Right { KeyCode::Down } else { KeyCode::Up };
                let before = view.sel;
                navigate(step, &mut view.sel, view.visible.len());
                if view.sel != before {
                    return self.open_current();
                }
            }
            // The renderer limits the scroll to the length of the content.
            code => {
                navigate(code, &mut reader.scroll, usize::MAX);
            }
        }
        Vec::new()
    }
}
