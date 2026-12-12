mod support;

use std::task::{Context, Poll};

use nack::middleware::{ContentLength, Head, Lint};
use nack::mock::{Mock, MockRequest};
use nack::{BodyStream, BoxError, Chunk, Headers, Reply, Request, Response, ResponseBody};
use support::fields;

fn method(method: &str) -> MockRequest {
    MockRequest {
        method: method.into(),
        ..Default::default()
    }
}

fn answer(
    status: u16,
    headers: &[(&'static str, &'static str)],
    body: impl Into<ResponseBody>,
) -> Response {
    Response {
        status,
        headers: headers.iter().copied().collect(),
        body: body.into(),
    }
}

#[test]
fn content_length_declares_the_length_of_a_full_body() {
    let mock = Mock::new(ContentLength(|_: Request<'_>| -> Reply {
        answer(200, &[], "ab").into()
    }));
    assert_eq!(
        mock.request(MockRequest::default()).headers,
        fields(&[("content-length", "2")])
    );
}

#[test]
fn content_length_leaves_a_declared_length_a_stream_and_bodyless_responses() {
    let declared = Mock::new(ContentLength(|_: Request<'_>| -> Reply {
        answer(200, &[("content-length", "2")], "ab").into()
    }));
    assert_eq!(
        declared.request(MockRequest::default()).headers,
        fields(&[("content-length", "2")])
    );
    let streamed = Mock::new(ContentLength(|_: Request<'_>| -> Reply {
        answer(200, &[], ResponseBody::stream(Trailing)).into()
    }));
    assert_eq!(streamed.request(MockRequest::default()).headers, []);
    for (method, status) in [("HEAD", 200), ("GET", 204), ("GET", 304), ("CONNECT", 200)] {
        let mock = Mock::new(ContentLength(move |_: Request<'_>| -> Reply {
            answer(status, &[], "").into()
        }));
        let target = if method == "CONNECT" { "a:1" } else { "/" };
        let res = mock.request(MockRequest {
            method: method.into(),
            target: target.into(),
            ..Default::default()
        });
        assert_eq!(res.headers, [], "{method} {status}");
    }
}

#[test]
fn head_drops_the_body_of_a_response_to_head() {
    let mock = Mock::new(Head(|_: Request<'_>| -> Reply {
        answer(200, &[("content-length", "2")], "ab").into()
    }));
    let (head, get) = (mock.request(method("HEAD")), mock.request(method("GET")));
    assert_eq!(
        (head.headers, head.body),
        (fields(&[("content-length", "2")]), vec![])
    );
    assert_eq!(get.body, b"ab");
}

type Answer = fn() -> Response;

fn lint(
    request: MockRequest,
    response: impl Fn() -> Response + Send + Sync + 'static,
) -> (u16, String, bool) {
    let res = Mock::new(Lint(move |_: Request<'_>| -> Reply {
        Reply::deferred(std::future::ready(response()))
    }))
    .request(request);
    (res.status, String::from_utf8(res.body).unwrap(), res.failed)
}

#[test]
fn lint_passes_a_conforming_response_through() {
    assert_eq!(
        lint(MockRequest::default(), || answer(
            200,
            &[("a", "1"), ("content-length", "2")],
            "ab"
        )),
        (200, "ab".into(), false)
    );
    assert_eq!(
        lint(method("HEAD"), || answer(
            200,
            &[("content-length", "2")],
            ""
        )),
        (200, "".into(), false)
    );
    let upgrade = MockRequest {
        headers: fields(&[("upgrade", "a")]),
        ..Default::default()
    };
    assert_eq!(
        lint(upgrade, || answer(101, &[("upgrade", "a")], "b")),
        (101, "b".into(), false)
    );
}

#[test]
fn lint_answers_500_to_a_response_breaking_a_rule() {
    let cases: [(Answer, &str); 8] = [
        (
            || answer(100, &[], ""),
            "status must be in 200..=599, or 101, got 100",
        ),
        (
            || answer(200, &[("A", "1")], ""),
            r#"headers must carry lowercase token names and message text, got ("A", "1")"#,
        ),
        (
            || answer(200, &[("a", " 1")], ""),
            r#"headers must carry lowercase token names and message text, got ("a", " 1")"#,
        ),
        (
            || answer(200, &[("connection", "close")], ""),
            "headers of a 200 must not carry connection",
        ),
        (
            || answer(200, &[("content-length", "0"), ("content-length", "0")], ""),
            "headers must not carry more than one content-length",
        ),
        (
            || answer(200, &[("content-length", "-1")], ""),
            r#"content-length must be a decimal number, got "-1""#,
        ),
        (
            || answer(200, &[("content-length", "1")], ""),
            "body must produce the 1 bytes content-length declares, got 0",
        ),
        (
            || answer(205, &[], "a"),
            "body of a 205 must produce no bytes, got 1",
        ),
    ];
    for (response, message) in cases {
        assert_eq!(
            lint(MockRequest::default(), response),
            (500, message.into(), false)
        );
    }
    assert_eq!(
        lint(MockRequest::default(), || answer(
            101,
            &[("upgrade", "a")],
            ""
        )),
        (500, "a 101 must switch to a tunnel".into(), false)
    );
}

/// A body of `a` with a trailer field breaking the field rules.
struct Trailing;

impl BodyStream for Trailing {
    fn poll_chunk(&mut self, _: &mut Context<'_>) -> Poll<Option<Result<Chunk, BoxError>>> {
        Poll::Ready(None)
    }

    fn has_trailers(&self) -> bool {
        true
    }

    fn trailers(&mut self) -> Result<Headers, BoxError> {
        Ok(Headers::from_iter([("A", "1")]))
    }
}

#[test]
fn lint_fails_a_streamed_body_breaking_a_rule() {
    assert_eq!(
        lint(MockRequest::default(), || answer(
            200,
            &[("content-length", "1")],
            ResponseBody::stream(Trailing)
        )),
        (200, "".into(), true)
    );
    assert_eq!(
        lint(MockRequest::default(), || answer(
            200,
            &[],
            ResponseBody::stream(Trailing)
        )),
        (200, "".into(), true)
    );
}
