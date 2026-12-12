use nack::spec::*;

#[test]
fn tells_message_text() {
    assert!(is_message_text(b"") && is_message_text(b"a b"));
    for text in [&b"\0"[..], b"\n", b"\r", b" a", b"a\t"] {
        assert!(!is_message_text(text), "{text:?}");
    }
}

#[test]
fn tells_field_names_and_tokens() {
    assert!(is_token(b"GET") && !is_field_name(b"Get") && is_field_name(b"!#$%&'*+-.^_`|~09az"));
    assert!(!is_token(b"") && !is_token(b"a b") && !is_token(b"a:"));
}

#[test]
fn tells_the_switches_to_a_tunnel() {
    let protocols = |list: &[&str]| {
        list.iter()
            .map(|p| p.as_bytes().to_vec())
            .collect::<Vec<_>>()
    };
    let request = protocols(&["a", "b"]);
    assert!(switches_to_tunnel(
        101,
        &protocols(&["a"]),
        b"GET",
        Some((1, 1)),
        &request
    ));
    assert!(!switches_to_tunnel(
        101,
        &protocols(&["c"]),
        b"GET",
        Some((1, 1)),
        &request
    ));
    assert!(!switches_to_tunnel(
        101,
        &protocols(&[]),
        b"GET",
        Some((1, 1)),
        &request
    ));
    assert!(!switches_to_tunnel(
        101,
        &protocols(&["a"]),
        b"GET",
        Some((2, 0)),
        &request
    ));
    assert!(switches_to_tunnel(299, &[], b"CONNECT", Some((2, 0)), &[]));
    assert!(!switches_to_tunnel(300, &[], b"CONNECT", Some((2, 0)), &[]));
    assert_eq!(
        upgrade_protocols([(&b"upgrade"[..], &b"A, b "[..]), (b"x", b"c")]),
        protocols(&["a", "b"])
    );
}
