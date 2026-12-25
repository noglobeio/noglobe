//! The Noglobe web console, embedded at build time (ADR-013).
//!
//! The app lives in `web/` (React + TypeScript + Vite) and is built to
//! `web/dist`, which `build.rs` compiles into the binary. There is no
//! separate deployment: `noglobed` serves it under [`BASE_PATH`] on the S3
//! port, same origin as the API it calls.

include!(concat!(env!("OUT_DIR"), "/assets.rs"));

/// URL prefix the console is served under (matches Vite's `base`).
pub const BASE_PATH: &str = "/_noglobe/console/";

/// A static file of the console.
#[derive(Debug, Clone, Copy)]
pub struct Asset {
    pub path: &'static str,
    pub bytes: &'static [u8],
    pub content_type: &'static str,
    /// Content-hashed file name: safe to cache forever.
    pub immutable: bool,
}

/// Whether a built console is embedded.
#[must_use]
pub fn is_built() -> bool {
    ASSETS.iter().any(|(p, _)| *p == "index.html")
}

/// Look up a file by its path relative to [`BASE_PATH`]. Unknown paths
/// without an extension resolve to `index.html` (client-side routing);
/// unknown paths with one are not found.
#[must_use]
pub fn lookup(path: &str) -> Option<Asset> {
    let path = path.trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    if path
        .split('/')
        .any(|seg| seg == ".." || seg.starts_with('.'))
    {
        return None;
    }
    let found = ASSETS
        .iter()
        .find(|(p, _)| *p == path)
        .map(|(p, b)| (*p, *b))
        .or_else(|| {
            let last = path.rsplit('/').next().unwrap_or(path);
            if last.contains('.') {
                None
            } else {
                ASSETS
                    .iter()
                    .find(|(p, _)| *p == "index.html")
                    .map(|(p, b)| (*p, *b))
            }
        })?;
    Some(Asset {
        path: found.0,
        bytes: found.1,
        content_type: content_type(found.0),
        immutable: found.0.starts_with("assets/"),
    })
}

fn content_type(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "json" => "application/json",
        "woff2" => "font/woff2",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn traversal_and_dotfiles_rejected() {
        assert!(lookup("../Cargo.toml").is_none());
        assert!(lookup("assets/../../x").is_none());
        assert!(lookup(".env").is_none());
        assert!(lookup("missing.js").is_none());
    }

    #[test]
    fn spa_fallback_only_when_built() {
        assert_eq!(lookup("users/alice").is_some(), is_built());
        assert_eq!(lookup("").is_some(), is_built());
    }
}
