use std::borrow::Cow;
use std::fmt::{self, Write};
use std::num::NonZeroU64;
use std::task::{Context, Poll};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::Headers;
use crate::spec::is_token;

/// Bytes of a response body.
pub type Chunk = Cow<'static, [u8]>;

/// The error a [`BodyStream`] fails with; the host only learns that it failed.
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// An HTTP response.
pub struct Response {
    /// The final status, in `200..=599`, or 101 for a response that switches to a tunnel.
    pub status: u16,
    pub headers: Headers,
    pub body: ResponseBody,
}

impl Default for Response {
    fn default() -> Self {
        Response {
            status: 200,
            headers: Headers::default(),
            body: ResponseBody::default(),
        }
    }
}

/// A response body. For a response that switches to a tunnel, the bytes sent through it.
pub enum ResponseBody {
    Full(Chunk),
    Stream(Box<dyn BodyStream>),
}

impl ResponseBody {
    pub fn stream(stream: impl BodyStream) -> Self {
        ResponseBody::Stream(Box::new(stream))
    }
}

impl Default for ResponseBody {
    fn default() -> Self {
        ResponseBody::Full(Cow::Borrowed(b""))
    }
}

impl From<&'static [u8]> for ResponseBody {
    fn from(bytes: &'static [u8]) -> Self {
        ResponseBody::Full(Cow::Borrowed(bytes))
    }
}

impl From<Vec<u8>> for ResponseBody {
    fn from(bytes: Vec<u8>) -> Self {
        ResponseBody::Full(Cow::Owned(bytes))
    }
}

impl From<&'static str> for ResponseBody {
    fn from(text: &'static str) -> Self {
        text.as_bytes().into()
    }
}

impl From<String> for ResponseBody {
    fn from(text: String) -> Self {
        text.into_bytes().into()
    }
}

/// A response body produced chunk by chunk. The host polls it when it can take more bytes, which
/// is the whole of backpressure, and may stop polling and drop it before it ends.
pub trait BodyStream: Send + 'static {
    /// The next chunk, `None` once the body is complete, or an error that leaves the message
    /// incomplete. Empty chunks are skipped.
    fn poll_chunk(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<Chunk, BoxError>>>;

    /// Whether the body ends with a trailer section, asked once before the first poll.
    fn has_trailers(&self) -> bool {
        false
    }

    /// The trailer section, asked at most once, after the body is complete, and only when
    /// [`BodyStream::has_trailers`] and the message framing can carry one.
    fn trailers(&mut self) -> Result<Headers, BoxError> {
        Ok(Headers::default())
    }
}

/// The value of the `SameSite` cookie attribute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SameSite {
    Strict,
    Lax,
    None,
}

/// The attributes of a cookie [`Response::set_cookie`] sets.
#[derive(Clone, Copy, Debug, Default)]
pub struct Cookie<'a> {
    pub expires: Option<SystemTime>,
    pub max_age: Option<NonZeroU64>,
    pub domain: Option<&'a str>,
    pub path: Option<&'a str>,
    pub secure: bool,
    pub http_only: bool,
    pub same_site: Option<SameSite>,
}

/// A cookie outside the RFC 6265bis grammar, naming the part that breaks it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidCookie(pub &'static str);

impl fmt::Display for InvalidCookie {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid cookie {}", self.0)
    }
}

impl std::error::Error for InvalidCookie {}

impl Response {
    /// Adds a `set-cookie` field, replacing any that sets a cookie of the same name, as RFC
    /// 6265bis section 4.1.1 requires.
    pub fn set_cookie(
        &mut self,
        name: &str,
        value: &str,
        cookie: &Cookie<'_>,
    ) -> Result<(), InvalidCookie> {
        if !is_token(name.as_bytes()) {
            return Err(InvalidCookie("name"));
        }
        let unquoted = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .unwrap_or(value);
        if !unquoted
            .bytes()
            .all(|b| matches!(b, 0x21 | 0x23..=0x2B | 0x2D..=0x3A | 0x3C..=0x5B | 0x5D..=0x7E))
        {
            return Err(InvalidCookie("value"));
        }
        let mut field = format!("{name}={value}");
        if let Some(expires) = cookie.expires {
            write!(
                field,
                "; expires={}",
                imf_fixdate(expires).ok_or(InvalidCookie("expires"))?
            )
            .unwrap();
        }
        if let Some(max_age) = cookie.max_age {
            write!(field, "; max-age={max_age}").unwrap();
        }
        if let Some(domain) = cookie.domain {
            let label = |label: &str| {
                (1..=63).contains(&label.len())
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            };
            if !domain.split('.').all(label) {
                return Err(InvalidCookie("domain"));
            }
            write!(field, "; domain={domain}").unwrap();
        }
        if let Some(path) = cookie.path {
            if !path.bytes().all(|b| matches!(b, 0x20..=0x3A | 0x3C..=0x7E)) {
                return Err(InvalidCookie("path"));
            }
            write!(field, "; path={path}").unwrap();
        }
        if cookie.secure {
            field.push_str("; secure");
        }
        if cookie.http_only {
            field.push_str("; httponly");
        }
        if let Some(same_site) = cookie.same_site {
            write!(field, "; samesite={same_site:?}").unwrap();
        }
        self.headers.retain(|key, value| {
            key != "set-cookie"
                || !value
                    .strip_prefix(name)
                    .is_some_and(|rest| rest.trim_start_matches([' ', '\t']).starts_with('='))
        });
        self.headers.add("set-cookie", field);
        Ok(())
    }

    /// Sets the cookie named `name` to expire at the epoch, keeping `cookie`'s other attributes.
    pub fn delete_cookie(&mut self, name: &str, cookie: &Cookie<'_>) -> Result<(), InvalidCookie> {
        self.set_cookie(
            name,
            "",
            &Cookie {
                expires: Some(UNIX_EPOCH),
                max_age: None,
                ..*cookie
            },
        )
    }
}

/// `time` in the IMF-fixdate form of RFC 9110 section 5.6.7, for a year in `1900..=9999`.
fn imf_fixdate(time: SystemTime) -> Option<String> {
    let seconds = match time.duration_since(UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_secs()).ok()?,
        Err(before) => {
            let before = before.duration();
            -i64::try_from(before.as_secs()).ok()? - i64::from(before.subsec_nanos() > 0)
        }
    };
    let (days, second) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    if !(1900..=9999).contains(&year) {
        return None;
    }
    const WEEKDAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    Some(format!(
        "{}, {day:02} {} {year} {:02}:{:02}:{:02} GMT",
        WEEKDAYS[days.rem_euclid(7) as usize],
        MONTHS[month as usize - 1],
        second / 3_600,
        second / 60 % 60,
        second % 60,
    ))
}
