//! Serves a folder under a custom URL scheme, such as `app://localhost/index.html`.
//!
//! Only files inside the folder can be reached. `..`, absolute paths and links that leave the
//! folder all get a 404.

use std::future::{Future, ready};
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;

use http::{HeaderValue, StatusCode, header};
use servo::protocol_handler::{
    DoneChannel, FetchContext, HttpStatus, ProtocolHandler, Request, Response, ResponseBody,
    ResourceFetchTiming,
};

/// The protocol handler registered for one scheme.
pub struct AssetProtocol {
    root: PathBuf,
}

impl AssetProtocol {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// The file that a URL path names, if it is inside the root.
    fn resolve(&self, url_path: &str) -> Option<PathBuf> {
        let decoded = percent_decode(url_path)?;
        let mut path = self.root.clone();
        for component in Path::new(decoded.trim_start_matches('/')).components() {
            match component {
                Component::Normal(part) => path.push(part),
                Component::CurDir => {},
                _ => return None,
            }
        }
        if path.is_dir() {
            path.push("index.html");
        }
        // Checking after canonicalizing also stops links that point outside the root.
        let root = self.root.canonicalize().ok()?;
        let file = path.canonicalize().ok()?;
        file.starts_with(&root).then_some(file)
    }
}

impl ProtocolHandler for AssetProtocol {
    fn load<'a>(
        &'a self,
        request: &'a mut Request,
        _done_chan: &mut DoneChannel,
        _context: &FetchContext,
    ) -> Pin<Box<dyn Future<Output = Response> + Send + 'a>> {
        let url = request.current_url();
        let timing = ResourceFetchTiming::new(request.timing_type());
        let found = url::Url::parse(url.as_str())
            .ok()
            .and_then(|parsed| self.resolve(parsed.path()))
            .and_then(|path| std::fs::read(&path).ok().map(|bytes| (bytes, mime_for(&path))));
        let mut response = Response::new(url, timing);
        match found {
            Some((bytes, mime)) => {
                response.headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
                response.status = HttpStatus::default();
                *response.body.lock() = ResponseBody::Done(bytes);
            },
            None => {
                response.status = HttpStatus::new(StatusCode::NOT_FOUND, b"Not Found".to_vec());
                *response.body.lock() = ResponseBody::Done(Vec::new());
            },
        }
        Box::pin(ready(response))
    }

    fn is_fetchable(&self) -> bool {
        true
    }

    fn is_secure(&self) -> bool {
        true
    }
}

/// Decodes `%XX` escapes. Returns None for malformed escapes, invalid UTF-8 or NUL.
fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let digits = input.get(index + 1..index + 3)?;
            if !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return None;
            }
            out.push(u8::from_str_radix(digits, 16).ok()?);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    let text = String::from_utf8(out).ok()?;
    (!text.contains('\0')).then_some(text)
}

fn mime_for(path: &Path) -> &'static str {
    let extension = path.extension().and_then(|ext| ext.to_str()).unwrap_or("");
    match extension.to_ascii_lowercase().as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "txt" => "text/plain; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder `site` with two files, and a `secret.txt` next to it that must stay unreachable.
    fn fixture(name: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!("vitrella-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("site/sub")).unwrap();
        std::fs::write(base.join("site/index.html"), "home").unwrap();
        std::fs::write(base.join("site/sub/app.js"), "code").unwrap();
        std::fs::write(base.join("secret.txt"), "secret").unwrap();
        base.join("site")
    }

    #[test]
    fn serves_files_inside_the_root() {
        let protocol = AssetProtocol::new(fixture("inside"));
        assert!(protocol.resolve("/index.html").unwrap().ends_with("index.html"));
        assert!(protocol.resolve("/").unwrap().ends_with("index.html"));
        assert!(protocol.resolve("/sub/app.js").unwrap().ends_with("app.js"));
        assert!(protocol.resolve("/missing.js").is_none());
    }

    #[test]
    fn refuses_paths_outside_the_root() {
        let protocol = AssetProtocol::new(fixture("outside"));
        assert!(protocol.resolve("/../secret.txt").is_none());
        assert!(protocol.resolve("/%2e%2e/secret.txt").is_none());
        assert!(protocol.resolve("/%2E%2E%2Fsecret.txt").is_none());
        assert!(protocol.resolve("/sub/../../secret.txt").is_none());
        assert!(protocol.resolve("/%zz").is_none());
        assert!(protocol.resolve("/%00.txt").is_none());
    }

    #[test]
    fn decodes_escapes() {
        assert_eq!(percent_decode("/a%20b").as_deref(), Some("/a b"));
        assert_eq!(percent_decode("/%+1").as_deref(), None);
    }

    #[test]
    fn guesses_types() {
        assert_eq!(mime_for(Path::new("a/index.HTML")), "text/html; charset=utf-8");
        assert_eq!(mime_for(Path::new("a.wasm")), "application/wasm");
        assert_eq!(mime_for(Path::new("a.unknown")), "application/octet-stream");
    }
}
