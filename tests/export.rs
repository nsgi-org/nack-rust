use nack::{Reply, Request, Response};

nack::export!(|_: Request<'_>| -> Reply { Response::default().into() });

#[test]
fn exports_connection_functions_that_open_and_close_a_connection() {
    let connection = nsgi_open_connection();
    assert!(!connection.is_null());
    unsafe { nsgi_close_connection(connection) };
}
