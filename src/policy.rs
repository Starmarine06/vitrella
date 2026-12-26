//! Rules for which pages may talk to the host and where they may navigate.
//!
//! Kept free of Servo types so the rules can be unit tested without building the engine.

use url::{Origin, Url};

/// Starts the console message that carries a page's IPC message.
pub const IPC_PREFIX: &str = "\u{1}ipc:";

/// What a console message from a page means to the host.
#[derive(Debug, PartialEq, Eq)]
pub enum ConsoleMessage<'a> {
    /// An IPC message from the top document, with its text.
    Ipc(&'a str),
    /// Starts like an IPC message but lacks this view's token, so a frame or a script forged it.
    Rejected,
    /// Ordinary console output.
    Other,
}

/// Sorts a console message. Only the top document receives the token (see `lib.rs`), so frames
/// cannot produce an `Ipc` message.
pub fn parse_console<'a>(message: &'a str, token: &str) -> ConsoleMessage<'a> {
    let Some(rest) = message.strip_prefix(IPC_PREFIX) else {
        return ConsoleMessage::Other;
    };
    match rest.strip_prefix(token).and_then(|rest| rest.strip_prefix(':')) {
        Some(text) => ConsoleMessage::Ipc(text),
        None => ConsoleMessage::Rejected,
    }
}

/// A token that only the top document of one view knows.
///
/// Drawn from the operating system's random source on Windows.
pub fn new_token() -> String {
    let mut bytes = [0u8; 16];
    random_bytes(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(windows)]
fn random_bytes(buffer: &mut [u8]) {
    use std::ffi::c_void;

    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptGenRandom(algorithm: *mut c_void, buffer: *mut u8, length: u32, flags: u32) -> i32;
    }
    const USE_SYSTEM_PREFERRED_RNG: u32 = 0x2;
    // SAFETY: the buffer is valid for `length` bytes and no algorithm handle is passed.
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            buffer.as_mut_ptr(),
            buffer.len() as u32,
            USE_SYSTEM_PREFERRED_RNG,
        )
    };
    assert!(status >= 0, "the system random source failed: {status:#x}");
}

#[cfg(not(windows))]
fn random_bytes(buffer: &mut [u8]) {
    use std::hash::BuildHasher;
    // Not a cryptographic source. The library targets Windows; this only keeps other builds working.
    for (index, byte) in buffer.iter_mut().enumerate() {
        *byte = std::collections::hash_map::RandomState::new().hash_one(index) as u8;
    }
}

/// The site a URL belongs to, written the way the allowed list is: `scheme://host[:port]`.
///
/// Custom and local schemes have no tuple origin, so they use `scheme://host` as well.
/// `data:` and `file:` both map to a bare scheme, so they can be allowed by name only.
pub fn site_of(url: &Url) -> String {
    match url.origin() {
        Origin::Tuple(..) => url.origin().ascii_serialization(),
        Origin::Opaque(_) => format!("{}://{}", url.scheme(), url.host_str().unwrap_or("")),
    }
}

/// Whether the view may navigate to `url`. `about:` URLs (blank and srcdoc frames) always pass.
pub fn navigation_allowed(allowed: &[String], url: &Url) -> bool {
    url.scheme() == "about" || allowed.iter().any(|site| *site == site_of(url))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    #[test]
    fn ipc_needs_the_view_token() {
        let token = "abc123";
        assert_eq!(
            parse_console("\u{1}ipc:abc123:hello", token),
            ConsoleMessage::Ipc("hello")
        );
        assert_eq!(parse_console("\u{1}ipc:abc1234:hi", token), ConsoleMessage::Rejected);
        assert_eq!(parse_console("\u{1}ipc:hello", token), ConsoleMessage::Rejected);
        assert_eq!(parse_console("\u{1}ipc:abc123", token), ConsoleMessage::Rejected);
        assert_eq!(parse_console("plain log", token), ConsoleMessage::Other);
    }

    #[test]
    fn tokens_are_distinct_and_long() {
        let (a, b) = (new_token(), new_token());
        assert_eq!(a.len(), 32);
        assert_ne!(a, b);
    }

    #[test]
    fn site_names() {
        assert_eq!(site_of(&url("https://example.com/a?b")), "https://example.com");
        assert_eq!(site_of(&url("https://example.com:8443/")), "https://example.com:8443");
        assert_eq!(site_of(&url("app://localhost/index.html")), "app://localhost");
        assert_eq!(site_of(&url("data:text/html,hi")), "data://");
        assert_eq!(site_of(&url("file:///C:/x.html")), "file://");
    }

    #[test]
    fn navigation_follows_the_allowed_list() {
        let allowed = vec!["https://example.com".to_owned()];
        assert!(navigation_allowed(&allowed, &url("https://example.com/next")));
        assert!(navigation_allowed(&allowed, &url("about:blank")));
        assert!(!navigation_allowed(&allowed, &url("https://evil.example/")));
        assert!(!navigation_allowed(&allowed, &url("http://example.com/")));
        assert!(!navigation_allowed(&allowed, &url("file://server/share/a.html")));
        assert!(!navigation_allowed(&allowed, &url("javascript:alert(1)")));
    }
}
