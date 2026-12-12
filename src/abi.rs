//! The NSGI application functions [`crate::export!`] exports, and the response callbacks they hand
//! the host.

use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};

use nsgi::*;

use crate::executor::{Task, block_on, spawn};
use crate::stream::{Exchange, fields_ptr, header_views, lock};
use crate::{App, BodyStream, Chunk, Connection, Headers, Reply, Request, Response, ResponseBody};

pub fn open_connection() -> *mut c_void {
    Box::into_raw(Box::new(Arc::new(Connection::default()))) as *mut c_void
}

/// # Safety
/// `connection_ctx` came from [`open_connection`], and is closed once.
pub unsafe fn close_connection(connection_ctx: *mut c_void) {
    let connection = unsafe { Box::from_raw(connection_ctx as *mut Arc<Connection>) };
    let _ = catch_unwind(AssertUnwindSafe(|| drop(connection)));
}

/// # Safety
/// The arguments are those NSGI passes `nsgi_handle`.
pub unsafe fn handle<'a>(
    app: impl FnOnce() -> &'a dyn App,
    req: *const NsgiRequest,
    out_res: *mut NsgiResponse,
    out_pending: *mut NsgiPending,
) -> i32 {
    let raw = unsafe { &*req };
    let exchange = Exchange::new(raw);
    let reply = catch_unwind(AssertUnwindSafe(|| {
        match app().call(unsafe { Request::new(raw, exchange.clone()) }) {
            Reply::Response(res) => Ok(res),
            Reply::Deferred(future) => {
                let task = Task::new(future, exchange.clone());
                let pending = NsgiPending {
                    cancel_ctx: Arc::into_raw(task.clone()) as *mut c_void,
                    cancel: Some(cancel),
                };
                spawn(task);
                Err(pending)
            }
        }
    }));
    match reply {
        Err(_) => unsafe { out_res.write(Outgoing::into_raw(internal_error(), exchange)) },
        Ok(Ok(res)) => unsafe { out_res.write(Outgoing::into_raw(res, exchange)) },
        Ok(Err(pending)) => {
            unsafe { out_pending.write(pending) };
            return NSGI_HANDLE_PENDING;
        }
    }
    NSGI_HANDLE_DONE
}

unsafe extern "C" fn cancel(cancel_ctx: *mut c_void) {
    let task = cancel_ctx as *const Task;
    // SAFETY: `handle` lent the host this reference, which stays alive until `respond` returns,
    // and a cancel call never follows one.
    unsafe {
        Arc::increment_strong_count(task);
        Arc::from_raw(task)
    }
    .cancel();
}

/// # Safety
/// `res` is a response [`handle`] or `respond` handed over, freed once.
pub unsafe fn free_response(res: *const NsgiResponse) {
    let outgoing = unsafe { Box::from_raw((*res).app_ctx as *mut Outgoing) };
    let exchange = outgoing.exchange.clone();
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if let Some(wake) = &outgoing.wake {
            wake.fire();
        }
        drop(outgoing);
    }));
    exchange.finish();
}

pub(crate) fn internal_error() -> Response {
    Response {
        status: 500,
        ..Response::default()
    }
}

/// Hands `response` to the host through `respond`.
pub(crate) fn respond(exchange: &Arc<Exchange>, response: Response) {
    let res = Outgoing::into_raw(response, exchange.clone());
    unsafe { (exchange.respond)(exchange.host_ctx(), &res) };
}

/// A response the host borrows until it frees it.
struct Outgoing {
    response: Response,
    fields: Vec<NsgiHeader>,
    exchange: Arc<Exchange>,
    /// The chunk the host borrows until its next read.
    chunk: Chunk,
    /// The status every read reports once the body has ended.
    end: Option<i32>,
    /// The wakeup owed to the host's latest read reporting `AGAIN`.
    wake: Option<Arc<HostWake>>,
    trailers: (Headers, Vec<NsgiHeader>),
}

impl Outgoing {
    fn into_raw(response: Response, exchange: Arc<Exchange>) -> NsgiResponse {
        let has_trailers = catch_unwind(AssertUnwindSafe(
            || matches!(&response.body, ResponseBody::Stream(stream) if stream.has_trailers()),
        ));
        let (response, has_trailers) = match has_trailers {
            Ok(has_trailers) => (response, has_trailers),
            Err(_) => {
                let _ = catch_unwind(AssertUnwindSafe(|| drop(response)));
                (internal_error(), false)
            }
        };
        let status = response.status;
        // The views address the heap memory of `response.headers`, which moving it leaves in place.
        let fields = header_views(&response.headers);
        let outgoing = Box::new(Outgoing {
            response,
            fields,
            exchange,
            chunk: Chunk::Borrowed(b""),
            end: None,
            wake: None,
            trailers: Default::default(),
        });
        NsgiResponse {
            status,
            headers: fields_ptr(&outgoing.fields),
            headers_len: outgoing.fields.len(),
            app_ctx: Box::into_raw(outgoing) as *mut c_void,
            read_body,
            read_trailers: has_trailers.then_some(read_trailers),
        }
    }

    fn read(&mut self, wake: Option<(NsgiWake, *mut c_void)>) -> i32 {
        if let Some(end) = self.end {
            return end;
        }
        let stream = match &mut self.response.body {
            ResponseBody::Full(chunk) => {
                self.end = Some(NSGI_RESPONSE_BODY_END);
                self.chunk = std::mem::take(chunk);
                return if self.chunk.is_empty() {
                    NSGI_RESPONSE_BODY_END
                } else {
                    NSGI_RESPONSE_BODY_OK
                };
            }
            ResponseBody::Stream(stream) => stream,
        };
        let poll = match wake {
            None => Poll::Ready(block_on(std::future::poll_fn(|cx| {
                next_chunk(&mut **stream, cx)
            }))),
            Some(wake) => {
                let host_wake = Arc::new(HostWake(Mutex::new(WakeState::Polling { woken: false })));
                let poll = next_chunk(
                    &mut **stream,
                    &mut Context::from_waker(&Waker::from(host_wake.clone())),
                );
                host_wake.polled(wake, poll.is_pending());
                self.wake = Some(host_wake);
                poll
            }
        };
        match poll {
            Poll::Pending => NSGI_RESPONSE_BODY_AGAIN,
            Poll::Ready(Some(Ok(chunk))) => {
                self.chunk = chunk;
                NSGI_RESPONSE_BODY_OK
            }
            Poll::Ready(None) => *self.end.insert(NSGI_RESPONSE_BODY_END),
            Poll::Ready(Some(Err(_))) => *self.end.insert(NSGI_RESPONSE_BODY_ERROR),
        }
    }
}

fn next_chunk(
    stream: &mut dyn BodyStream,
    cx: &mut Context<'_>,
) -> Poll<Option<Result<Chunk, crate::BoxError>>> {
    loop {
        match stream.poll_chunk(cx) {
            Poll::Ready(Some(Ok(chunk))) if chunk.is_empty() => continue,
            poll => return poll,
        }
    }
}

unsafe extern "C" fn read_body(
    app_ctx: *mut c_void,
    wake_ctx: *mut c_void,
    wake: Option<NsgiWake>,
    out_chunk: *mut *const u8,
    out_chunk_len: *mut usize,
) -> i32 {
    let outgoing = unsafe { &mut *(app_ctx as *mut Outgoing) };
    let status = catch_unwind(AssertUnwindSafe(|| {
        outgoing.read(wake.map(|wake| (wake, wake_ctx)))
    }))
    .unwrap_or_else(|_| *outgoing.end.insert(NSGI_RESPONSE_BODY_ERROR));
    if status == NSGI_RESPONSE_BODY_OK {
        unsafe {
            out_chunk.write(outgoing.chunk.as_ptr());
            out_chunk_len.write(outgoing.chunk.len());
        }
    }
    status
}

unsafe extern "C" fn read_trailers(
    app_ctx: *mut c_void,
    out_trailers: *mut *const NsgiHeader,
    out_trailers_len: *mut usize,
) -> i32 {
    let outgoing = unsafe { &mut *(app_ctx as *mut Outgoing) };
    let ResponseBody::Stream(stream) = &mut outgoing.response.body else {
        return NSGI_RESPONSE_TRAILERS_ERROR;
    };
    let Ok(Ok(trailers)) = catch_unwind(AssertUnwindSafe(|| stream.trailers())) else {
        return NSGI_RESPONSE_TRAILERS_ERROR;
    };
    let fields = header_views(&trailers);
    unsafe {
        out_trailers.write(fields_ptr(&fields));
        out_trailers_len.write(fields.len());
    }
    outgoing.trailers = (trailers, fields);
    NSGI_RESPONSE_TRAILERS_OK
}

enum WakeState {
    /// The stream is being polled, and has or has not woken its waker yet.
    Polling {
        woken: bool,
    },
    /// The read reported `AGAIN`, and the host awaits this wake.
    Owed(NsgiWake, *mut c_void),
    Done,
}

/// The waker a [`BodyStream`] gets when the host reads with a `wake`, calling it exactly once for
/// a read reporting `AGAIN` and never for any other.
struct HostWake(Mutex<WakeState>);

// SAFETY: NSGI lets `wake` be called from any thread.
unsafe impl Send for HostWake {}
unsafe impl Sync for HostWake {}

impl HostWake {
    /// Settles what the read owes the host once its poll has returned.
    fn polled(&self, (wake, wake_ctx): (NsgiWake, *mut c_void), pending: bool) {
        let mut state = lock(&self.0);
        *state = match *state {
            WakeState::Polling { woken: false } if pending => WakeState::Owed(wake, wake_ctx),
            WakeState::Polling { woken: true } if pending => {
                unsafe { wake(wake_ctx) };
                WakeState::Done
            }
            _ => WakeState::Done,
        };
    }

    /// Records a wakeup during the poll, or pays an owed one, holding the lock so that a
    /// concurrent `free_response` waits for it.
    fn fire(&self) {
        let mut state = lock(&self.0);
        match *state {
            WakeState::Polling { .. } => *state = WakeState::Polling { woken: true },
            WakeState::Owed(wake, wake_ctx) => {
                unsafe { wake(wake_ctx) };
                *state = WakeState::Done;
            }
            WakeState::Done => {}
        }
    }
}

impl Wake for HostWake {
    fn wake(self: Arc<Self>) {
        self.fire();
    }
}
