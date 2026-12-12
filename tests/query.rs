use nack::query::{build, parse};

fn parsed(query: &[u8]) -> Vec<(String, String)> {
    parse(query)
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect()
}

fn pairs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|&(name, value)| (name.into(), value.into()))
        .collect()
}

#[test]
fn parses_a_query_per_whatwg() {
    assert_eq!(
        parsed(b"a=1&b=2&a=3"),
        pairs(&[("a", "1"), ("b", "2"), ("a", "3")])
    );
    assert_eq!(parsed(b"&"), pairs(&[]));
    assert_eq!(parsed(b"a;b"), pairs(&[("a;b", "")]));
    assert_eq!(parsed(b"a=="), pairs(&[("a", "=")]));
    assert_eq!(parsed(b"+=%20&%zz=%4"), pairs(&[(" ", " "), ("%zz", "%4")]));
    assert_eq!(parsed(b"\xff=%ff"), pairs(&[("\u{FFFD}", "\u{FFFD}")]));
}

#[test]
fn builds_a_query_per_whatwg() {
    assert_eq!(build([("a", "1"), ("b", ""), ("a", "3")]), "a=1&b=&a=3");
    assert_eq!(build([("é", " "), ("*", "~")]), "%C3%A9=+&*=%7E");
}
