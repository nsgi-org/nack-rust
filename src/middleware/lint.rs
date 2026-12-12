use std::task::{Context, Poll};

use crate::spec::*;
use crate::{App, BodyStream, BoxError, Chunk, Headers, Reply, Request, Response, ResponseBody};

/// Checks a response against the rules NSGI states for it, answering 500 with the rule a response
/// breaks as its body, or failing a streamed body that breaks one once it has been sent.
///
/// The types already hold a request, and an interim response, to what the host checks for them.
pub struct Lint<A>(pub A);

impl<A: App> App for Lint<A> {
    fn call(&self, req: Request<'_>) -> Reply {
        let method = req.method().to_vec();
        let http_version = req.http_version();
        let request_upgrades = upgrade_protocols(req.headers());
        self.0.call(req).map(move |res| {
            match check(res, &method, http_version, &request_upgrades) {
                Ok(res) => res,
                Err(message) => Response {
                    status: 500,
                    body: message.into(),
                    ..Response::default()
                },
            }
        })
    }
}

fn check(
    mut res: Response,
    method: &[u8],
    http_version: Option<(u8, u8)>,
    request_upgrades: &[Vec<u8>],
) -> Result<Response, String> {
    let status = res.status;
    if !is_final_status(status) {
        return Err(format!("status must be in 200..=599, or 101, got {status}"));
    }
    check_fields(&res.headers, "headers")?;
    let mut content_length = None;
    for (name, value) in res.headers.iter() {
        if is_connection_field(name.as_bytes(), status) {
            return Err(format!("headers of a {status} must not carry {name}"));
        }
        if name == "content-length" {
            if content_length.is_some() {
                return Err("headers must not carry more than one content-length".into());
            }
            if !is_content_length(value.as_bytes()) {
                return Err(format!(
                    "content-length must be a decimal number, got {value:?}"
                ));
            }
            content_length = Some(value.parse().unwrap_or(u64::MAX));
        }
    }
    let response_upgrades = upgrade_protocols(
        res.headers
            .iter()
            .map(|(name, value)| (name.as_bytes(), value.as_bytes())),
    );
    let switched = switches_to_tunnel(
        status,
        &response_upgrades,
        method,
        http_version,
        request_upgrades,
    );
    if status == 101 && !switched {
        return Err("a 101 must switch to a tunnel".into());
    }
    let expected = Expected {
        content_length: content_length.filter(|_| !carries_no_content(status, method) && !switched),
        reset_content: status == 205 && !switched,
    };
    res.body = match res.body {
        ResponseBody::Full(content) => {
            expected.check(content.len() as u64)?;
            ResponseBody::Full(content)
        }
        ResponseBody::Stream(stream) => ResponseBody::stream(Checked {
            stream,
            expected,
            len: 0,
        }),
    };
    Ok(res)
}

fn check_fields(fields: &Headers, name: &str) -> Result<(), String> {
    match fields
        .iter()
        .find(|(key, value)| !is_field_name(key.as_bytes()) || !is_message_text(value.as_bytes()))
    {
        Some(field) => Err(format!(
            "{name} must carry lowercase token names and message text, got {field:?}"
        )),
        None => Ok(()),
    }
}

/// What the body's length must be.
struct Expected {
    content_length: Option<u64>,
    reset_content: bool,
}

impl Expected {
    fn check(&self, len: u64) -> Result<(), String> {
        if let Some(content_length) = self.content_length.filter(|&declared| declared != len) {
            return Err(format!(
                "body must produce the {content_length} bytes content-length declares, got {len}"
            ));
        }
        if self.reset_content && len != 0 {
            return Err(format!("body of a 205 must produce no bytes, got {len}"));
        }
        Ok(())
    }
}

struct Checked {
    stream: Box<dyn BodyStream>,
    expected: Expected,
    len: u64,
}

impl BodyStream for Checked {
    fn poll_chunk(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<Chunk, BoxError>>> {
        let poll = self.stream.poll_chunk(cx);
        match &poll {
            Poll::Ready(Some(Ok(chunk))) => self.len += chunk.len() as u64,
            Poll::Ready(None) => self.expected.check(self.len)?,
            _ => {}
        }
        poll
    }

    fn has_trailers(&self) -> bool {
        self.stream.has_trailers()
    }

    fn trailers(&mut self) -> Result<Headers, BoxError> {
        let trailers = self.stream.trailers()?;
        check_fields(&trailers, "trailers")?;
        Ok(trailers)
    }
}
