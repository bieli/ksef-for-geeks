//! Connection profiles (`config.toml`). Secrets are never written here: a
//! profile says where the KSeF token comes from, not what it is.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use ksef_rs::{ContextIdentifier, Environment, Nip};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Where saved XML/CSV files go. Default: the user's download directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_dir: Option<PathBuf>,
    #[serde(default, rename = "profile", skip_serializing_if = "Vec::is_empty")]
    pub profiles: Vec<Profile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub name: String,
    /// `test`, `demo` or `prod`.
    pub env: String,
    /// NIP, internal id (`NIP-XXXXX`) or NIP-VAT UE.
    pub context: String,
    /// Environment variable that holds the KSeF token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_env: Option<String>,
    /// Shell command that prints the KSeF token, e.g. `pass show ksef/acme`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_command: Option<String>,
    /// PEM certificate (chain) and PKCS#8 key for XAdES login.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cert: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<PathBuf>,
}

/// How to log in.
#[derive(Clone)]
pub enum Credentials {
    Token(Zeroizing<String>),
    TokenCommand(String),
    Certificate {
        cert: PathBuf,
        key: PathBuf,
    },
    /// TEST only: random NIP, self-signed seal, sample invoices.
    Sandbox,
}

#[derive(Clone)]
pub struct LoginRequest {
    pub env: Environment,
    /// `None` only for the sandbox, which makes up its own NIP.
    pub context: Option<ContextIdentifier>,
    pub credentials: Credentials,
}

impl Profile {
    /// `Ok(None)` means the token has to be typed in.
    pub fn login_request(&self) -> Result<Option<LoginRequest>> {
        let credentials = match (&self.token_env, &self.token_command, &self.cert, &self.key) {
            (Some(var), ..) => {
                let token = std::env::var(var).with_context(|| format!("environment variable {var} is not set"))?;
                Credentials::Token(Zeroizing::new(token))
            }
            (_, Some(cmd), ..) => Credentials::TokenCommand(cmd.clone()),
            (_, _, Some(cert), Some(key)) => {
                Credentials::Certificate { cert: expand_home(cert), key: expand_home(key) }
            }
            (_, _, None, None) => return Ok(None),
            _ => bail!("profile `{}` needs both `cert` and `key`", self.name),
        };
        Ok(Some(LoginRequest { env: parse_env(&self.env)?, context: Some(parse_context(&self.context)?), credentials }))
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(s) => toml::from_str(&s).with_context(|| format!("invalid config {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
        }
    }

    /// Appends a profile to the file, leaving the user's formatting and comments alone.
    pub fn append_profile(path: &Path, profile: &Profile) -> Result<()> {
        use std::io::Write as _;
        let one = Config { download_dir: None, profiles: vec![profile.clone()] };
        let text = toml::to_string(&one)?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
        write!(file, "\n{text}")?;
        Ok(())
    }
}

pub fn parse_env(s: &str) -> Result<Environment> {
    Ok(match s.trim().to_ascii_lowercase().as_str() {
        "test" => Environment::Test,
        "demo" => Environment::Demo,
        "prod" | "production" => Environment::Production,
        other => bail!("unknown environment `{other}` (use test, demo or prod)"),
    })
}

/// Recognises the context type from its format.
pub fn parse_context(s: &str) -> Result<ContextIdentifier> {
    let s = s.trim();
    if let Some((nip, rest)) = s.split_once('-')
        && let Ok(nip) = Nip::parse(nip)
    {
        if rest.len() == 5 && rest.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(ContextIdentifier::InternalId(format!("{nip}-{rest}")));
        }
        if rest.get(..2).is_some_and(|c| c.bytes().all(|b| b.is_ascii_uppercase())) {
            return Ok(ContextIdentifier::NipVatUe(format!("{nip}-{rest}")));
        }
    }
    Ok(ContextIdentifier::nip(&Nip::parse(s)?))
}

pub fn expand_home(p: &Path) -> PathBuf {
    match (p.strip_prefix("~"), directories::BaseDirs::new()) {
        (Ok(rest), Some(dirs)) => dirs.home_dir().join(rest),
        _ => p.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_context_types() {
        assert!(matches!(parse_context("526-587-76-35").unwrap(), ContextIdentifier::Nip(n) if n == "5265877635"));
        assert!(matches!(parse_context("5265877635-12345").unwrap(), ContextIdentifier::InternalId(_)));
        assert!(matches!(parse_context("5265877635-DE123456789").unwrap(), ContextIdentifier::NipVatUe(_)));
        assert!(parse_context("1234567890").is_err());
    }

    #[test]
    fn appended_profiles_load_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/config.toml");
        let mut p = Profile {
            name: "acme".into(),
            env: "test".into(),
            context: "5265877635".into(),
            token_env: None,
            token_command: Some("pass show \"ksef\"".into()),
            cert: None,
            key: None,
        };
        Config::append_profile(&path, &p).unwrap();
        p.name = "second".into();
        Config::append_profile(&path, &p).unwrap();
        let cfg = Config::load(&path).unwrap();
        assert_eq!(cfg.profiles.len(), 2);
        assert_eq!(cfg.profiles[1], p);
        assert!(matches!(cfg.profiles[0].login_request().unwrap().unwrap().credentials, Credentials::TokenCommand(_)));
    }

    #[test]
    fn missing_config_is_empty_but_typos_are_errors() {
        assert!(Config::load(Path::new("/nonexistent/x.toml")).unwrap().profiles.is_empty());
        assert!(toml::from_str::<Config>("[[profile]]\nname='a'\nenv='test'\ncontext='1'\ntoken='secret'").is_err());
    }
}
