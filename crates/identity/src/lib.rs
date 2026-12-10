//! Who your devices are (docs/architecture/identity.md): each device's key, the admin keys
//! that change the device list, and the device list itself, a log of signed operations.

mod admin;
mod fixed;
mod log;
mod pair;
mod snapshot;
mod sync;
mod text;

pub use admin::{AdminKey, AdminSigner, KeyFileError, SoftwareKey};
pub use hame_proto::control::device::DeviceKind;
pub use iroh_base::{PublicKey as DeviceKey, SecretKey as DeviceSecret};
pub use log::{Change, Device, Log, LogError, OpId, Operation, Signed, UserId};
pub use pair::{BadLink, JoinReply, JoinRequest, Link, Token};
pub use snapshot::Snapshot;
pub use sync::{Back, Have, Missing};
pub use text::{TextError, from_text, to_text};
