//! What the logged-in session may do.
//!
//! KSeF puts the effective permissions into the access token (a JWT). We only
//! read them to enable or disable features in the UI: the server stays the
//! authority, so an unreadable token means "try it and see", not "denied".

use std::collections::BTreeSet;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::Value;

use crate::text::clean;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Capability {
    ReadInvoices,
    SendOnline,
    SendBatch,
    ViewSessions,
    ViewGrants,
    ManageGrants,
}

impl Capability {
    /// Any of these permissions is enough (per the official API specification).
    pub fn any_of(self) -> &'static [&'static str] {
        match self {
            Self::ReadInvoices => &["InvoiceRead"],
            Self::SendOnline => &["InvoiceWrite", "PefInvoiceWrite", "EnforcementOperations"],
            Self::SendBatch => &["InvoiceWrite", "EnforcementOperations"],
            Self::ViewSessions => &["Introspection", "InvoiceWrite", "PefInvoiceWrite", "EnforcementOperations"],
            Self::ViewGrants => &["CredentialsRead", "CredentialsManage", "SubunitManage"],
            Self::ManageGrants => &["CredentialsManage"],
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Access {
    /// `None` when the token could not be read.
    pub permissions: Option<BTreeSet<String>>,
    pub method: String,
    pub subject: String,
}

impl Access {
    /// Reads the claims of an access token.
    pub fn from_jwt(token: &str) -> Self {
        let claims = token
            .split('.')
            .nth(1)
            .and_then(|p| URL_SAFE_NO_PAD.decode(p.trim_end_matches('=')).ok())
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
        let Some(claims) = claims else { return Self::default() };

        // Lists are JSON arrays serialised into a string: "per": "[\"Owner\"]".
        let list = |key: &str| -> Option<BTreeSet<String>> {
            match claims.get(key)? {
                Value::String(s) => serde_json::from_str(s).ok(),
                other => serde_json::from_value(other.clone()).ok(),
            }
        };
        let excluded = list("pec").unwrap_or_default();
        let permissions = list("per").map(|p| p.difference(&excluded).cloned().collect());

        let subject: Value =
            claims.get("sud").and_then(Value::as_str).and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();
        let name = |key: &str| subject.get(key).and_then(Value::as_str).map(clean).filter(|s| !s.is_empty());
        Self {
            permissions,
            method: claims.get("aum").and_then(Value::as_str).map(clean).unwrap_or_default(),
            subject: name("commonName").or_else(|| name("organizationName")).unwrap_or_default(),
        }
    }

    pub fn is_owner(&self) -> bool {
        self.permissions.as_ref().is_some_and(|p| p.contains("Owner"))
    }

    pub fn can(&self, cap: Capability) -> bool {
        match &self.permissions {
            None => true,
            Some(p) => p.contains("Owner") || cap.any_of().iter().any(|x| p.contains(*x)),
        }
    }

    pub fn describe(&self) -> String {
        match &self.permissions {
            None => "unknown".to_owned(),
            Some(p) if p.is_empty() => "none".to_owned(),
            Some(p) => p.iter().map(|s| clean(s)).collect::<Vec<_>>().join(", "),
        }
    }
}

#[cfg(test)]
pub(crate) fn fake_jwt(permissions: &[&str]) -> String {
    let per = serde_json::to_string(permissions).unwrap();
    let claims = serde_json::json!({
        "aum": "Token", "per": per, "pec": "[]",
        "sud": "{\"commonName\":\"Sandbox seal\"}",
    });
    format!("h.{}.s", URL_SAFE_NO_PAD.encode(claims.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_permissions_from_the_token() {
        let a = Access::from_jwt(&fake_jwt(&["InvoiceRead", "Introspection"]));
        assert!(a.can(Capability::ReadInvoices) && a.can(Capability::ViewSessions));
        assert!(!a.can(Capability::SendOnline) && !a.can(Capability::ManageGrants));
        assert_eq!((a.method.as_str(), a.subject.as_str()), ("Token", "Sandbox seal"));
    }

    #[test]
    fn owner_can_do_everything() {
        let a = Access::from_jwt(&fake_jwt(&["Owner"]));
        assert!(a.is_owner() && a.can(Capability::ManageGrants) && a.can(Capability::SendBatch));
    }

    #[test]
    fn unreadable_token_does_not_lock_features() {
        assert!(Access::from_jwt("garbage").can(Capability::SendOnline));
    }
}
