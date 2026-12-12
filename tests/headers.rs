use nack::Headers;

#[test]
fn gets_the_first_or_every_value_of_a_name() {
    let headers = Headers::from_iter([("a", "1"), ("b", "2"), ("a", "3")]);
    assert_eq!((headers.get("a"), headers.get("c")), (Some("1"), None));
    assert_eq!(headers.get_all("a").collect::<Vec<_>>(), ["1", "3"]);
}

#[test]
fn sets_a_value_in_place_of_the_first_field_removing_the_others() {
    let mut headers = Headers::from_iter([("a", "1"), ("b", "2"), ("a", "3")]);
    headers.set("a", "4");
    assert_eq!(headers, Headers::from_iter([("a", "4"), ("b", "2")]));
    headers.set("c", "5");
    assert_eq!(
        headers,
        Headers::from_iter([("a", "4"), ("b", "2"), ("c", "5")])
    );
}

#[test]
fn adds_and_removes_fields() {
    let mut headers = Headers::default();
    headers.add("a", "1").add("b", "2").add("a", "3");
    headers.remove("a");
    assert_eq!(headers, Headers::from_iter([("b", "2")]));
}
