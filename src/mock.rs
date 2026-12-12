//! A host-free test kit: [`Mock`] is an NSGI host of its own, which drives an [`App`] through the
//! functions [`crate::export!`] exports, over request memory it lends as a host does.

use std::ffi::c_void;
use std::mem::MaybeUninit;
use std::net::SocketAddr;
use std::ptr;
use std::sync::{Condvar, Mutex, MutexGuard};

use nsgi::*;

use crate::spec::{
    is_connection_field, is_field_name, is_interim_status, is_message_text, omits_content_length,
    switches_to_tunnel, upgrade_protocols,
};
use crate::stream::{bytes, fields_of, fields_ptr, lock};
use crate::{App, Error, Scheme, abi};

/// A request for [`Mock::request`] to send.
#[derive(Clone, Debug)]
pub struct MockRequest {
    pub method: String,
    /// The request target in origin, absolute, authority or asterisk form.
    pub target: String,
    pub http_version: Option<(u8, u8)>,
    pub scheme: Option<Scheme>,
    pub remote_addr: Option<SocketAddr>,
    pub local_addr: Option<SocketAddr>,
    pub protocol: Option<String>,
    /// Header fields, including any `host`, which supplies the authority an origin-form target
    /// lacks.
    pub headers: Vec<(String, String)>,
    pub content_length: Option<u64>,
    pub variables: Vec<(String, String)>,
    pub body: Vec<Vec<u8>>,
    /// The error the body reports after its chunks, rather than ending.
    pub body_error: Option<Error>,
    pub trailers: Vec<(String, String)>,
    pub tunnel: Vec<Vec<u8>>,
    /// The error the tunnel reports after its chunks, rather than ending.
    pub tunnel_error: Option<Error>,
    pub decline_informs: bool,
    /// Stop wanting a deferred response as soon as `nsgi_handle` returns.
    pub cancel: bool,
}

impl Default for MockRequest {
    fn default() -> Self {
        MockRequest {
            method: "GET".into(),
            target: "/".into(),
            http_version: Some((1, 1)),
            scheme: Some(Scheme::Http),
            remote_addr: None,
            local_addr: None,
            protocol: None,
            headers: Vec::new(),
            content_length: None,
            variables: Vec::new(),
            body: Vec::new(),
            body_error: None,
            trailers: Vec::new(),
            tunnel: Vec::new(),
            tunnel_error: None,
            decline_informs: false,
            cancel: false,
        }
    }
}

/// What the client received.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MockResponse {
    /// The interim responses the host accepted, in order.
    pub interim: Vec<(u16, Vec<(String, String)>)>,
    pub status: u16,
    /// The header fields, less the `content-length` the host leaves out.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub trailers: Vec<(String, String)>,
    /// The body or trailers failed, leaving the message incomplete.
    pub failed: bool,
}

/// An NSGI host serving one connection.
pub struct Mock<A> {
    app: A,
    connection: *mut c_void,
}

impl<A: App> Mock<A> {
    pub fn new(app: A) -> Self {
        Mock {
            app,
            connection: abi::open_connection(),
        }
    }

    /// Sends `request` and receives the response, waiting for a deferred one.
    ///
    /// # Panics
    /// When `request` is not one a host would pass on, and when the response is a 101 that does
    /// not switch to a tunnel, which a host answers with a 500.
    pub fn request(&self, request: MockRequest) -> MockResponse {
        let host = MockHost::new(request);
        let raw = host.raw(self.connection);
        let mut out_res = MaybeUninit::uninit();
        let mut pending = NsgiPending {
            cancel_ctx: ptr::null_mut(),
            cancel: None,
        };
        let app = || &self.app as &dyn App;
        let res = match unsafe { abi::handle(app, &raw, out_res.as_mut_ptr(), &mut pending) } {
            NSGI_HANDLE_DONE => {
                let res = unsafe { out_res.assume_init() };
                host.hand_over(host.lock(), &res);
                res
            }
            _ => {
                let mut state = host.lock();
                if host.request.cancel
                    && state.response.is_none()
                    && let Some(cancel) = pending.cancel
                {
                    unsafe { cancel(pending.cancel_ctx) };
                }
                while state.response.is_none() {
                    state = host.wait(state);
                }
                unsafe { ptr::read(state.response.as_ref().unwrap()) }
            }
        };
        let response = host.receive(&res);
        unsafe { abi::free_response(&res) };
        let interim = std::mem::take(&mut host.lock().interim);
        match response {
            Some(response) => MockResponse {
                interim,
                ..response
            },
            None => panic!("a 101 must switch to a tunnel"),
        }
    }
}

impl<A> Drop for Mock<A> {
    fn drop(&mut self) {
        unsafe { abi::close_connection(self.connection) };
    }
}

struct MockHost {
    request: MockRequest,
    authority: Option<String>,
    path: Option<String>,
    query: Option<String>,
    headers: Vec<(String, String)>,
    /// Views of `headers` and of the request's trailers, which the host lends.
    fields: Vec<NsgiHeader>,
    trailers: Vec<NsgiHeader>,
    peer: Option<NsgiAddr>,
    local: Option<NsgiAddr>,
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    body: Delivery,
    tunnel: Delivery,
    /// A tunnel read made before the handover, which the handover wakes.
    tunnel_wake: Option<(NsgiWake, usize)>,
    response: Option<NsgiResponse>,
    handed_over: bool,
    switched: bool,
    interim: Vec<(u16, Vec<(String, String)>)>,
    /// The response body read reporting `AGAIN` has been woken.
    woken: bool,
}

// SAFETY: The raw pointers address memory of the `MockHost` that owns this state, or the host
// side of the response, which NSGI lets any thread use.
unsafe impl Send for State {}

/// How far a stream has been delivered.
#[derive(Default)]
struct Delivery {
    next: usize,
    /// The next chunk has been announced by an `AGAIN` and its wakeup.
    ready: bool,
    /// The stream has reported that it ended.
    ended: bool,
}

impl MockHost {
    fn new(mut request: MockRequest) -> Box<Self> {
        if !crate::spec::is_token(request.method.as_bytes()) {
            invalid("method");
        }
        let connect = request.method == "CONNECT";
        if request.protocol.as_ref().is_some_and(|protocol| {
            !connect
                || !matches!(request.http_version, Some((2 | 3, 0)))
                || !is_message_text(protocol.as_bytes())
        }) {
            invalid("protocol");
        }
        let (mut authority, path, query) =
            parse_target(&request.method, request.protocol.is_some(), &request.target)
                .unwrap_or_else(|| invalid("target"));
        let mut headers = Vec::new();
        let mut cookies = Vec::new();
        let joins_cookies = matches!(request.http_version, Some((2 | 3, _)));
        let mut hosts = 0;
        for (name, value) in std::mem::take(&mut request.headers) {
            if !is_field_name(name.as_bytes()) || !is_message_text(value.as_bytes()) {
                invalid("header field");
            }
            match &*name {
                "content-length" | "transfer-encoding" => {
                    invalid("header field, given as an option")
                }
                "host" => {
                    hosts += 1;
                    if hosts > 1 || !value.is_empty() && !is_authority(&value) {
                        invalid("host");
                    }
                    if !value.is_empty() {
                        authority.get_or_insert(value);
                    }
                }
                "cookie" if joins_cookies => cookies.push(value),
                _ => headers.push((name, value)),
            }
        }
        if !cookies.is_empty() {
            headers.push(("cookie".into(), cookies.join("; ")));
        }
        if request
            .body
            .iter()
            .chain(&request.tunnel)
            .any(Vec::is_empty)
        {
            invalid("chunk, which is empty");
        }
        let fields = views(&headers);
        let trailers = views(&request.trailers);
        Box::new(MockHost {
            fields,
            trailers,
            peer: request.remote_addr.map(addr),
            local: request.local_addr.map(addr),
            request,
            authority,
            path,
            query,
            headers,
            state: Mutex::default(),
            changed: Condvar::new(),
        })
    }

    fn raw(&self, connection_ctx: *mut c_void) -> NsgiRequest {
        let text = |text: Option<&String>| {
            text.map_or((ptr::null(), 0), |text| (text.as_ptr(), text.len()))
        };
        let (protocol, protocol_len) = text(self.request.protocol.as_ref());
        let (authority, authority_len) = text(self.authority.as_ref());
        let (path, path_len) = text(self.path.as_ref());
        let (query, query_len) = text(self.query.as_ref());
        let [major, minor] = self
            .request
            .http_version
            .map_or([0, 0], |(major, minor)| [major, minor]);
        NsgiRequest {
            scheme: match self.request.scheme {
                None => NSGI_SCHEME_UNKNOWN,
                Some(Scheme::Http) => NSGI_SCHEME_HTTP,
                Some(Scheme::Https) => NSGI_SCHEME_HTTPS,
                Some(Scheme::Other(_)) => NSGI_SCHEME_OTHER,
            },
            http_version_major: major,
            http_version_minor: minor,
            peer: self.peer.as_ref().map_or(ptr::null(), ptr::from_ref),
            local: self.local.as_ref().map_or(ptr::null(), ptr::from_ref),
            connection_ctx,
            method: self.request.method.as_ptr(),
            method_len: self.request.method.len(),
            protocol,
            protocol_len,
            authority,
            authority_len,
            path,
            path_len,
            query,
            query_len,
            headers: fields_ptr(&self.fields),
            headers_len: self.fields.len(),
            content_length: self
                .request
                .content_length
                .unwrap_or(NSGI_CONTENT_LENGTH_UNKNOWN),
            host_ctx: ptr::from_ref(self) as *mut c_void,
            get_var: Some(get_var),
            read_body,
            read_trailers,
            read_tunnel,
            inform,
            respond,
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    fn wait<'a>(&self, state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        self.changed
            .wait(state)
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn hand_over(&self, mut state: MutexGuard<'_, State>, res: &NsgiResponse) {
        let fields: Vec<_> = unsafe { fields_of(res.headers, res.headers_len) }.collect();
        let request_fields = self
            .headers
            .iter()
            .map(|(name, value)| (name.as_bytes(), value.as_bytes()));
        state.switched = switches_to_tunnel(
            res.status,
            &upgrade_protocols(fields),
            self.request.method.as_bytes(),
            self.request.http_version,
            &upgrade_protocols(request_fields),
        );
        state.handed_over = true;
        let tunnel_wake = state.tunnel_wake.take();
        drop(state);
        self.changed.notify_all();
        if let Some((wake, wake_ctx)) = tunnel_wake {
            unsafe { wake(wake_ctx as *mut c_void) };
        }
    }

    /// Reads the response as a client receives it; `None` for a 101 that does not switch.
    fn receive(&self, res: &NsgiResponse) -> Option<MockResponse> {
        if res.status == 101 && !self.lock().switched {
            return None;
        }
        let mut headers = to_strings(unsafe { fields_of(res.headers, res.headers_len) });
        if omits_content_length(res.status, self.request.method.as_bytes()) {
            headers.retain(|(name, _)| name != "content-length");
        }
        let mut response = MockResponse {
            interim: Vec::new(),
            status: res.status,
            headers,
            body: Vec::new(),
            trailers: Vec::new(),
            failed: false,
        };
        loop {
            let (mut chunk, mut len) = (ptr::null(), 0);
            self.lock().woken = false;
            let wake_ctx = ptr::from_ref(self) as *mut c_void;
            match unsafe {
                (res.read_body)(
                    res.app_ctx,
                    wake_ctx,
                    Some(wake_response),
                    &mut chunk,
                    &mut len,
                )
            } {
                NSGI_RESPONSE_BODY_OK => response
                    .body
                    .extend_from_slice(unsafe { bytes(chunk, len) }),
                NSGI_RESPONSE_BODY_AGAIN => {
                    let mut state = self.lock();
                    while !state.woken {
                        state = self.wait(state);
                    }
                }
                NSGI_RESPONSE_BODY_END => break,
                _ => {
                    response.failed = true;
                    return Some(response);
                }
            }
        }
        if let Some(read_trailers) = res.read_trailers {
            let (mut fields, mut len) = (ptr::null(), 0);
            match unsafe { read_trailers(res.app_ctx, &mut fields, &mut len) } {
                NSGI_RESPONSE_TRAILERS_OK => {
                    response.trailers = to_strings(unsafe { fields_of(fields, len) })
                }
                _ => response.failed = true,
            }
        }
        Some(response)
    }

    /// Delivers the next chunk of `chunks`, announcing each with `AGAIN` and its wakeup first when
    /// the reader passes a `wake`, as a host still receiving it would.
    fn deliver(
        &self,
        delivery: impl FnOnce(&mut State) -> &mut Delivery,
        chunks: &[Vec<u8>],
        error: i32,
        wake: Option<(NsgiWake, *mut c_void)>,
        out_chunk: *mut *const u8,
        out_chunk_len: *mut usize,
    ) -> i32 {
        let mut state = self.lock();
        let delivery = delivery(&mut state);
        let Some(chunk) = chunks.get(delivery.next) else {
            delivery.ended = error == NSGI_REQUEST_BODY_END;
            return error;
        };
        if let Some((wake, wake_ctx)) = wake
            && !delivery.ready
        {
            delivery.ready = true;
            drop(state);
            unsafe { wake(wake_ctx) };
            return NSGI_REQUEST_BODY_AGAIN;
        }
        delivery.next += 1;
        delivery.ready = false;
        unsafe {
            out_chunk.write(chunk.as_ptr());
            out_chunk_len.write(chunk.len());
        }
        NSGI_REQUEST_BODY_OK
    }
}

fn parse_target(
    method: &str,
    extended: bool,
    target: &str,
) -> Option<(Option<String>, Option<String>, Option<String>)> {
    if method == "CONNECT" && !extended {
        return (is_authority(target) && target.contains(':'))
            .then(|| (Some(target.into()), None, None));
    }
    if target == "*" {
        return (method == "OPTIONS").then(|| (None, Some("*".into()), None));
    }
    let (authority, rest) = match target.split_once("://") {
        Some((scheme, rest)) if scheme.starts_with(|c: char| c.is_ascii_alphabetic()) => {
            let end = rest.find(['/', '?']).unwrap_or(rest.len());
            let authority = &rest[..end];
            if !is_authority(authority) {
                return None;
            }
            (Some(authority.to_owned()), &rest[end..])
        }
        _ if target.starts_with('/') => (None, target),
        _ => return None,
    };
    if rest
        .bytes()
        .any(|b| b.is_ascii_whitespace() || b == 0 || b == b'#')
    {
        return None;
    }
    let (path, query) = match rest.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (rest, None),
    };
    let path = match path {
        "" if method == "OPTIONS" && query.is_none() => "*",
        "" => "/",
        path => path,
    };
    Some((
        authority,
        Some(path.into()),
        query.filter(|query| !query.is_empty()).map(Into::into),
    ))
}

/// `host [ ":" port ]` as RFC 3986 defines it, which carries no userinfo.
fn is_authority(authority: &str) -> bool {
    crate::request::split_authority(authority.as_bytes()).is_some_and(|(host, port)| {
        (host.starts_with(b"[")
            || host
                .iter()
                .all(|&b| b.is_ascii_alphanumeric() || b"-._~%!$&'()*+,;=".contains(&b)))
            && port
                .strip_prefix(b":")
                .unwrap_or(port)
                .iter()
                .all(u8::is_ascii_digit)
            && (port.is_empty() || port[0] == b':')
    })
}

fn invalid(what: &str) -> ! {
    panic!("invalid {what}")
}

fn addr(addr: SocketAddr) -> NsgiAddr {
    let (family, octets, scope_id) = match addr {
        SocketAddr::V4(v4) => {
            let mut octets = [0; 16];
            octets[..4].copy_from_slice(&v4.ip().octets());
            (NSGI_AF_INET, octets, 0)
        }
        SocketAddr::V6(v6) => (NSGI_AF_INET6, v6.ip().octets(), v6.scope_id()),
    };
    NsgiAddr {
        family,
        port: addr.port(),
        scope_id,
        octets,
        path: ptr::null(),
        path_len: 0,
    }
}

fn views(fields: &[(String, String)]) -> Vec<NsgiHeader> {
    fields
        .iter()
        .map(|(name, value)| NsgiHeader {
            name: name.as_ptr(),
            name_len: name.len(),
            value: value.as_ptr(),
            value_len: value.len(),
        })
        .collect()
}

fn to_strings<'a>(fields: impl Iterator<Item = (&'a [u8], &'a [u8])>) -> Vec<(String, String)> {
    fields
        .map(|(name, value)| {
            (
                String::from_utf8_lossy(name).into_owned(),
                String::from_utf8_lossy(value).into_owned(),
            )
        })
        .collect()
}

/// # Safety
/// `host_ctx` is the `MockHost` a request names.
unsafe fn host<'a>(host_ctx: *mut c_void) -> &'a MockHost {
    unsafe { &*(host_ctx as *const MockHost) }
}

unsafe extern "C" fn get_var(
    host_ctx: *mut c_void,
    name: *const u8,
    name_len: usize,
    out_value: *mut *const u8,
    out_value_len: *mut usize,
) -> i32 {
    let host = unsafe { host(host_ctx) };
    let name = unsafe { bytes(name, name_len) };
    let scheme = match &host.request.scheme {
        Some(Scheme::Other(scheme)) if name == b"request.scheme" => Some(scheme.as_slice()),
        _ => None,
    };
    let value = scheme.or_else(|| {
        host.request
            .variables
            .iter()
            .find(|(key, _)| key.as_bytes() == name)
            .map(|(_, value)| value.as_bytes())
    });
    match value {
        Some(value) => {
            unsafe {
                out_value.write(value.as_ptr());
                out_value_len.write(value.len());
            }
            NSGI_VAR_OK
        }
        None => NSGI_VAR_UNKNOWN,
    }
}

unsafe extern "C" fn read_body(
    host_ctx: *mut c_void,
    wake_ctx: *mut c_void,
    wake: Option<NsgiWake>,
    out_chunk: *mut *const u8,
    out_chunk_len: *mut usize,
) -> i32 {
    let host = unsafe { host(host_ctx) };
    let error = match host.request.body_error {
        None => NSGI_REQUEST_BODY_END,
        Some(Error::BodyTerminated) => NSGI_REQUEST_BODY_ERROR_TERMINATED,
        Some(Error::BodyMalformed) => NSGI_REQUEST_BODY_ERROR_MALFORMED,
        Some(Error::BodyTooLarge) => NSGI_REQUEST_BODY_ERROR_TOO_LARGE,
        Some(Error::BodyTimeout) => NSGI_REQUEST_BODY_ERROR_TIMEOUT,
        Some(error) => panic!("invalid body error: {error:?}"),
    };
    let wake = wake.map(|wake| (wake, wake_ctx));
    host.deliver(
        |state| &mut state.body,
        &host.request.body,
        error,
        wake,
        out_chunk,
        out_chunk_len,
    )
}

unsafe extern "C" fn read_trailers(
    host_ctx: *mut c_void,
    out_trailers: *mut *const NsgiHeader,
    out_trailers_len: *mut usize,
) -> i32 {
    let host = unsafe { host(host_ctx) };
    if !host.lock().body.ended {
        return NSGI_REQUEST_TRAILERS_ERROR_INCOMPLETE;
    }
    unsafe {
        out_trailers.write(fields_ptr(&host.trailers));
        out_trailers_len.write(host.trailers.len());
    }
    NSGI_REQUEST_TRAILERS_OK
}

unsafe extern "C" fn read_tunnel(
    host_ctx: *mut c_void,
    wake_ctx: *mut c_void,
    wake: Option<NsgiWake>,
    out_chunk: *mut *const u8,
    out_chunk_len: *mut usize,
) -> i32 {
    let host = unsafe { host(host_ctx) };
    let mut state = host.lock();
    while !state.handed_over {
        if let Some(wake) = wake {
            state.tunnel_wake = Some((wake, wake_ctx as usize));
            return NSGI_TUNNEL_AGAIN;
        }
        state = host.wait(state);
    }
    if !state.switched {
        return NSGI_TUNNEL_ERROR_NOT_SWITCHED;
    }
    drop(state);
    let error = match host.request.tunnel_error {
        None => NSGI_TUNNEL_END,
        Some(Error::TunnelTerminated) => NSGI_TUNNEL_ERROR_TERMINATED,
        Some(Error::TunnelTimeout) => NSGI_TUNNEL_ERROR_TIMEOUT,
        Some(error) => panic!("invalid tunnel error: {error:?}"),
    };
    let wake = wake.map(|wake| (wake, wake_ctx));
    host.deliver(
        |state| &mut state.tunnel,
        &host.request.tunnel,
        error,
        wake,
        out_chunk,
        out_chunk_len,
    )
}

unsafe extern "C" fn inform(
    host_ctx: *mut c_void,
    status: u16,
    headers: *const NsgiHeader,
    headers_len: usize,
) -> i32 {
    let host = unsafe { host(host_ctx) };
    let mut state = host.lock();
    if state.handed_over {
        return NSGI_INFORM_ERROR_RESPONDED;
    }
    let fields: Vec<_> = unsafe { fields_of(headers, headers_len) }.collect();
    let valid = fields.iter().all(|(name, value)| {
        is_field_name(name) && is_message_text(value) && !is_connection_field(name, status)
    });
    if !is_interim_status(status) || !valid {
        return NSGI_INFORM_ERROR_INVALID;
    }
    if host.request.decline_informs {
        return NSGI_INFORM_DECLINED;
    }
    let fields = fields
        .into_iter()
        .filter(|(name, _)| *name != b"content-length");
    state.interim.push((status, to_strings(fields)));
    NSGI_INFORM_OK
}

unsafe extern "C" fn respond(host_ctx: *mut c_void, res: *const NsgiResponse) {
    let host = unsafe { host(host_ctx) };
    let res = unsafe { ptr::read(res) };
    let mut state = host.lock();
    state.response = Some(unsafe { ptr::read(&res) });
    host.hand_over(state, &res);
}

unsafe extern "C" fn wake_response(wake_ctx: *mut c_void) {
    let host = unsafe { host(wake_ctx) };
    host.lock().woken = true;
    host.changed.notify_all();
}

#[cfg(test)]
mod tests {
    use std::task::{Context, Poll};

    use super::*;
    use crate::{BodyStream, BoxError, Chunk, Reply, Request, Response, ResponseBody};

    /// A body of one chunk, which it has only once woken from another thread.
    struct Late(bool);

    impl BodyStream for Late {
        fn poll_chunk(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<Chunk, BoxError>>> {
            if std::mem::replace(&mut self.0, true) {
                return Poll::Ready(Some(Ok(Chunk::Borrowed(b"a"))));
            }
            let waker = cx.waker().clone();
            std::thread::spawn(move || waker.wake());
            Poll::Pending
        }
    }

    #[test]
    fn waits_for_a_chunk_when_the_host_reads_without_a_wake() {
        let host = MockHost::new(MockRequest::default());
        let connection = abi::open_connection();
        let app = |_: Request<'_>| -> Reply {
            Response {
                body: ResponseBody::stream(Late(false)),
                ..Default::default()
            }
            .into()
        };
        let mut res = MaybeUninit::uninit();
        let mut pending = NsgiPending {
            cancel_ctx: ptr::null_mut(),
            cancel: None,
        };
        let status = unsafe {
            abi::handle(
                || &app as &dyn App,
                &host.raw(connection),
                res.as_mut_ptr(),
                &mut pending,
            )
        };
        assert_eq!(status, NSGI_HANDLE_DONE);
        let res = unsafe { res.assume_init() };
        let (mut chunk, mut len) = (ptr::null(), 0);
        let read =
            unsafe { (res.read_body)(res.app_ctx, ptr::null_mut(), None, &mut chunk, &mut len) };
        assert_eq!(
            (read, unsafe { bytes(chunk, len) }),
            (NSGI_RESPONSE_BODY_OK, &b"a"[..])
        );
        unsafe {
            abi::free_response(&res);
            abi::close_connection(connection);
        }
    }
}
