use std::num::NonZeroU64;
use std::time::{Duration, UNIX_EPOCH};

use nack::{Cookie, Headers, InvalidCookie, Response, SameSite};

/// Seconds from the epoch to 1900-01-01T00:00:00Z and to 9999-01-01T00:00:00Z.
const YEAR_1900: u64 = 2_208_988_800;
const YEAR_9999: u64 = 253_370_764_800;

#[test]
fn rejects_a_cookie_outside_the_rfc6265bis_grammar() {
    let mut res = Response::default();
    let before_1900 = UNIX_EPOCH - Duration::from_secs(YEAR_1900 + 1);
    let after_9999 = UNIX_EPOCH + Duration::from_secs(YEAR_9999 + 365 * 86_400);
    let cases = [
        ("", "1", Cookie::default(), "name"),
        ("a=a", "1", Cookie::default(), "name"),
        ("a", "1;", Cookie::default(), "value"),
        ("a", "\"1", Cookie::default(), "value"),
        (
            "a",
            "1",
            Cookie {
                expires: Some(before_1900),
                ..Default::default()
            },
            "expires",
        ),
        (
            "a",
            "1",
            Cookie {
                expires: Some(after_9999),
                ..Default::default()
            },
            "expires",
        ),
        (
            "a",
            "1",
            Cookie {
                domain: Some(".b"),
                ..Default::default()
            },
            "domain",
        ),
        (
            "a",
            "1",
            Cookie {
                domain: Some("-b"),
                ..Default::default()
            },
            "domain",
        ),
        (
            "a",
            "1",
            Cookie {
                domain: Some("b-"),
                ..Default::default()
            },
            "domain",
        ),
        (
            "a",
            "1",
            Cookie {
                domain: Some(&"b".repeat(64)),
                ..Default::default()
            },
            "domain",
        ),
        (
            "a",
            "1",
            Cookie {
                path: Some(";"),
                ..Default::default()
            },
            "path",
        ),
        (
            "a",
            "1",
            Cookie {
                path: Some("é"),
                ..Default::default()
            },
            "path",
        ),
    ];
    for (name, value, cookie, part) in cases {
        assert_eq!(
            res.set_cookie(name, value, &cookie),
            Err(InvalidCookie(part)),
            "{name} {value} {cookie:?}"
        );
    }
    assert!(res.headers.is_empty());
}

#[test]
fn sets_cookies() {
    let mut res = Response::default();
    let domain = "b".repeat(63);
    res.set_cookie("a", "\"1\"", &Cookie::default()).unwrap();
    let all = Cookie {
        expires: Some(UNIX_EPOCH - Duration::from_secs(YEAR_1900)),
        max_age: NonZeroU64::new(1),
        domain: Some("0-a.b"),
        path: Some("a b"),
        secure: true,
        http_only: true,
        same_site: Some(SameSite::Lax),
    };
    res.set_cookie("b", "", &all).unwrap();
    res.set_cookie(
        "c",
        "",
        &Cookie {
            expires: Some(UNIX_EPOCH + Duration::from_secs(YEAR_9999)),
            domain: Some(&domain),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        res.headers.get_all("set-cookie").collect::<Vec<_>>(),
        [
            "a=\"1\"",
            "b=; expires=Mon, 01 Jan 1900 00:00:00 GMT; max-age=1; domain=0-a.b; path=a b; secure; httponly; samesite=Lax",
            &format!("c=; expires=Fri, 01 Jan 9999 00:00:00 GMT; domain={domain}"),
        ]
    );
}

#[test]
fn replaces_a_cookie_of_the_same_name_keeping_the_other_fields_in_order() {
    let fields = [
        ("set-cookie", "a=1"),
        ("set-cookie", "a =2"),
        ("set-cookie", "a\t=3"),
        ("set-cookie", "ab=4"),
        ("set-cookie", "a b=5"),
        ("b", "a=6"),
    ];
    let mut res = Response {
        headers: Headers::from_iter(fields),
        ..Default::default()
    };
    res.set_cookie("a", "7", &Cookie::default()).unwrap();
    let expected = [
        ("set-cookie", "ab=4"),
        ("set-cookie", "a b=5"),
        ("b", "a=6"),
        ("set-cookie", "a=7"),
    ];
    assert_eq!(res.headers, Headers::from_iter(expected));
}

#[test]
fn deletes_a_cookie_with_an_expiry_at_the_epoch() {
    let mut res = Response::default();
    res.delete_cookie(
        "a",
        &Cookie {
            max_age: NonZeroU64::new(1),
            path: Some("b"),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        res.headers,
        Headers::from_iter([(
            "set-cookie",
            "a=; expires=Thu, 01 Jan 1970 00:00:00 GMT; path=b"
        )])
    );
}
