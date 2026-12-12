#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use nack::mock::{Mock, MockRequest, MockResponse};
use nack::{Reply, Request, Response};

/// What `f` makes of the request `request` sends.
pub fn observe<T: Send + 'static>(
    request: MockRequest,
    f: impl Fn(&mut Request<'_>) -> T + Send + Sync + 'static,
) -> T {
    let observed = Arc::new(Mutex::new(None));
    let slot = observed.clone();
    Mock::new(move |mut req: Request<'_>| -> Reply {
        *slot.lock().unwrap() = Some(f(&mut req));
        Response::default().into()
    })
    .request(request);
    observed.lock().unwrap().take().expect("the app was called")
}

/// The response `app` answers `request` with.
pub fn respond(
    request: MockRequest,
    app: impl Fn(Request<'_>) -> Reply + Send + Sync + 'static,
) -> MockResponse {
    Mock::new(app).request(request)
}

pub fn fields(fields: &[(&str, &str)]) -> Vec<(String, String)> {
    fields
        .iter()
        .map(|&(name, value)| (name.into(), value.into()))
        .collect()
}
