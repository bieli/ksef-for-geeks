//! Local archive. Invoices in KSeF are immutable and the API allows only a few
//! dozen downloads per hour, so everything fetched once is kept:
//!
//! ```text
//! <data>/<env>/<context>/metadata.json   search results, per role
//! <data>/<env>/<context>/sync.json       checkpoints of incremental syncs
//! <data>/<env>/<context>/xml/<KSeF number>.xml
//! <data>/<env>/<context>/upo/...
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use anyhow::{Context as _, Result, bail};
use jiff::Timestamp;
use ksef_rs::invoices::{InvoiceMetadata, SubjectType};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::text::{csv_text, file_name};

/// Our role on an invoice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Received,
    Issued,
    ThirdParty,
    Authorized,
}

impl Role {
    pub const ALL: [Self; 4] = [Self::Received, Self::Issued, Self::ThirdParty, Self::Authorized];

    pub fn label(self) -> &'static str {
        match self {
            Self::Received => "Received",
            Self::Issued => "Issued",
            Self::ThirdParty => "Third party",
            Self::Authorized => "Authorised",
        }
    }

    pub fn subject(self) -> SubjectType {
        match self {
            Self::Received => SubjectType::Subject2,
            Self::Issued => SubjectType::Subject1,
            Self::ThirdParty => SubjectType::Subject3,
            Self::Authorized => SubjectType::SubjectAuthorized,
        }
    }
}

pub type MetadataCache = BTreeMap<Role, BTreeMap<String, InvoiceMetadata>>;

/// Upper bound for one unpacked file, against ZIP bombs.
const MAX_ENTRY: u64 = 512 * 1024 * 1024;

#[derive(Deserialize)]
struct PackageMetadata {
    #[serde(default)]
    invoices: Vec<InvoiceMetadata>,
}

#[derive(Debug)]
pub struct Store {
    root: PathBuf,
    /// Serialises read-modify-write of the JSON files between tasks.
    lock: Mutex<()>,
}

/// `5265877635-20260201-0123456789AB-CD`. Checked before a KSeF number becomes a path.
pub fn is_ksef_number(s: &str) -> bool {
    (35..=36).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'-')
}

impl Store {
    pub fn open(data_dir: &Path, env: &str, context: &str) -> Result<Self> {
        let root = data_dir.join(file_name(&env.to_lowercase())).join(file_name(context));
        for dir in ["xml", "upo"] {
            create_private_dir(&root.join(dir))?;
        }
        Ok(Self { root, lock: Mutex::new(()) })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn xml_path(&self, ksef_number: &str) -> Result<PathBuf> {
        if !is_ksef_number(ksef_number) {
            bail!("unexpected KSeF number format: {}", crate::text::clean(ksef_number));
        }
        Ok(self.root.join("xml").join(format!("{ksef_number}.xml")))
    }

    pub fn read_xml(&self, ksef_number: &str) -> Option<String> {
        fs::read_to_string(self.xml_path(ksef_number).ok()?).ok()
    }

    pub fn save_xml(&self, ksef_number: &str, xml: &[u8]) -> Result<()> {
        write_atomic(&self.xml_path(ksef_number)?, xml)
    }

    pub fn save_upo(&self, name: &str, xml: &str) -> Result<PathBuf> {
        let path = self.root.join("upo").join(format!("{}.xml", file_name(name)));
        write_atomic(&path, xml.as_bytes())?;
        Ok(path)
    }

    /// KSeF numbers with the XML in the archive.
    pub fn archived(&self) -> BTreeSet<String> {
        let Ok(dir) = fs::read_dir(self.root.join("xml")) else { return BTreeSet::new() };
        dir.flatten()
            .filter_map(|e| e.file_name().to_str()?.strip_suffix(".xml").map(str::to_owned))
            .filter(|n| is_ksef_number(n))
            .collect()
    }

    pub fn metadata(&self) -> Result<MetadataCache> {
        read_json(&self.root.join("metadata.json"))
    }

    pub fn merge_metadata(&self, role: Role, invoices: &[InvoiceMetadata]) -> Result<()> {
        if invoices.is_empty() {
            return Ok(());
        }
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let mut all = self.metadata()?;
        all.entry(role).or_default().extend(invoices.iter().map(|m| (m.ksef_number.clone(), m.clone())));
        write_atomic(&self.root.join("metadata.json"), &serde_json::to_vec(&all)?)
    }

    pub fn checkpoints(&self) -> Result<BTreeMap<Role, Timestamp>> {
        read_json(&self.root.join("sync.json"))
    }

    pub fn set_checkpoint(&self, role: Role, at: Timestamp) -> Result<()> {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let mut all = self.checkpoints()?;
        all.insert(role, at);
        write_atomic(&self.root.join("sync.json"), &serde_json::to_vec(&all)?)
    }

    /// Unpacks an export package into the archive. Returns the metadata of the
    /// invoices and how many XML files were new.
    pub fn import_package(&self, role: Role, zip: Vec<u8>) -> Result<(Vec<InvoiceMetadata>, usize)> {
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(zip)).context("the export is not a ZIP archive")?;
        let (mut metadata, mut new) = (Vec::new(), 0);
        for i in 0..archive.len() {
            let file = archive.by_index(i)?;
            let name = file.name()?.into_owned();
            let number = name.strip_suffix(".xml").filter(|n| is_ksef_number(n)).map(str::to_owned);
            if number.is_none() && name != "_metadata.json" {
                continue;
            }
            let mut content = Vec::new();
            file.take(MAX_ENTRY + 1).read_to_end(&mut content)?;
            if content.len() as u64 > MAX_ENTRY {
                bail!("{name} in the export package is too large");
            }
            match number {
                Some(n) => {
                    new += usize::from(!self.xml_path(&n)?.exists());
                    self.save_xml(&n, &content)?;
                }
                None => {
                    metadata = serde_json::from_slice::<PackageMetadata>(&content)
                        .context("cannot read _metadata.json of the export package")?
                        .invoices;
                }
            }
        }
        self.merge_metadata(role, &metadata)?;
        Ok((metadata, new))
    }
}

fn read_json<T: DeserializeOwned + Default>(path: &Path) -> Result<T> {
    match fs::read(path) {
        Ok(b) => serde_json::from_slice(&b).with_context(|| format!("corrupted {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
    }
}

fn create_private_dir(path: &Path) -> Result<()> {
    let mut b = fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(path).with_context(|| format!("cannot create {}", path.display()))
}

fn private_file() -> fs::OpenOptions {
    let mut o = fs::OpenOptions::new();
    o.write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o
}

fn write_atomic(path: &Path, content: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    let write = || -> std::io::Result<()> {
        let mut f = private_file().create(true).truncate(true).open(&tmp)?;
        f.write_all(content)?;
        f.sync_all()?;
        fs::rename(&tmp, path)
    };
    write().with_context(|| format!("cannot write {}", path.display()))
}

/// Writes a new file, adding ` (1)`, ` (2)`... instead of overwriting anything.
pub fn save_new(dir: &Path, stem: &str, ext: &str, content: &[u8]) -> Result<PathBuf> {
    fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let stem = file_name(stem);
    for i in 0..1000 {
        let path = dir.join(if i == 0 { format!("{stem}.{ext}") } else { format!("{stem} ({i}).{ext}") });
        match private_file().create_new(true).open(&path) {
            Ok(mut f) => {
                f.write_all(content).with_context(|| format!("cannot write {}", path.display()))?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e).with_context(|| format!("cannot write {}", path.display())),
        }
    }
    bail!("too many files named {stem}.{ext} in {}", dir.display())
}

pub fn csv<'a>(rows: impl IntoIterator<Item = &'a InvoiceMetadata>) -> String {
    let mut out = String::from(
        "ksef_number,invoice_number,issue_date,invoicing_date,type,seller_nip,seller_name,buyer_id,buyer_name,net,vat,gross,currency\n",
    );
    for m in rows {
        let opt = |s: &Option<String>| csv_text(s.as_deref().unwrap_or_default());
        out.push_str(
            &[
                csv_text(&m.ksef_number),
                csv_text(&m.invoice_number),
                m.issue_date.to_string(),
                m.invoicing_date.to_string(),
                format!("{:?}", m.invoice_type),
                csv_text(&m.seller.nip),
                opt(&m.seller.name),
                opt(&m.buyer.identifier.value),
                opt(&m.buyer.name),
                format!("{:.2}", m.net_amount),
                format!("{:.2}", m.vat_amount),
                format!("{:.2}", m.gross_amount),
                csv_text(&m.currency),
            ]
            .join(","),
        );
        out.push('\n');
    }
    out
}

#[cfg(test)]
pub(crate) fn sample_metadata(n: u32, seller: &str, gross: f64) -> InvoiceMetadata {
    serde_json::from_value(serde_json::json!({
        "ksefNumber": format!("5265877635-20260201-0123456789{n:02X}-CD"),
        "invoiceNumber": format!("FV/{n}/2026"),
        "issueDate": format!("2026-02-{:02}", (n % 28) + 1),
        "invoicingDate": "2026-02-01T10:00:00Z", "acquisitionDate": "2026-02-01T10:00:00Z",
        "permanentStorageDate": "2026-02-01T10:00:00Z",
        "seller": {"nip": "5265877635", "name": seller},
        "buyer": {"identifier": {"type": "Nip", "value": "5260250274"}, "name": "Buyer S.A."},
        "netAmount": gross / 1.23, "grossAmount": gross, "vatAmount": gross - gross / 1.23, "currency": "PLN",
        "invoicingMode": "Online", "invoiceType": "Vat",
        "formCode": {"systemCode": "FA (3)", "schemaVersion": "1-0E", "value": "FA"},
        "isSelfInvoicing": false, "hasAttachment": false, "invoiceHash": "YWJj+/8=",
    }))
    .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_and_checkpoints_persist() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), "TEST", "5265877635").unwrap();
        s.merge_metadata(Role::Received, &[sample_metadata(1, "A", 1.0)]).unwrap();
        s.merge_metadata(Role::Received, &[sample_metadata(1, "A", 1.0), sample_metadata(2, "B", 2.0)]).unwrap();
        s.merge_metadata(Role::Issued, &[sample_metadata(3, "C", 3.0)]).unwrap();
        let t: Timestamp = "2026-02-01T00:00:00Z".parse().unwrap();
        s.set_checkpoint(Role::Received, t).unwrap();

        let s = Store::open(dir.path(), "TEST", "5265877635").unwrap();
        let m = s.metadata().unwrap();
        assert_eq!((m[&Role::Received].len(), m[&Role::Issued].len()), (2, 1));
        assert_eq!(s.checkpoints().unwrap()[&Role::Received], t);
    }

    #[test]
    fn rejects_numbers_that_are_not_ksef_numbers() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), "TEST", "1").unwrap();
        assert!(s.save_xml("../../../../../../../../tmp/evil-file-xx", b"x").is_err());
    }

    #[test]
    fn imports_only_known_files_from_a_package() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), "TEST", "1").unwrap();
        let m = sample_metadata(1, "A", 1.0);
        let mut z = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let o = zip::write::SimpleFileOptions::default();
        for (name, body) in [
            (format!("{}.xml", m.ksef_number), b"<a/>".to_vec()),
            ("../evil.xml".to_owned(), b"x".to_vec()),
            ("_metadata.json".to_owned(), serde_json::to_vec(&serde_json::json!({ "invoices": [m] })).unwrap()),
        ] {
            z.start_file(name, o).unwrap();
            z.write_all(&body).unwrap();
        }
        let bytes = z.finish().unwrap().into_inner();
        let (meta, new) = s.import_package(Role::Received, bytes.clone()).unwrap();
        assert_eq!((meta.len(), new), (1, 1));
        assert_eq!(s.import_package(Role::Received, bytes).unwrap().1, 0, "second import brings nothing new");
        assert_eq!(s.archived().len(), 1);
        assert_eq!(s.read_xml(&meta[0].ksef_number).unwrap(), "<a/>");
        assert!(!dir.path().join("test/evil.xml").exists() && !dir.path().join("test/1/evil.xml").exists());
    }

    #[test]
    fn never_overwrites_saved_files() {
        let dir = tempfile::tempdir().unwrap();
        let a = save_new(dir.path(), "FV/1", "xml", b"1").unwrap();
        let b = save_new(dir.path(), "FV/1", "xml", b"2").unwrap();
        assert_ne!(a, b);
        assert_eq!(fs::read(a).unwrap(), b"1");
    }
}
