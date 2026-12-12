mod support;

use std::task::{Context, Poll};

use nack::mock::{Mock, MockRequest};
use nack::{
    BodyStream, BoxError, Chunk, Error, Headers, Reply, Request, Response, ResponseBody, Scheme,
    block_on,
};
use support::{fields, observe, respond};

fn target(method: &str, target: &str) -> MockRequest {
    MockRequest {
        method: method.into(),
        target: target.into(),
        ..Default::default()
    }
}

type Head = (Option<Vec<u8>>, Option<Vec<u8>>, Option<Vec<u8>>);

fn head(request: MockRequest) -> Head {
    observe(request, |req| {
        (
            req.authority().map(<[u8]>::to_vec),
            req.path().map(<[u8]>::to_vec),
            req.query().map(<[u8]>::to_vec),
        )
    })
}

fn some(text: &str) -> Option<Vec<u8>> {
    Some(text.into())
}

#[test]
fn builds_a_request_from_each_target_form() {
    assert_eq!(head(target("GET", "/a?b")), (None, some("/a"), some("b")));
    assert_eq!(head(target("GET", "/a?")), (None, some("/a"), None));
    assert_eq!(
        head(target("GET", "https://a")),
        (some("a"), some("/"), None)
    );
    assert_eq!(
        head(target("OPTIONS", "http://a")),
        (some("a"), some("*"), None)
    );
    assert_eq!(
        head(target("OPTIONS", "http://a?")),
        (some("a"), some("/"), None)
    );
    assert_eq!(head(target("CONNECT", "a:1")), (some("a:1"), None, None));
    assert_eq!(head(target("OPTIONS", "*")), (None, some("*"), None));
}

#[test]
fn takes_the_authority_from_a_host_field_the_target_does_not_override() {
    let host = |target: &str, host: &str| MockRequest {
        target: target.into(),
        headers: fields(&[("host", host)]),
        ..Default::default()
    };
    assert_eq!(head(host("/", "a")).0, some("a"));
    assert_eq!(head(host("/", "")).0, None);
    assert_eq!(head(host("http://a", "b")).0, some("a"));
    assert_eq!(observe(host("/", "a"), |req| req.headers().count()), 0);
}

#[test]
#[should_panic(expected = "invalid target")]
fn rejects_userinfo_in_the_target() {
    head(target("GET", "http://u@a"));
}

#[test]
#[should_panic(expected = "invalid target")]
fn rejects_an_authority_form_target_without_a_port() {
    head(target("CONNECT", "a"));
}

#[test]
#[should_panic(expected = "invalid header field, given as an option")]
fn rejects_a_content_length_field() {
    head(MockRequest {
        headers: fields(&[("content-length", "0")]),
        ..Default::default()
    });
}

#[test]
fn joins_the_cookie_fields_of_an_http2_request() {
    let cookies = |http_version| MockRequest {
        http_version: Some(http_version),
        headers: fields(&[("cookie", "a"), ("b", "1"), ("cookie", "c")]),
        ..Default::default()
    };
    let headers = |request| {
        observe(request, |req| {
            req.headers()
                .map(|(n, v)| (n.to_vec(), v.to_vec()))
                .collect::<Vec<_>>()
        })
    };
    let pairs = |fields: &[(&str, &str)]| {
        fields
            .iter()
            .map(|&(n, v)| (n.into(), v.into()))
            .collect::<Vec<(Vec<u8>, Vec<u8>)>>()
    };
    assert_eq!(
        headers(cookies((1, 1))),
        pairs(&[("cookie", "a"), ("b", "1"), ("cookie", "c")])
    );
    assert_eq!(
        headers(cookies((2, 0))),
        pairs(&[("b", "1"), ("cookie", "a; c")])
    );
}

#[test]
fn passes_the_rest_of_the_request() {
    let request = MockRequest {
        method: "CONNECT".into(),
        target: "https://a/b".into(),
        http_version: Some((2, 0)),
        scheme: Some(Scheme::Https),
        remote_addr: Some("[fe80::1%3]:1".parse().unwrap()),
        local_addr: Some("127.0.0.1:2".parse().unwrap()),
        protocol: Some("websocket".into()),
        content_length: Some(3),
        variables: fields(&[("tls.version", "TLSv1.3"), ("server.software", "")]),
        ..Default::default()
    };
    let observed = observe(request, |req| {
        (
            req.method().to_vec(),
            req.http_version(),
            req.scheme().unwrap(),
            req.remote_addr().map(|addr| format!("{addr:?}")),
            req.local_addr().map(|addr| format!("{addr:?}")),
            req.protocol().map(<[u8]>::to_vec),
            req.content_length(),
            req.host.variable("tls.version").unwrap(),
            req.host.variable("server.software").unwrap(),
            req.host.variable("a").unwrap(),
        )
    });
    assert_eq!(
        observed,
        (
            b"CONNECT".to_vec(),
            Some((2, 0)),
            Some(Scheme::Https),
            Some("Inet([fe80::1%3]:1)".into()),
            Some("Inet(127.0.0.1:2)".into()),
            some("websocket"),
            Some(3),
            some("TLSv1.3"),
            some(""),
            None,
        )
    );
}

#[test]
fn names_a_scheme_nsgi_cannot_represent_in_lowercase() {
    let request = MockRequest {
        scheme: Some(Scheme::Other(b"A".to_vec())),
        ..Default::default()
    };
    let observed = observe(request, |req| req.scheme().unwrap());
    assert_eq!(observed, Some(Scheme::Other(b"a".to_vec())));
}

#[test]
fn reports_no_version_scheme_peer_or_length_the_host_does_not() {
    let request = MockRequest {
        http_version: None,
        scheme: None,
        ..Default::default()
    };
    let observed = observe(request, |req| {
        (
            req.http_version(),
            req.scheme().unwrap(),
            req.remote_addr().is_none(),
            req.content_length(),
        )
    });
    assert_eq!(observed, (None, None, true, None));
}

fn count_requests(req: Request<'_>) -> Reply {
    let count = req.connection().with(|count: &mut u8| {
        *count += 1;
        *count
    });
    Response {
        body: count.to_string().into(),
        ..Default::default()
    }
    .into()
}

#[test]
fn keeps_state_for_each_connection() {
    let mock = Mock::new(count_requests);
    let bodies = [
        mock.request(MockRequest::default()).body,
        mock.request(MockRequest::default()).body,
    ];
    assert_eq!(bodies, [b"1", b"2"]);
    assert_eq!(
        Mock::new(count_requests)
            .request(MockRequest::default())
            .body,
        b"1"
    );
}

#[test]
fn reads_the_body_and_then_its_trailers() {
    let request = MockRequest {
        body: vec![b"a".to_vec(), b"b".to_vec()],
        trailers: fields(&[("c", "1")]),
        ..Default::default()
    };
    let observed = observe(request, |req| {
        let early = req.host.trailers();
        let body = block_on(req.body.read_to_end());
        (early, body, req.host.trailers(), block_on(req.body.read()))
    });
    let trailers = vec![(b"c".to_vec(), b"1".to_vec())];
    assert_eq!(
        observed,
        (
            Err(Error::TrailersIncomplete),
            Ok(b"ab".to_vec()),
            Ok(trailers),
            Ok(None)
        )
    );
}

#[test]
fn reads_a_chunk_in_host_memory() {
    let request = MockRequest {
        body: vec![b"ab".to_vec()],
        ..Default::default()
    };
    let observed = observe(request, |req| {
        [
            block_on(req.body.read_with(<[u8]>::len)),
            block_on(req.body.read_with(<[u8]>::len)),
        ]
    });
    assert_eq!(observed, [Ok(Some(2)), Ok(None)]);
}

#[test]
fn reports_the_body_error_after_the_chunks_and_on_every_later_read() {
    let request = MockRequest {
        body: vec![b"a".to_vec()],
        body_error: Some(Error::BodyTooLarge),
        ..Default::default()
    };
    let observed = observe(request, |req| {
        let chunks = [
            block_on(req.body.read()),
            block_on(req.body.read()),
            block_on(req.body.read()),
        ];
        (chunks, req.host.trailers())
    });
    assert_eq!(
        observed,
        (
            [
                Ok(Some(b"a".to_vec())),
                Err(Error::BodyTooLarge),
                Err(Error::BodyTooLarge)
            ],
            Err(Error::TrailersIncomplete)
        )
    );
}

#[test]
fn sends_interim_responses_the_host_accepts_before_the_final_one() {
    let res = respond(MockRequest::default(), |req| {
        let early_hints = Headers::from_iter([("link", "</a>"), ("content-length", "0")]);
        let accepted = req.host.inform(103, &early_hints).unwrap();
        let invalid = [
            req.host.inform(101, &Headers::default()),
            req.host
                .inform(103, &Headers::from_iter([("connection", "close")])),
        ];
        assert_eq!(
            (accepted, invalid),
            (true, [Err(Error::InformInvalid), Err(Error::InformInvalid)])
        );
        let host = req.host.clone();
        Reply::deferred(async move {
            Response {
                headers: Headers::from_iter([("a", "1")]),
                body: ResponseBody::stream(Inform(host, false)),
                ..Default::default()
            }
        })
    });
    assert_eq!(res.interim, [(103, fields(&[("link", "</a>")]))]);
    assert_eq!(
        (res.status, res.headers, res.body),
        (200, fields(&[("a", "1")]), b"Err(InformResponded)".to_vec())
    );
}

/// A body of one chunk: what an interim response sent once the final one is handed over gets.
struct Inform(nack::Host, bool);

impl BodyStream for Inform {
    fn poll_chunk(&mut self, _: &mut Context<'_>) -> Poll<Option<Result<Chunk, BoxError>>> {
        if std::mem::replace(&mut self.1, true) {
            return Poll::Ready(None);
        }
        let result = self.0.inform(103, &Headers::default());
        Poll::Ready(Some(Ok(Chunk::Owned(format!("{result:?}").into_bytes()))))
    }
}

#[test]
fn reports_a_declined_interim_response() {
    let request = MockRequest {
        decline_informs: true,
        ..Default::default()
    };
    assert_eq!(
        observe(request, |req| req.host.inform(103, &Headers::default())),
        Ok(false)
    );
}

#[test]
fn answers_500_to_a_panic_in_call_or_in_a_deferred_response() {
    let res = respond(MockRequest::default(), |_| panic!("in call"));
    assert_eq!(res.status, 500);
    let res = respond(MockRequest::default(), |_| {
        Reply::deferred(async { panic!("in a deferred response") })
    });
    assert_eq!(res.status, 500);
}

/// A body whose `has_trailers` panics.
struct PanicTrailers;

impl BodyStream for PanicTrailers {
    fn poll_chunk(&mut self, _: &mut Context<'_>) -> Poll<Option<Result<Chunk, BoxError>>> {
        Poll::Ready(None)
    }

    fn has_trailers(&self) -> bool {
        panic!("in has_trailers")
    }
}

#[test]
fn answers_500_to_a_panic_in_has_trailers() {
    let res = respond(MockRequest::default(), |_| {
        Response {
            body: ResponseBody::stream(PanicTrailers),
            ..Default::default()
        }
        .into()
    });
    assert_eq!(res.status, 500);
}

#[test]
fn resolves_a_deferred_response_that_waits_on_the_body() {
    let request = MockRequest {
        body: vec![b"a".to_vec(), b"b".to_vec()],
        ..Default::default()
    };
    let res = respond(request, |req| {
        let mut body = req.body;
        Reply::deferred(async move {
            Response {
                body: body.read_to_end().await.unwrap().into(),
                ..Default::default()
            }
        })
    });
    assert_eq!((res.status, res.body), (200, b"ab".to_vec()));
}

#[test]
fn polls_deferred_responses_at_the_same_time() {
    let both_polling = std::sync::Arc::new(std::sync::Barrier::new(2));
    let requests = [(); 2].map(|()| {
        let both_polling = both_polling.clone();
        std::thread::spawn(move || {
            respond(MockRequest::default(), move |_| {
                let both_polling = both_polling.clone();
                Reply::deferred(async move {
                    both_polling.wait();
                    Response::default()
                })
            })
            .status
        })
    });
    assert_eq!(requests.map(|request| request.join().unwrap()), [200, 200]);
}

/// The request body, sent back as it arrives, followed by trailers.
struct Echo(nack::Stream);

impl BodyStream for Echo {
    fn poll_chunk(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<Chunk, BoxError>>> {
        self.0.poll_read(cx).map(|read| {
            read.map_err(Into::into)
                .transpose()
                .map(|chunk| chunk.map(Chunk::Owned))
        })
    }

    fn has_trailers(&self) -> bool {
        true
    }

    fn trailers(&mut self) -> Result<Headers, BoxError> {
        Ok(Headers::from_iter([("a", "1")]))
    }
}

#[test]
fn streams_the_request_body_into_the_response_body() {
    let request = MockRequest {
        body: vec![b"a".to_vec(), b"b".to_vec()],
        ..Default::default()
    };
    let res = respond(request, |req| {
        Response {
            body: ResponseBody::stream(Echo(req.body)),
            ..Default::default()
        }
        .into()
    });
    assert_eq!(
        (res.body, res.trailers, res.failed),
        (b"ab".to_vec(), fields(&[("a", "1")]), false)
    );
}

#[test]
fn fails_a_response_whose_body_fails() {
    let request = MockRequest {
        body: vec![b"a".to_vec()],
        body_error: Some(Error::BodyTerminated),
        ..Default::default()
    };
    let res = respond(request, |req| {
        Response {
            body: ResponseBody::stream(Echo(req.body)),
            ..Default::default()
        }
        .into()
    });
    assert_eq!(
        (res.body, res.trailers, res.failed),
        (b"a".to_vec(), vec![], true)
    );
}

#[test]
fn switches_to_a_tunnel_on_a_101_naming_a_protocol_the_request_listed() {
    let request = MockRequest {
        headers: fields(&[("upgrade", "a, B")]),
        tunnel: vec![b"c".to_vec(), b"d".to_vec()],
        ..Default::default()
    };
    let res = respond(request, |req| {
        let headers = Headers::from_iter([("upgrade", "b"), ("content-length", "2")]);
        Response {
            status: 101,
            headers,
            body: ResponseBody::stream(Echo(req.tunnel)),
        }
        .into()
    });
    assert_eq!(
        (res.status, res.headers, res.body),
        (101, fields(&[("upgrade", "b")]), b"cd".to_vec())
    );
}

#[test]
fn reports_a_tunnel_the_response_did_not_switch_to() {
    let res = respond(MockRequest::default(), |req| {
        Response {
            body: ResponseBody::stream(Echo(req.tunnel)),
            ..Default::default()
        }
        .into()
    });
    assert!(res.failed);
}

#[test]
#[should_panic(expected = "a 101 must switch to a tunnel")]
fn panics_on_a_101_that_does_not_switch() {
    respond(MockRequest::default(), |_| {
        Response {
            status: 101,
            ..Default::default()
        }
        .into()
    });
}

#[test]
fn drops_a_deferred_response_the_host_stops_wanting() {
    let (sender, receiver) = std::sync::mpsc::channel::<()>();
    let sender = std::sync::Mutex::new(Some(sender));
    let request = MockRequest {
        cancel: true,
        ..Default::default()
    };
    respond(request, move |_| {
        let sender = sender.lock().unwrap().take();
        Reply::deferred(async move {
            let _dropped_with_the_future = sender;
            std::future::pending().await
        })
    });
    assert!(receiver.recv().is_err());
}

/// A body that waits for a wakeup from another thread before each chunk.
struct Chunks(Vec<&'static [u8]>, bool);

impl BodyStream for Chunks {
    fn poll_chunk(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<Chunk, BoxError>>> {
        self.1 = !self.1;
        if self.1 {
            let waker = cx.waker().clone();
            std::thread::spawn(move || waker.wake());
            return Poll::Pending;
        }
        Poll::Ready((!self.0.is_empty()).then(|| Ok(Chunk::Borrowed(self.0.remove(0)))))
    }
}

#[test]
fn polls_a_body_again_once_it_wakes_skipping_empty_chunks() {
    let res = respond(MockRequest::default(), |_| {
        Response {
            body: ResponseBody::stream(Chunks(vec![b"a", b"", b"b"], false)),
            ..Default::default()
        }
        .into()
    });
    assert_eq!((res.body, res.failed), (b"ab".to_vec(), false));
}

#[test]
fn keeps_handles_from_calling_the_host_once_it_has_finished() {
    let kept = std::sync::Arc::new(std::sync::Mutex::new(None));
    let slot = kept.clone();
    let request = MockRequest {
        body: vec![b"a".to_vec()],
        ..Default::default()
    };
    respond(request, move |req| {
        *slot.lock().unwrap() = Some((req.body, req.host));
        Response::default().into()
    });
    let (mut body, host) = kept.lock().unwrap().take().unwrap();
    assert_eq!(block_on(body.read()), Err(Error::Finished));
    assert_eq!(host.variable("a"), Err(Error::Finished));
}
