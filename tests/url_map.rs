mod support;

use nack::mock::MockRequest;
use nack::{App, InvalidReference, Reply, Request, Response, UrlMap};
use support::respond;

/// An app answering with its name, script_name and path_info.
fn app(name: &'static str) -> impl Fn(Request<'_>) -> Reply + Send + Sync + 'static {
    move |req| {
        let body = [name.as_bytes(), req.script_name(), req.path_info()].join(&b' ');
        Response {
            body: body.into(),
            ..Default::default()
        }
        .into()
    }
}

fn get(map: UrlMap, host: Option<&str>, target: &str) -> (u16, String) {
    let headers = host
        .map(|host| vec![("host".into(), host.into())])
        .unwrap_or_default();
    let target = target.into();
    let res = respond(
        MockRequest {
            target,
            headers,
            ..Default::default()
        },
        move |req| map.call(req),
    );
    (res.status, String::from_utf8(res.body).unwrap())
}

#[test]
fn rejects_a_reference_without_a_leading_slash_or_host_or_with_a_port() {
    for reference in ["a", "///a", "//h:/", "//h:1", "//u[/"] {
        assert_eq!(
            UrlMap::default().mount(reference, app("a")).err(),
            Some(InvalidReference(reference.into()))
        );
    }
}

#[test]
fn rejects_references_naming_the_same_mount_ignoring_host_case_and_a_trailing_slash() {
    assert!(
        UrlMap::default()
            .mount("/a", app("a"))
            .unwrap()
            .mount("/a/", app("b"))
            .is_err()
    );
    assert!(
        UrlMap::default()
            .mount("//h/a", app("a"))
            .unwrap()
            .mount("//H/a", app("b"))
            .is_err()
    );
}

#[test]
fn moves_the_longest_prefix_ending_at_a_segment_boundary_to_script_name() {
    let map = || {
        UrlMap::default()
            .mount("/", app("root"))
            .unwrap()
            .mount("/a", app("a"))
            .unwrap()
            .mount("/a/b/", app("ab"))
            .unwrap()
    };
    assert_eq!(get(map(), None, "/a/b/c"), (200, "ab /a/b /c".into()));
    assert_eq!(get(map(), None, "/a/bc"), (200, "a /a /bc".into()));
    assert_eq!(get(map(), None, "/a"), (200, "a /a ".into()));
    assert_eq!(get(map(), None, "/b"), (200, "root  /b".into()));
}

#[test]
fn prefers_a_mount_for_the_host_ignoring_case_and_port_over_a_longer_prefix() {
    let map = || {
        UrlMap::default()
            .mount("/a/b", app("ab"))
            .unwrap()
            .mount("//h/a", app("h"))
            .unwrap()
    };
    assert_eq!(get(map(), Some("H:1"), "/a/b"), (200, "h /a /b".into()));
    assert_eq!(get(map(), Some("i"), "/a/b"), (200, "ab /a/b ".into()));
    assert_eq!(get(map(), None, "/a/b"), (200, "ab /a/b ".into()));
    let map = UrlMap::default().mount("//[::1]", app("h")).unwrap();
    assert_eq!(get(map, Some("[::1]:1"), "/"), (200, "h  /".into()));
}

#[test]
fn appends_to_script_name_when_nested() {
    let map = UrlMap::default()
        .mount("/a", UrlMap::default().mount("/b", app("b")).unwrap())
        .unwrap();
    assert_eq!(get(map, None, "/a/b/c"), (200, "b /a/b /c".into()));
    let map = UrlMap::default()
        .mount("/a", UrlMap::default().mount("/", app("root")).unwrap())
        .unwrap();
    assert_eq!(get(map, None, "/a"), (200, "root /a ".into()));
}

#[test]
fn answers_404_when_no_prefix_matches() {
    let res = respond(
        MockRequest {
            target: "/b".into(),
            ..Default::default()
        },
        {
            let map = UrlMap::default().mount("/a", app("a")).unwrap();
            move |req| map.call(req)
        },
    );
    assert_eq!(
        (res.status, res.headers, res.body),
        (
            404,
            support::fields(&[("content-type", "text/plain")]),
            b"Not Found".to_vec()
        )
    );
    let asterisk = MockRequest {
        method: "OPTIONS".into(),
        target: "*".into(),
        ..Default::default()
    };
    let map = UrlMap::default().mount("/", app("root")).unwrap();
    assert_eq!(respond(asterisk, move |req| map.call(req)).status, 404);
}
