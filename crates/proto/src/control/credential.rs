//! Provider credentials as clients see them. Secrets only ever travel from a local client
//! to the daemon; nothing sends them back.

use std::fmt;

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::control::Control;
use crate::rpc::Method;

/// A stable credential id like `anthropic-3fa2c1`. Never reused, and recorded on every
/// block a model produces with it.
pub type CredentialId = String;

/// A secret value: its memory is wiped when it's dropped, and its `Debug` output never shows
/// it. Copies made outside it (a frame's bytes, an HTTP library's header) aren't wiped.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(Zeroizing<String>);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(Zeroizing::new(value.into()))
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    /// The last four characters, for telling keys apart in lists.
    pub fn hint(&self) -> String {
        let start = self.0.char_indices().rev().nth(3).map_or(0, |(at, _)| at);

        self.0[start..].to_string()
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

/// What the daemon knows about a credential, without the secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialInfo {
    pub id: CredentialId,
    /// e.g. `anthropic`.
    pub provider: String,
    pub label: Option<String>,
    /// The secret's last four characters.
    pub hint: String,
    /// Milliseconds since the Unix epoch.
    pub created_at: i64,
    /// The credential used for this provider when nothing else is chosen.
    pub is_default: bool,
}

/// Stores a provider credential. Local clients only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialAdd {
    /// e.g. `anthropic`.
    pub provider: String,
    #[serde(default)]
    pub label: Option<String>,
    pub secret: Secret,
    /// Check the credential with the provider before storing it.
    #[serde(default = "CredentialAdd::verify_by_default")]
    pub verify: bool,
}

impl Method for CredentialAdd {
    type Service = Control;
    const NAME: &'static str = "credential.add";
    type Output = CredentialInfo;
}

impl CredentialAdd {
    fn verify_by_default() -> bool {
        true
    }
}

/// The stored credentials, without their secrets.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CredentialList {}

impl Method for CredentialList {
    type Service = Control;
    const NAME: &'static str = "credential.list";
    type Output = Credentials;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Credentials {
    pub credentials: Vec<CredentialInfo>,
}

/// Removes a credential. Local clients only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialRemove {
    pub id: CredentialId,
}

impl Method for CredentialRemove {
    type Service = Control;
    const NAME: &'static str = "credential.remove";
    type Output = CredentialInfo;
}

/// Makes a credential its provider's default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialSetDefault {
    pub id: CredentialId,
}

impl Method for CredentialSetDefault {
    type Service = Control;
    const NAME: &'static str = "credential.set_default";
    type Output = CredentialInfo;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_never_shows_in_debug_output() {
        let secret = Secret::new("sk-ant-api03-abcdWXYZ");
        assert_eq!(format!("{secret:?}"), "Secret(<redacted>)");
        assert_eq!(secret.hint(), "WXYZ");
        assert_eq!(Secret::new("ab").hint(), "ab");
        assert_eq!(
            serde_json::to_string(&secret).unwrap(),
            "\"sk-ant-api03-abcdWXYZ\""
        );
    }
}
