mod support;

use nack::Scheme;
use nack::mock::MockRequest;
use support::{fields, observe};

fn host_and_port(scheme: Option<Scheme>, host: &str) -> (Option<Vec<u8>>, Option<u16>) {
    let request = MockRequest {
        scheme,
        headers: fields(&[("host", host)]),
        ..Default::default()
    };
    observe(request, |req| {
        (req.hostname().map(<[u8]>::to_vec), req.port())
    })
}

#[test]
fn reads_the_host_and_port_from_the_authority() {
    let http = Some(Scheme::Http);
    assert_eq!(
        host_and_port(http.clone(), "a:65535"),
        (Some(b"a".to_vec()), Some(65535))
    );
    assert_eq!(
        host_and_port(http.clone(), "a"),
        (Some(b"a".to_vec()), Some(80))
    );
    assert_eq!(host_and_port(None, "a"), (Some(b"a".to_vec()), None));
    assert_eq!(
        host_and_port(Some(Scheme::Https), "a:"),
        (Some(b"a".to_vec()), Some(443))
    );
    assert_eq!(
        host_and_port(http.clone(), "[::1]:1"),
        (Some(b"[::1]".to_vec()), Some(1))
    );
    assert_eq!(
        host_and_port(http.clone(), "[::1]"),
        (Some(b"[::1]".to_vec()), Some(80))
    );
    assert_eq!(host_and_port(http.clone(), "a:65536"), (None, None));
    assert_eq!(host_and_port(http.clone(), ""), (None, None));
}

#[test]
fn reads_the_media_type() {
    let request = |content_type: &[(&str, &str)]| MockRequest {
        headers: fields(content_type),
        ..Default::default()
    };
    assert_eq!(
        observe(
            request(&[("content-type", "Text/HTML ; charset=utf-8")]),
            |req| req.media_type()
        ),
        Some("text/html".into())
    );
    assert_eq!(observe(request(&[]), |req| req.media_type()), None);
}

#[test]
fn reads_cookies_as_sent_the_first_of_a_name_winning() {
    let request = MockRequest {
        headers: fields(&[("cookie", "a=1; b=+%20=;;c=3; a=2; d")]),
        ..Default::default()
    };
    let cookies = observe(request, |req| {
        [&b"a"[..], b"b", b"c", b"", b"e"].map(|name| req.cookie(name).map(<[u8]>::to_vec))
    });
    assert_eq!(
        cookies,
        [
            Some(b"1".to_vec()),
            Some(b"+%20=".to_vec()),
            Some(b"3".to_vec()),
            Some(b"d".to_vec()),
            None
        ]
    );
}

#[test]
fn starts_with_the_whole_path_in_path_info() {
    let request = MockRequest {
        target: "/a/b".into(),
        ..Default::default()
    };
    assert_eq!(
        observe(request, |req| (
            req.script_name().to_vec(),
            req.path_info().to_vec()
        )),
        (b"".to_vec(), b"/a/b".to_vec())
    );
    let request = MockRequest {
        method: "CONNECT".into(),
        target: "a:1".into(),
        ..Default::default()
    };
    assert!(observe(request, |req| req.path_info().is_empty()));
}
