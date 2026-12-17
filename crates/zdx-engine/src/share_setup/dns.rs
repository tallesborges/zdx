//! Whether a hostname already has address records, before setup attaches it
//! to a Worker as a custom domain. wrangler takes over existing records and
//! other Workers' domains without asking when it has no terminal, so setup
//! refuses any hostname that resolves.

/// What a lookup of the hostname found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostLookup {
    /// It has address records (or a CNAME): something already uses it.
    InUse,
    /// The name has no address records.
    Free,
}

/// Looks the hostname up with the system resolver. Only a definite "no such
/// name" or "no address" counts as free; any other failure is an error, so
/// setup stops instead of guessing.
///
/// # Errors
/// Returns an error when the resolver fails for another reason (offline,
/// timeout, server failure).
#[cfg(unix)]
pub fn lookup(host: &str) -> anyhow::Result<HostLookup> {
    use std::ffi::CString;

    use anyhow::Context as _;

    let name = CString::new(host).with_context(|| format!("invalid hostname {host:?}"))?;
    // SAFETY: an all-zero addrinfo is a valid hints value (no flags, any
    // family), and only the fields set below are read by getaddrinfo.
    let mut hints: libc::addrinfo = unsafe { std::mem::zeroed() };
    hints.ai_socktype = libc::SOCK_STREAM;
    let mut result: *mut libc::addrinfo = std::ptr::null_mut();
    // SAFETY: `name` is a valid NUL-terminated string, `hints` lives for the
    // call, and `result` is freed below when the call succeeds.
    let code = unsafe {
        libc::getaddrinfo(
            name.as_ptr(),
            std::ptr::null(),
            &raw const hints,
            &raw mut result,
        )
    };
    if code == 0 {
        // SAFETY: getaddrinfo succeeded, so `result` is a list it allocated.
        unsafe { libc::freeaddrinfo(result) };
        return Ok(HostLookup::InUse);
    }
    if code == libc::EAI_NONAME || is_no_data(code) {
        return Ok(HostLookup::Free);
    }
    // SAFETY: gai_strerror returns a static NUL-terminated message.
    let message = unsafe { std::ffi::CStr::from_ptr(libc::gai_strerror(code)) }
        .to_string_lossy()
        .into_owned();
    anyhow::bail!("could not look up {host} ({message}); check the network and try again")
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn is_no_data(code: i32) -> bool {
    code == libc::EAI_NODATA
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn is_no_data(_code: i32) -> bool {
    false
}

/// Without a resolver that tells "no such name" apart from a failure, only
/// an answer counts: every failure stops setup.
///
/// # Errors
/// Always, when the name does not resolve.
#[cfg(not(unix))]
pub fn lookup(host: &str) -> anyhow::Result<HostLookup> {
    use std::net::ToSocketAddrs as _;
    match (host, 443).to_socket_addrs() {
        Ok(_) => Ok(HostLookup::InUse),
        Err(error) => anyhow::bail!("could not look up {host}: {error}"),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn localhost_is_in_use() {
        assert_eq!(lookup("localhost").unwrap(), HostLookup::InUse);
    }
}
