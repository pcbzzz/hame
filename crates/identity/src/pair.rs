//! Pairing (docs/architecture/identity.md#adding-a-device-pairing): a link carrying the
//! inviting node's key and a one-time token, a code both screens show, and the messages a
//! joining node and the inviting node exchange.

use std::fmt;
use std::net::SocketAddr;
use std::str::FromStr;

use iroh_base::PublicKey;
use serde::{Deserialize, Serialize};

use crate::admin::AdminKey;
use crate::log::Signed;

/// A one-time token: random, sent only in the link, kept by the inviting node as a hash.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Token([u8; 16]);

impl Token {
    pub fn generate() -> Self {
        let mut bytes = [0; 16];
        rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut bytes);
        Self(bytes)
    }

    pub fn hash(&self) -> [u8; 32] {
        *blake3::hash(&self.0).as_bytes()
    }
}

/// `hame:pair/<node key>/<token>?at=<ip:port>,…`, shown as text and as a QR code. The
/// addresses let a device on the same network connect without looking the key up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub node: PublicKey,
    pub token: Token,
    pub addrs: Vec<SocketAddr>,
}

#[derive(Debug, thiserror::Error)]
#[error("not a pairing link: expected hame:pair/<key>/<token>")]
pub struct BadLink;

impl fmt::Display for Link {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "hame:pair/{}/", self.node)?;
        self.token.0.iter().try_for_each(|b| write!(f, "{b:02x}"))?;
        let addrs: Vec<String> = self.addrs.iter().map(SocketAddr::to_string).collect();
        match addrs.is_empty() {
            true => Ok(()),
            false => write!(f, "?at={}", addrs.join(",")),
        }
    }
}

impl FromStr for Link {
    type Err = BadLink;

    fn from_str(s: &str) -> Result<Self, BadLink> {
        let rest = s.trim().strip_prefix("hame:pair/").ok_or(BadLink)?;
        let (rest, addrs) = match rest.split_once("?at=") {
            Some((rest, addrs)) => (
                rest,
                addrs
                    .split(',')
                    .map(str::parse)
                    .collect::<Result<_, _>>()
                    .map_err(|_| BadLink)?,
            ),
            None => (rest, Vec::new()),
        };
        let (node, token) = rest.split_once('/').ok_or(BadLink)?;
        let node = node.parse().map_err(|_| BadLink)?;
        let token: Vec<u8> = (0..token.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(token.get(i..i + 2)?, 16).ok())
            .collect::<Option<_>>()
            .ok_or(BadLink)?;

        Ok(Self {
            node,
            token: Token(token.try_into().map_err(|_| BadLink)?),
            addrs,
        })
    }
}

impl Link {
    /// The six digits both screens show: someone who used a photographed link first gets a
    /// different joining key, so a code that isn't on your new device's screen.
    pub fn code(&self, joiner: PublicKey) -> String {
        let mut hasher = blake3::Hasher::new_derive_key("hame pairing code v1");
        hasher.update(self.node.as_bytes());
        hasher.update(joiner.as_bytes());
        hasher.update(&self.token.0);
        let digest = hasher.finalize();
        let number = u32::from_le_bytes(digest.as_bytes()[..4].try_into().expect("4 bytes"));

        format!("{:06}", number % 1_000_000)
    }
}

/// What a joining node sends first, over the pairing ALPN.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JoinRequest {
    pub token: Token,
    pub name: String,
    /// Its admin key, if it can be an admin.
    pub admin: Option<AdminKey>,
    /// Its addresses, so the inviting node can reach it without looking it up.
    pub addrs: Vec<SocketAddr>,
}

/// The inviting node's answer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum JoinReply {
    /// The device list with the joiner added, in accepted order.
    Joined(Vec<Signed>),
    Refused(String),
}
