#[test]
fn looks_up_an_extension_with_or_without_its_dot_ignoring_case() {
    assert_eq!(
        ["css", ".css", "CSS", ".Css"].map(nack::mime::lookup),
        [Some("text/css"); 4]
    );
    assert_eq!(nack::mime::lookup("a"), None);
}
