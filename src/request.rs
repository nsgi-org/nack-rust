use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::sync::{Arc, Mutex};

use nsgi::*;

use crate::stream::{Exchange, Host, Stream, bytes, fields_of, lock};

/// The scheme of the hop the host terminated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scheme {
    Http,
    Https,
    /// A scheme NSGI cannot represent, lowercase, which the host names in the `request.scheme`
    /// variable.
    Other(Vec<u8>),
}

/// A transport address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Address<'a> {
    /// An IP address and port, the port 0 when not applicable.
    Inet(SocketAddr),
    /// A UNIX domain socket path, empty for an unnamed socket.
    Unix(&'a [u8]),
}

/// State an application keeps for one connection, shared by the requests that arrive on it, which
/// may be in flight at once.
#[derive(Default)]
pub struct Connection(Mutex<HashMap<TypeId, Box<dyn Any + Send>>>);

impl Connection {
    /// Runs `f` on this connection's `T`, created by `T::default()` on first use.
    pub fn with<T: Default + Send + 'static, R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        let mut state = lock(&self.0);
        let value = state
            .entry(TypeId::of::<T>())
            .or_insert_with(|| Box::new(T::default()));
        f(value.downcast_mut().expect("entry of its own TypeId"))
    }
}

/// An HTTP request, its fields borrowed from the host for the duration of [`crate::App::call`].
pub struct Request<'a> {
    raw: &'a NsgiRequest,
    connection: &'a Arc<Connection>,
    /// How many bytes of the path [`Request::script_name`] takes.
    script_name_len: usize,
    /// The request content.
    pub body: Stream,
    /// The bytes the client sends through a tunnel the response switches to. It makes no progress
    /// until the response is handed over, so read it from the response body, not from `call`.
    pub tunnel: Stream,
    pub host: Host,
}

impl<'a> Request<'a> {
    /// # Safety
    /// `raw` is a request the host passed to `nsgi_handle`, whose `connection_ctx` came from
    /// [`crate::abi::open_connection`].
    pub(crate) unsafe fn new(raw: &'a NsgiRequest, exchange: Arc<Exchange>) -> Self {
        Request {
            raw,
            connection: unsafe { &*(raw.connection_ctx as *const Arc<Connection>) },
            script_name_len: 0,
            body: Stream::body(exchange.clone(), raw.read_body),
            tunnel: Stream::tunnel(exchange.clone(), raw.read_tunnel),
            host: Host(exchange),
        }
    }

    /// `None` when the host reports no scheme. Fails with [`crate::Error::Variable`] when the host
    /// reports [`Scheme::Other`] but fails to name it.
    pub fn scheme(&self) -> Result<Option<Scheme>, crate::Error> {
        Ok(match self.raw.scheme {
            NSGI_SCHEME_HTTP => Some(Scheme::Http),
            NSGI_SCHEME_HTTPS => Some(Scheme::Https),
            NSGI_SCHEME_OTHER => {
                let mut name = self
                    .host
                    .variable("request.scheme")?
                    .ok_or(crate::Error::Variable)?;
                name.make_ascii_lowercase();
                Some(Scheme::Other(name))
            }
            _ => None,
        })
    }

    /// The major and minor version, such as `(1, 1)` or `(2, 0)`; `None` when the host reports none.
    pub fn http_version(&self) -> Option<(u8, u8)> {
        (self.raw.http_version_major != 0)
            .then_some((self.raw.http_version_major, self.raw.http_version_minor))
    }

    /// The transport peer that opened the connection.
    pub fn remote_addr(&self) -> Option<Address<'a>> {
        unsafe { address(self.raw.peer) }
    }

    /// The address the connection was accepted on.
    pub fn local_addr(&self) -> Option<Address<'a>> {
        unsafe { address(self.raw.local) }
    }

    pub fn connection(&self) -> &'a Arc<Connection> {
        self.connection
    }

    /// The method, a token, such as `GET`.
    pub fn method(&self) -> &'a [u8] {
        unsafe { bytes(self.raw.method, self.raw.method_len) }
    }

    /// The `:protocol` of an extended CONNECT request, such as `websocket`.
    pub fn protocol(&self) -> Option<&'a [u8]> {
        unsafe { optional(self.raw.protocol, self.raw.protocol_len) }
    }

    /// The authority as received, `host [ ":" port ]`.
    pub fn authority(&self) -> Option<&'a [u8]> {
        unsafe { optional(self.raw.authority, self.raw.authority_len) }
    }

    /// The path as received; `*` in asterisk form, and `None` in authority form.
    pub fn path(&self) -> Option<&'a [u8]> {
        unsafe { optional(self.raw.path, self.raw.path_len) }
    }

    /// The query as received, without the `?`; `None` when absent or empty.
    pub fn query(&self) -> Option<&'a [u8]> {
        unsafe { optional(self.raw.query, self.raw.query_len) }
    }

    /// The header fields, in message order.
    pub fn headers(&self) -> impl Iterator<Item = (&'a [u8], &'a [u8])> + use<'a> {
        unsafe { fields_of(self.raw.headers, self.raw.headers_len) }
    }

    /// The value of the first header field named `name`.
    pub fn header(&self, name: &[u8]) -> Option<&'a [u8]> {
        self.headers()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value)
    }

    /// The content length the request declared, which a client may stop short of.
    pub fn content_length(&self) -> Option<u64> {
        (self.raw.content_length != NSGI_CONTENT_LENGTH_UNKNOWN).then_some(self.raw.content_length)
    }

    /// The part of the path the enclosing [`crate::UrlMap`] mounts matched.
    pub fn script_name(&self) -> &'a [u8] {
        &self.path().unwrap_or_default()[..self.script_name_len]
    }

    /// The part of the path after [`Request::script_name`].
    pub fn path_info(&self) -> &'a [u8] {
        &self.path().unwrap_or_default()[self.script_name_len..]
    }

    /// Moves `len` bytes from the front of [`Request::path_info`] to [`Request::script_name`].
    pub(crate) fn mount(&mut self, len: usize) {
        self.script_name_len += len;
    }

    /// The host of the authority, an IPv6 address in its brackets.
    pub fn hostname(&self) -> Option<&'a [u8]> {
        self.host_and_port().map(|(host, _)| host)
    }

    /// The port of the authority, or the scheme's default.
    pub fn port(&self) -> Option<u16> {
        self.host_and_port().and_then(|(_, port)| port)
    }

    fn host_and_port(&self) -> Option<(&'a [u8], Option<u16>)> {
        let (host, port) = split_authority(self.authority()?)?;
        let default = match self.raw.scheme {
            NSGI_SCHEME_HTTP => Some(80),
            NSGI_SCHEME_HTTPS => Some(443),
            _ => None,
        };
        match port {
            [] | [b':'] => Some((host, default)),
            [b':', digits @ ..] if digits.iter().all(u8::is_ascii_digit) => {
                Some((host, Some(std::str::from_utf8(digits).ok()?.parse().ok()?)))
            }
            _ => None,
        }
    }

    /// The `content-type` without parameters, lowercase.
    pub fn media_type(&self) -> Option<String> {
        let content_type = self.header(b"content-type")?;
        let end = content_type
            .iter()
            .position(|&b| b == b';')
            .unwrap_or(content_type.len());
        Some(String::from_utf8_lossy(content_type[..end].trim_ascii_end()).to_ascii_lowercase())
    }

    /// The value of the first cookie named `name`, as sent.
    pub fn cookie(&self, name: &[u8]) -> Option<&'a [u8]> {
        self.headers()
            .filter(|(key, _)| *key == b"cookie")
            .flat_map(|(_, value)| value.split(|&b| b == b';'))
            .map(<[u8]>::trim_ascii)
            .filter(|pair| !pair.is_empty())
            .find_map(|pair| match pair.iter().position(|&b| b == b'=') {
                Some(separator) => (&pair[..separator] == name).then(|| &pair[separator + 1..]),
                None => name.is_empty().then_some(pair),
            })
    }
}

/// Splits an authority into its host, an IPv6 address in its brackets, and what follows the host.
pub(crate) fn split_authority(authority: &[u8]) -> Option<(&[u8], &[u8])> {
    let split = match authority.first() {
        Some(b'[') => authority.iter().position(|&b| b == b']')? + 1,
        _ => authority
            .iter()
            .position(|&b| b == b':')
            .unwrap_or(authority.len()),
    };
    let (host, rest) = authority.split_at(split);
    let bracketed = host
        .strip_prefix(b"[")
        .and_then(|inner| inner.strip_suffix(b"]"));
    let valid = !host.is_empty()
        && !bracketed
            .unwrap_or(host)
            .iter()
            .any(|&b| b == b'[' || b == b']');
    valid.then_some((host, rest))
}

/// # Safety
/// `ptr` is null or addresses `len` readable bytes.
unsafe fn optional<'a>(ptr: *const u8, len: usize) -> Option<&'a [u8]> {
    (!ptr.is_null()).then(|| unsafe { bytes(ptr, len) })
}

/// # Safety
/// `addr` is null or addresses a valid [`NsgiAddr`] outliving `'a`.
unsafe fn address<'a>(addr: *const NsgiAddr) -> Option<Address<'a>> {
    let addr = unsafe { addr.as_ref()? };
    match addr.family {
        NSGI_AF_INET => {
            let [a, b, c, d, ..] = addr.octets;
            Some(Address::Inet(
                SocketAddrV4::new(Ipv4Addr::new(a, b, c, d), addr.port).into(),
            ))
        }
        NSGI_AF_INET6 => Some(Address::Inet(
            SocketAddrV6::new(Ipv6Addr::from(addr.octets), addr.port, 0, addr.scope_id).into(),
        )),
        NSGI_AF_UNIX => Some(Address::Unix(unsafe { bytes(addr.path, addr.path_len) })),
        _ => None,
    }
}
