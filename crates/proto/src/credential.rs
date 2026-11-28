//! Provider credentials as clients see them. Secrets only ever travel from a local client
//! to the daemon; nothing sends them back.

use std::fmt;

use serde::{Deserialize, Serialize};

/// A stable credential id like `anthropic-3fa2c1`. Never reused, and recorded on every
/// block a model produces with it.
pub type CredentialId = String;

/// A secret value. Its `Debug` output never shows it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    /// The last four characters, for telling keys apart in lists.
    pub fn hint(&self) -> String {
        let chars: Vec<char> = self.0.chars().collect();
        chars[chars.len().saturating_sub(4)..].iter().collect()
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
