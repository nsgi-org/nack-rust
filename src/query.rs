//! `application/x-www-form-urlencoded` queries, as the WHATWG URL Standard parses and serializes
//! them.

use std::borrow::Cow;
use std::fmt::Write;

/// The name/value pairs of `query`, in order, decoded lazily so that the caller bounds how many
/// it takes.
pub fn parse(query: &[u8]) -> impl Iterator<Item = (Cow<'_, str>, Cow<'_, str>)> {
    query
        .split(|&b| b == b'&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let separator = pair.iter().position(|&b| b == b'=').unwrap_or(pair.len());
            (
                decode(&pair[..separator]),
                decode(pair.get(separator + 1..).unwrap_or_default()),
            )
        })
}

fn decode(bytes: &[u8]) -> Cow<'_, str> {
    if !bytes.iter().any(|&b| b == b'+' || b == b'%') {
        return String::from_utf8_lossy(bytes);
    }
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        match bytes[i..] {
            [b'+', ..] => decoded.push(b' '),
            [b'%', high, low, ..] if hex(high).is_some() && hex(low).is_some() => {
                decoded.push((hex(high).unwrap() * 16 + hex(low).unwrap()) as u8);
                i += 2;
            }
            [b, ..] => decoded.push(b),
            [] => unreachable!(),
        }
        i += 1;
    }
    Cow::Owned(String::from_utf8_lossy(&decoded).into_owned())
}

/// `pairs` serialized as a query.
pub fn build<'a>(pairs: impl IntoIterator<Item = (&'a str, &'a str)>) -> String {
    let mut query = String::new();
    for (name, value) in pairs {
        if !query.is_empty() {
            query.push('&');
        }
        encode(&mut query, name);
        query.push('=');
        encode(&mut query, value);
    }
    query
}

fn encode(query: &mut String, text: &str) {
    for b in text.bytes() {
        match b {
            b' ' => query.push('+'),
            b'*' | b'-' | b'.' | b'_' | b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' => {
                query.push(b as char)
            }
            _ => write!(query, "%{b:02X}").unwrap(),
        }
    }
}
