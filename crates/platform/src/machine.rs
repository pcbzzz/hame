//! This machine as people know it.

/// The host name, which a device joins your network under unless renamed.
pub fn name() -> String {
    #[cfg(unix)]
    let name = rustix::system::uname()
        .nodename()
        .to_string_lossy()
        .into_owned();
    #[cfg(windows)]
    let name = std::env::var("COMPUTERNAME").unwrap_or_default();

    // macOS reports `name.local` on some networks.
    name.trim_end_matches(".local").to_string()
}
