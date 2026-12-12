//! The rules NSGI states for message text, fields and statuses.

/// A token (RFC 9110, section 5.6.2), such as a method.
pub fn is_token(bytes: &[u8]) -> bool {
    !bytes.is_empty()
        && bytes
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// A field name: a token without uppercase letters.
pub fn is_field_name(bytes: &[u8]) -> bool {
    is_token(bytes) && !bytes.iter().any(u8::is_ascii_uppercase)
}

/// Message text: no NUL, LF or CR, and no leading or trailing SP or HTAB.
pub fn is_message_text(bytes: &[u8]) -> bool {
    !bytes.iter().any(|b| b"\0\n\r".contains(b))
        && !matches!(bytes.first(), Some(b' ' | b'\t'))
        && !matches!(bytes.last(), Some(b' ' | b'\t'))
}

/// A status a final response carries.
pub fn is_final_status(status: u16) -> bool {
    (200..=599).contains(&status) || status == 101
}

/// A status an interim response carries.
pub fn is_interim_status(status: u16) -> bool {
    (100..=199).contains(&status) && status != 101
}

/// A field that governs the connection rather than the message, which a response does not carry.
pub fn is_connection_field(name: &[u8], status: u16) -> bool {
    match name {
        b"connection" | b"keep-alive" | b"proxy-connection" | b"te" | b"transfer-encoding" => true,
        b"upgrade" => status != 101,
        _ => false,
    }
}

/// A `content-length` value: a decimal number.
pub fn is_content_length(value: &[u8]) -> bool {
    !value.is_empty() && value.iter().all(u8::is_ascii_digit)
}

/// A response whose `content-length` the host leaves out.
pub fn omits_content_length(status: u16, method: &[u8]) -> bool {
    status == 101 || status == 204 || (method == b"CONNECT" && (200..=299).contains(&status))
}

/// A response carrying no content.
pub fn carries_no_content(status: u16, method: &[u8]) -> bool {
    method == b"HEAD" || status == 204 || status == 304
}

/// The protocols the `upgrade` fields of `fields` name, lowercase.
pub fn upgrade_protocols<'a>(
    fields: impl IntoIterator<Item = (&'a [u8], &'a [u8])>,
) -> Vec<Vec<u8>> {
    fields
        .into_iter()
        .filter(|(name, _)| *name == b"upgrade")
        .flat_map(|(_, value)| value.split(|&b| b == b','))
        .map(|protocol| protocol.trim_ascii().to_ascii_lowercase())
        .collect()
}

/// A final response that switches the exchange to a tunnel: a 101 to an HTTP/1.1 request whose
/// `upgrade` names only protocols the request's `upgrade` listed, or a 2xx to CONNECT.
pub fn switches_to_tunnel(
    status: u16,
    response_upgrades: &[Vec<u8>],
    method: &[u8],
    http_version: Option<(u8, u8)>,
    request_upgrades: &[Vec<u8>],
) -> bool {
    if status != 101 {
        return method == b"CONNECT" && (200..=299).contains(&status);
    }
    http_version == Some((1, 1))
        && !response_upgrades.is_empty()
        && response_upgrades
            .iter()
            .all(|protocol| request_upgrades.contains(protocol))
}
