//! What the console may show inside the page, and as what.
//!
//! Objects are untrusted and share the console's origin, so the type sent to
//! the browser never comes from the uploader: it is one of the fixed values
//! below. HTML, scripts and anything unknown are either plain text or not
//! previewed at all.

use noglobe_core::manifest::ObjectData;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Preview {
    /// `image`, `video`, `audio`, `pdf` or `text`.
    pub kind: &'static str,
    pub mime: &'static str,
}

const TEXT: Preview = Preview {
    kind: "text",
    mime: "text/plain; charset=utf-8",
};

/// (extensions, MIME type, kind)
type Media = (&'static [&'static str], &'static str, &'static str);

const MEDIA: &[Media] = &[
    (&["png"], "image/png", "image"),
    (&["jpg", "jpeg", "jfif"], "image/jpeg", "image"),
    (&["gif"], "image/gif", "image"),
    (&["webp"], "image/webp", "image"),
    (&["avif"], "image/avif", "image"),
    (&["bmp"], "image/bmp", "image"),
    (&["ico"], "image/x-icon", "image"),
    (&["svg"], "image/svg+xml", "image"),
    (&["mp4", "m4v"], "video/mp4", "video"),
    (&["webm"], "video/webm", "video"),
    (&["mov"], "video/quicktime", "video"),
    (&["mp3"], "audio/mpeg", "audio"),
    (&["m4a"], "audio/mp4", "audio"),
    (&["ogg", "oga", "opus"], "audio/ogg", "audio"),
    (&["wav"], "audio/wav", "audio"),
    (&["flac"], "audio/flac", "audio"),
    (&["pdf"], "application/pdf", "pdf"),
];

const TEXT_EXTENSIONS: &[&str] = &[
    "bash",
    "bat",
    "c",
    "cc",
    "cfg",
    "conf",
    "cpp",
    "cs",
    "css",
    "csv",
    "diff",
    "env",
    "go",
    "h",
    "hcl",
    "hpp",
    "htm",
    "html",
    "ini",
    "java",
    "js",
    "json",
    "jsonl",
    "jsx",
    "kt",
    "less",
    "log",
    "lua",
    "md",
    "mjs",
    "ndjson",
    "patch",
    "php",
    "pl",
    "properties",
    "proto",
    "ps1",
    "py",
    "r",
    "rb",
    "rs",
    "rst",
    "scala",
    "scss",
    "sh",
    "sql",
    "srt",
    "swift",
    "tex",
    "tf",
    "toml",
    "ts",
    "tsv",
    "tsx",
    "txt",
    "vtt",
    "vue",
    "xml",
    "yaml",
    "yml",
    "zsh",
];

const TEXT_TYPES: &[&str] = &[
    "application/json",
    "application/javascript",
    "application/sql",
    "application/toml",
    "application/x-sh",
    "application/xml",
    "application/yaml",
    "application/x-yaml",
];

/// How to preview an object, or `None`.
pub fn of(key: &str, d: &ObjectData) -> Option<Preview> {
    // An encoded body would be cut or shown as noise.
    if d.headers.contains_key("content-encoding") {
        return None;
    }
    classify(key, d.content_type.as_deref().unwrap_or(""))
}

fn classify(key: &str, content_type: &str) -> Option<Preview> {
    let declared = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let name = key.rsplit('/').next().unwrap_or("");
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    let media = |f: &dyn Fn(&Media) -> bool| {
        MEDIA.iter().find(|m| f(m)).map(|m| Preview {
            kind: m.2,
            mime: m.1,
        })
    };
    if let Some(p) = media(&|m| m.1 == declared) {
        return Some(p);
    }
    if TEXT_TYPES.contains(&declared.as_str()) || declared.starts_with("text/") {
        return Some(TEXT);
    }
    // No useful type: go by the name.
    media(&|m| m.0.contains(&ext.as_str()))
        .or_else(|| TEXT_EXTENSIONS.contains(&ext.as_str()).then_some(TEXT))
}

#[cfg(test)]
mod tests {
    use super::classify;

    #[test]
    fn active_content_is_never_served_as_such() {
        for (key, ct) in [
            ("a.html", "text/html"),
            ("a.html", ""),
            ("a.svg.html", "application/octet-stream"),
            ("a.js", "text/javascript"),
            ("a.xhtml", "application/xhtml+xml"),
            ("a.bin", "application/x-shockwave-flash"),
            ("a", "TEXT/HTML; charset=utf-7"),
        ] {
            let mime = classify(key, ct).map(|p| p.mime);
            assert!(
                matches!(mime, None | Some("text/plain; charset=utf-8")),
                "{key} {ct}: {mime:?}"
            );
        }
    }

    #[test]
    fn known_types() {
        let kind = |k: &str, c: &str| classify(k, c).map(|p| p.kind);
        assert_eq!(kind("x", "image/png"), Some("image"));
        assert_eq!(
            kind("x/Şəkil.JPG", "application/octet-stream"),
            Some("image")
        );
        assert_eq!(kind("clip.mp4", ""), Some("video"));
        // Browsers call TypeScript files MPEG transport streams.
        assert_eq!(kind("main.ts", "video/mp2t"), Some("text"));
        assert_eq!(kind("doc.pdf", ""), Some("pdf"));
        assert_eq!(kind("archive.zip", "application/zip"), None);
        assert_eq!(kind("noext", ""), None);
    }
}
