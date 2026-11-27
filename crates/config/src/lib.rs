//! Settings for harness: parsing config files, merging the cascade (global → workspace →
//! project → session) with each value's source, and resolving a folder to its workspace
//! and project. Pure apart from parsing text; the daemon does the file reading, caching and
//! watching. See docs/architecture/config.md.

pub mod file;
pub mod location;
pub mod merge;

pub use file::{ConfigFile, Parsed, parse};
pub use location::{Location, expand_home, files, locate};
pub use merge::{DEFAULT_MODE, DEFAULT_MODEL, Layer, merge};
