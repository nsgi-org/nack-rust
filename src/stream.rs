use std::ffi::c_void;
use std::future::poll_fn;
use std::ptr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::task::{Context, Poll, Waker};

use nsgi::*;

use crate::{Error, Headers};

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Bytes the host lends, copied before the lender's lifetime ends.
///
/// # Safety
/// `ptr` addresses `len` readable bytes, or `len` is 0.
pub(crate) unsafe fn bytes<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    if len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(ptr, len) }
    }
}

/// The host side of one request: its context and the callbacks that take it.
pub(crate) struct Exchange {
    host_ctx: *mut c_void,
    get_var: Option<NsgiGetVar>,
    read_trailers: NsgiReadRequestTrailers,
    inform: NsgiInform,
    pub(crate) respond: NsgiRespond,
    /// Set once the host has finished with the response; a call into the host holds it shared, so
    /// none is in progress or begins after it is set.
    finished: RwLock<bool>,
    /// Serializes the callbacks [`Host`] makes, which its clones could otherwise make at once.
    calls: Mutex<()>,
}

// SAFETY: NSGI lets the application call the host from any thread, one call per callback at a
// time, which `Stream`'s `&mut self` and `calls` ensure.
unsafe impl Send for Exchange {}
unsafe impl Sync for Exchange {}

impl Exchange {
    pub(crate) fn new(req: &NsgiRequest) -> Arc<Self> {
        Arc::new(Exchange {
            host_ctx: req.host_ctx,
            get_var: req.get_var,
            read_trailers: req.read_trailers,
            inform: req.inform,
            respond: req.respond,
            finished: RwLock::new(false),
            calls: Mutex::new(()),
        })
    }

    pub(crate) fn host_ctx(&self) -> *mut c_void {
        self.host_ctx
    }

    /// Ends the window in which the application may call the host, once no call is in progress.
    pub(crate) fn finish(&self) {
        *self
            .finished
            .write()
            .unwrap_or_else(PoisonError::into_inner) = true;
    }

    /// Runs `call` with the host context while the host still takes calls.
    fn call<R>(&self, call: impl FnOnce(*mut c_void) -> Result<R, Error>) -> Result<R, Error> {
        let finished = self.finished.read().unwrap_or_else(PoisonError::into_inner);
        if *finished {
            return Err(Error::Finished);
        }
        call(self.host_ctx)
    }
}

type Read = unsafe extern "C" fn(
    *mut c_void,
    *mut c_void,
    Option<NsgiWake>,
    *mut *const u8,
    *mut usize,
) -> i32;

const _: () = assert!(
    NSGI_TUNNEL_OK == NSGI_REQUEST_BODY_OK
        && NSGI_TUNNEL_END == NSGI_REQUEST_BODY_END
        && NSGI_TUNNEL_AGAIN == NSGI_REQUEST_BODY_AGAIN
);

/// Whether the host has called the `wake` of the read that reported `AGAIN`, and the waker to
/// pass that on to.
#[derive(Default)]
struct Wakeup {
    woken: bool,
    waker: Option<Waker>,
}

/// The bytes a request body or a tunnel delivers, in the order they arrived.
pub struct Stream {
    exchange: Arc<Exchange>,
    read: Read,
    error: fn(i32) -> Error,
    wakeup: Arc<Mutex<Wakeup>>,
    /// A read reported `AGAIN`, and the host may not be called again until it wakes.
    waiting: bool,
    end: Option<Result<(), Error>>,
}

impl Stream {
    pub(crate) fn body(exchange: Arc<Exchange>, read: NsgiReadRequestBody) -> Self {
        Stream::new(exchange, read, |status| match status {
            NSGI_REQUEST_BODY_ERROR_TERMINATED => Error::BodyTerminated,
            NSGI_REQUEST_BODY_ERROR_MALFORMED => Error::BodyMalformed,
            NSGI_REQUEST_BODY_ERROR_TOO_LARGE => Error::BodyTooLarge,
            NSGI_REQUEST_BODY_ERROR_TIMEOUT => Error::BodyTimeout,
            status => Error::Reserved(status),
        })
    }

    pub(crate) fn tunnel(exchange: Arc<Exchange>, read: NsgiReadTunnel) -> Self {
        Stream::new(exchange, read, |status| match status {
            NSGI_TUNNEL_ERROR_NOT_SWITCHED => Error::TunnelNotSwitched,
            NSGI_TUNNEL_ERROR_TERMINATED => Error::TunnelTerminated,
            NSGI_TUNNEL_ERROR_TIMEOUT => Error::TunnelTimeout,
            status => Error::Reserved(status),
        })
    }

    fn new(exchange: Arc<Exchange>, read: Read, error: fn(i32) -> Error) -> Self {
        Stream {
            exchange,
            read,
            error,
            wakeup: Arc::default(),
            waiting: false,
            end: None,
        }
    }

    /// The next chunk, never empty, or `None` once the stream has ended.
    ///
    /// A chunk is copied out of host memory: the host lends it only until its next read or the end
    /// of the request, neither of which a borrow can be tied to. [`Stream::read_with`] avoids the
    /// copy.
    pub async fn read(&mut self) -> Result<Option<Vec<u8>>, Error> {
        poll_fn(|cx| self.poll_read(cx)).await
    }

    /// Runs `f` on the next chunk, never empty, in host memory, or returns `None` once the stream
    /// has ended.
    ///
    /// The host cannot finish with the response while `f` runs, so `f` should return promptly, and
    /// must not call [`Host`], whose calls may deadlock while `f` runs.
    pub async fn read_with<R>(&mut self, f: impl FnOnce(&[u8]) -> R) -> Result<Option<R>, Error> {
        let mut f = Some(f);
        poll_fn(|cx| self.poll_chunk(cx, &mut f)).await
    }

    /// Every remaining byte.
    pub async fn read_to_end(&mut self) -> Result<Vec<u8>, Error> {
        let mut bytes = Vec::new();
        while self
            .read_with(|chunk| bytes.extend_from_slice(chunk))
            .await?
            .is_some()
        {}
        Ok(bytes)
    }

    /// [`Stream::read`] as a poll, for a [`crate::BodyStream`] to call.
    pub fn poll_read(&mut self, cx: &mut Context<'_>) -> Poll<Result<Option<Vec<u8>>, Error>> {
        self.poll_chunk(cx, &mut Some(<[u8]>::to_vec))
    }

    /// Polls for the next chunk, and on one takes `f` and runs it on the chunk.
    fn poll_chunk<R>(
        &mut self,
        cx: &mut Context<'_>,
        f: &mut Option<impl FnOnce(&[u8]) -> R>,
    ) -> Poll<Result<Option<R>, Error>> {
        loop {
            if let Some(end) = self.end {
                return Poll::Ready(end.map(|()| None));
            }
            if self.waiting {
                let mut wakeup = lock(&self.wakeup);
                if !wakeup.woken {
                    wakeup.waker = Some(cx.waker().clone());
                    return Poll::Pending;
                }
                self.waiting = false;
            }
            *lock(&self.wakeup) = Wakeup {
                woken: false,
                waker: Some(cx.waker().clone()),
            };
            let result = self.exchange.call(|host_ctx| {
                let wake_ctx = Arc::into_raw(self.wakeup.clone()) as *mut c_void;
                let (mut chunk, mut len) = (ptr::null(), 0);
                // SAFETY: `host_ctx` and `read` come from the same request, which the host has not
                // finished with.
                let status =
                    unsafe { (self.read)(host_ctx, wake_ctx, Some(wake), &mut chunk, &mut len) };
                if status != NSGI_REQUEST_BODY_AGAIN {
                    // SAFETY: Only a read reporting `AGAIN` hands `wake_ctx` to a `wake` call.
                    drop(unsafe { Arc::from_raw(wake_ctx as *const Mutex<Wakeup>) });
                }
                // SAFETY: The chunk stays valid until the next read, and until the host finishes
                // with the response, which `call` holds off.
                Ok((
                    status,
                    (status == NSGI_REQUEST_BODY_OK).then(|| {
                        f.take().expect("polled after it returned a chunk")(unsafe {
                            bytes(chunk, len)
                        })
                    }),
                ))
            });
            match result {
                Err(error) => return Poll::Ready(Err(error)),
                Ok((_, Some(chunk))) => return Poll::Ready(Ok(Some(chunk))),
                Ok((NSGI_REQUEST_BODY_END, None)) => self.end = Some(Ok(())),
                Ok((NSGI_REQUEST_BODY_AGAIN, None)) => self.waiting = true,
                Ok((status, None)) => self.end = Some(Err((self.error)(status))),
            }
        }
    }
}

/// The [`NsgiWake`] a [`Stream`] passes, taking the `Arc<Mutex<Wakeup>>` it was given.
unsafe extern "C" fn wake(wake_ctx: *mut c_void) {
    // SAFETY: `Stream::poll_read` leaked this reference for the one `wake` call the host makes.
    let wakeup = unsafe { Arc::from_raw(wake_ctx as *const Mutex<Wakeup>) };
    let waker = {
        let mut wakeup = lock(&wakeup);
        wakeup.woken = true;
        wakeup.waker.take()
    };
    if let Some(waker) = waker {
        waker.wake();
    }
}

/// The host's services for a request: variables, trailers and interim responses.
#[derive(Clone)]
pub struct Host(pub(crate) Arc<Exchange>);

impl Host {
    /// Connection and server metadata named `name`, such as `tls.version`, or `None` when the host
    /// does not recognize it.
    pub fn variable(&self, name: &str) -> Result<Option<Vec<u8>>, Error> {
        let Some(get_var) = self.0.get_var else {
            return Ok(None);
        };
        let _call = lock(&self.0.calls);
        self.0.call(|host_ctx| {
            let (mut value, mut len) = (ptr::null(), 0);
            // SAFETY: The value stays valid until the next `get_var` call, which `calls` holds off.
            match unsafe { get_var(host_ctx, name.as_ptr(), name.len(), &mut value, &mut len) } {
                NSGI_VAR_OK => Ok(Some(unsafe { bytes(value, len) }.to_vec())),
                NSGI_VAR_UNKNOWN => Ok(None),
                NSGI_VAR_ERROR => Err(Error::Variable),
                status => Err(Error::Reserved(status)),
            }
        })
    }

    /// The request's trailer fields, once its body has ended.
    #[allow(clippy::type_complexity)]
    pub fn trailers(&self) -> Result<Vec<(Vec<u8>, Vec<u8>)>, Error> {
        let _call = lock(&self.0.calls);
        self.0.call(|host_ctx| {
            let (mut fields, mut len) = (ptr::null(), 0);
            match unsafe { (self.0.read_trailers)(host_ctx, &mut fields, &mut len) } {
                // SAFETY: The fields stay valid until the next `read_trailers` call.
                NSGI_REQUEST_TRAILERS_OK => Ok(unsafe { fields_of(fields, len) }
                    .map(|(name, value)| (name.to_vec(), value.to_vec()))
                    .collect()),
                NSGI_REQUEST_TRAILERS_ERROR_INCOMPLETE => Err(Error::TrailersIncomplete),
                status => Err(Error::Reserved(status)),
            }
        })
    }

    /// Sends an interim response ahead of the final one: `true` when the host accepts it, `false`
    /// when it declines it.
    pub fn inform(&self, status: u16, headers: &Headers) -> Result<bool, Error> {
        let fields = header_views(headers);
        let _call = lock(&self.0.calls);
        self.0.call(|host_ctx| {
            match unsafe { (self.0.inform)(host_ctx, status, fields_ptr(&fields), fields.len()) } {
                NSGI_INFORM_OK => Ok(true),
                NSGI_INFORM_DECLINED => Ok(false),
                NSGI_INFORM_ERROR_INVALID => Err(Error::InformInvalid),
                NSGI_INFORM_ERROR_RESPONDED => Err(Error::InformResponded),
                status => Err(Error::Reserved(status)),
            }
        })
    }
}

/// The fields of an NSGI header array.
///
/// # Safety
/// `fields` addresses `len` valid headers, or `len` is 0, and outlives `'a`.
pub(crate) unsafe fn fields_of<'a>(
    fields: *const NsgiHeader,
    len: usize,
) -> impl Iterator<Item = (&'a [u8], &'a [u8])> {
    let fields = if len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(fields, len) }
    };
    fields.iter().map(|field| unsafe {
        (
            bytes(field.name, field.name_len),
            bytes(field.value, field.value_len),
        )
    })
}

/// NSGI headers viewing `headers`, valid while it is neither moved out of nor changed.
pub(crate) fn header_views(headers: &Headers) -> Vec<NsgiHeader> {
    headers
        .iter()
        .map(|(name, value)| NsgiHeader {
            name: name.as_ptr(),
            name_len: name.len(),
            value: value.as_ptr(),
            value_len: value.len(),
        })
        .collect()
}

/// The pointer NSGI expects for `fields`: null when empty.
pub(crate) fn fields_ptr(fields: &[NsgiHeader]) -> *const NsgiHeader {
    if fields.is_empty() {
        ptr::null()
    } else {
        fields.as_ptr()
    }
}
