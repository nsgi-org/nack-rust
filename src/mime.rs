//! Media types by file extension.

const TYPES: [(&str, &str); 30] = [
    ("avif", "image/avif"),
    ("css", "text/css"),
    ("eot", "application/vnd.ms-fontobject"),
    ("htm", "text/html"),
    ("html", "text/html"),
    ("ico", "image/vnd.microsoft.icon"),
    ("jpeg", "image/jpeg"),
    ("jpg", "image/jpeg"),
    ("js", "text/javascript"),
    ("json", "application/json"),
    ("mjs", "text/javascript"),
    ("mp1", "audio/mpeg"),
    ("mp2", "audio/mpeg"),
    ("mp3", "audio/mpeg"),
    ("oga", "audio/ogg"),
    ("ogg", "audio/ogg"),
    ("ogv", "video/ogg"),
    ("opus", "audio/ogg"),
    ("pdf", "application/pdf"),
    ("png", "image/png"),
    ("spx", "audio/ogg"),
    ("svg", "image/svg+xml"),
    ("ttc", "font/collection"),
    ("vtt", "text/vtt"),
    ("wasm", "application/wasm"),
    ("webmanifest", "application/manifest+json"),
    ("webp", "image/webp"),
    ("woff", "font/woff"),
    ("woff2", "font/woff2"),
    ("xml", "application/xml"),
];

/// The media type of `extension`, with or without its leading dot, ignoring ASCII case.
pub fn lookup(extension: &str) -> Option<&'static str> {
    let extension = extension.strip_prefix('.').unwrap_or(extension);
    TYPES
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(extension))
        .map(|(_, media_type)| *media_type)
}
