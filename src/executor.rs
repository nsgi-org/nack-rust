use std::future::Future;
use std::num::NonZero;
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};

use crate::Response;
use crate::abi::{internal_error, respond};
use crate::stream::{Exchange, lock};

type Deferred = Pin<Box<dyn Future<Output = Response> + Send>>;

/// A deferred response being resolved, polled on a worker thread whenever it is woken.
pub(crate) struct Task {
    future: Mutex<Option<Deferred>>,
    exchange: Arc<Exchange>,
    /// The task is queued and will be polled, so a wakeup has nothing to add.
    queued: AtomicBool,
    canceled: AtomicBool,
}

impl Task {
    pub(crate) fn new(future: Deferred, exchange: Arc<Exchange>) -> Arc<Self> {
        Arc::new(Task {
            future: Mutex::new(Some(future)),
            exchange,
            queued: AtomicBool::new(false),
            canceled: AtomicBool::new(false),
        })
    }

    /// Has the task polled once the host stops wanting the response, which drops the future.
    pub(crate) fn cancel(self: Arc<Self>) {
        self.canceled.store(true, Ordering::Release);
        self.wake();
    }

    fn run(self: Arc<Self>) {
        self.queued.store(false, Ordering::Release);
        let mut slot = lock(&self.future);
        let Some(future) = slot.as_mut() else { return };
        let response = if self.canceled.load(Ordering::Acquire) {
            None
        } else {
            let waker = Waker::from(self.clone());
            let poll = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                future.as_mut().poll(&mut Context::from_waker(&waker))
            }));
            match poll {
                Ok(Poll::Pending) => return,
                Ok(Poll::Ready(response)) => Some(response),
                Err(_) => None,
            }
        };
        let future = slot.take();
        drop(slot);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(future)));
        respond(&self.exchange, response.unwrap_or_else(internal_error));
        // SAFETY: Releases the reference `abi::handle` lent the host as `cancel_ctx`, which
        // nothing reaches once `respond` has returned.
        unsafe { Arc::decrement_strong_count(Arc::as_ptr(&self)) };
    }
}

impl Wake for Task {
    fn wake(self: Arc<Self>) {
        if !self.queued.swap(true, Ordering::AcqRel) {
            spawn(self);
        }
    }
}

/// Queues `task` for a worker thread, starting one per available core on first use.
pub(crate) fn spawn(task: Arc<Task>) {
    static QUEUE: OnceLock<Sender<Arc<Task>>> = OnceLock::new();
    let queue = QUEUE.get_or_init(|| {
        let (sender, receiver) = channel::<Arc<Task>>();
        let receiver = Arc::new(Mutex::new(receiver));
        for _ in 0..thread::available_parallelism().map_or(1, NonZero::get) {
            let receiver = receiver.clone();
            thread::Builder::new()
                .name("nack".into())
                .spawn(move || {
                    loop {
                        let Ok(task) = lock(&receiver).recv() else {
                            break;
                        };
                        task.run();
                    }
                })
                .expect("spawning a nack worker thread");
        }
        sender
    });
    queue.send(task).expect("nack worker threads never stop");
}

struct Unpark(Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// Runs `future` to completion on the current thread, which it blocks while the future waits.
///
/// [`crate::App::call`] uses it to wait on a [`crate::Stream`], such as the request body. A tunnel
/// makes no progress until `call` returns, so waiting on one there never ends.
pub fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    let waker = Waker::from(Arc::new(Unpark(thread::current())));
    let mut cx = Context::from_waker(&waker);
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut cx) {
            return output;
        }
        thread::park();
    }
}
