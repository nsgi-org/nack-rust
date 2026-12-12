//! # Nack: Rust toolkit for NSGI applications
//!
//! An [`App`] answers each [`Request`] with a [`Reply`]: a [`Response`] it has now, or a future
//! that resolves to one later. [`export!`] turns an `App` into the four C ABI functions an NSGI
//! host loads, so a `cdylib` crate is an NSGI application with one line:
//!
//! ```rust,ignore
//! nack::export!(|_req: nack::Request<'_>| nack::Response {
//!     headers: [("content-type", "text/plain")].into_iter().collect(),
//!     body: "Hello".into(),
//!     ..Default::default()
//! }
//! .into());
//! ```
//!
//! [`mock::Mock`] drives an `App` through those same functions with a host of its own, so tests
//! run the code path a real host does.

#[doc(hidden)]
pub mod abi;
mod error;
mod executor;
mod headers;
pub mod middleware;
pub mod mime;
pub mod mock;
pub mod query;
mod request;
mod response;
pub mod spec;
mod stream;
mod url_map;

use std::future::Future;
use std::pin::Pin;

pub use error::Error;
pub use executor::block_on;
pub use headers::Headers;
#[doc(hidden)]
pub use nsgi;
pub use request::{Address, Connection, Request, Scheme};
pub use response::{
    BodyStream, BoxError, Chunk, Cookie, InvalidCookie, Response, ResponseBody, SameSite,
};
pub use stream::{Host, Stream};
pub use url_map::{InvalidReference, UrlMap};

/// An NSGI application.
///
/// One instance serves every request, concurrently on any thread, so state it keeps for a request
/// belongs in the request's own future rather than in the instance.
pub trait App: Send + Sync + 'static {
    /// Answers `req`. Borrowed request fields end with this call; [`Request::body`],
    /// [`Request::tunnel`] and [`Request::host`] are owned, and stay usable until the host has
    /// finished with the response.
    fn call(&self, req: Request<'_>) -> Reply;
}

impl<F: Fn(Request<'_>) -> Reply + Send + Sync + 'static> App for F {
    fn call(&self, req: Request<'_>) -> Reply {
        self(req)
    }
}

impl App for Box<dyn App> {
    fn call(&self, req: Request<'_>) -> Reply {
        (**self).call(req)
    }
}

/// What [`App::call`] answers with.
pub enum Reply {
    /// A response handed over as `call` returns.
    Response(Response),
    /// A response handed over once the future resolves. The host may stop wanting it, and the
    /// future is then dropped, unresolved.
    Deferred(Pin<Box<dyn Future<Output = Response> + Send>>),
}

impl Reply {
    /// A reply resolving `future` after `call` returns.
    pub fn deferred(future: impl Future<Output = Response> + Send + 'static) -> Self {
        Reply::Deferred(Box::pin(future))
    }

    /// Applies `f` to the response, whenever it is handed over.
    pub fn map(self, f: impl FnOnce(Response) -> Response + Send + 'static) -> Self {
        match self {
            Reply::Response(res) => Reply::Response(f(res)),
            Reply::Deferred(future) => Reply::deferred(async move { f(future.await) }),
        }
    }
}

impl From<Response> for Reply {
    fn from(res: Response) -> Self {
        Reply::Response(res)
    }
}

/// Exports `$app`, an expression evaluating to an [`App`], as the NSGI application functions
/// `nsgi_open_connection`, `nsgi_handle`, `nsgi_free_response` and `nsgi_close_connection`.
/// `$app` is evaluated once, on the first request.
#[macro_export]
macro_rules! export {
    ($app:expr) => {
        fn __nack_app() -> &'static dyn $crate::App {
            static APP: ::std::sync::OnceLock<::std::boxed::Box<dyn $crate::App>> =
                ::std::sync::OnceLock::new();
            &**APP.get_or_init(|| ::std::boxed::Box::new($app))
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn nsgi_open_connection() -> *mut ::core::ffi::c_void {
            $crate::abi::open_connection()
        }

        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn nsgi_handle(
            req: *const $crate::nsgi::NsgiRequest,
            out_res: *mut $crate::nsgi::NsgiResponse,
            out_pending: *mut $crate::nsgi::NsgiPending,
        ) -> i32 {
            unsafe { $crate::abi::handle(__nack_app, req, out_res, out_pending) }
        }

        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn nsgi_free_response(res: *const $crate::nsgi::NsgiResponse) {
            unsafe { $crate::abi::free_response(res) }
        }

        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn nsgi_close_connection(connection_ctx: *mut ::core::ffi::c_void) {
            unsafe { $crate::abi::close_connection(connection_ctx) }
        }

        const _: $crate::nsgi::NsgiOpenConnection = nsgi_open_connection;
        const _: $crate::nsgi::NsgiApp = nsgi_handle;
        const _: $crate::nsgi::NsgiFreeResponse = nsgi_free_response;
        const _: $crate::nsgi::NsgiCloseConnection = nsgi_close_connection;
    };
}
