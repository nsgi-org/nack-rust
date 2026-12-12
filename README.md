# nack-rust

Rust toolkit for [NSGI](https://github.com/nsgi-org/nsgi) applications: the application contract, the C ABI functions a host loads, middleware, path-based dispatch, and a host-free test kit.

## Application

An `App` answers each `Request` with a `Reply`: a `Response` it has now, or a future resolving to one. `nack::export!` exports it from a `cdylib` as `nsgi_open_connection`, `nsgi_handle`, `nsgi_free_response` and `nsgi_close_connection`.

```rust
use nack::{Reply, Request, Response, UrlMap, middleware::ContentLength};

fn hello(_: Request<'_>) -> Reply {
    Response {
        headers: [("content-type", "text/plain")].into_iter().collect(),
        body: "Hello".into(),
        ..Default::default()
    }
    .into()
}

fn echo(req: Request<'_>) -> Reply {
    let mut body = req.body;
    Reply::deferred(async move {
        Response { body: body.read_to_end().await.unwrap_or_default().into(), ..Default::default() }
    })
}

nack::export!(ContentLength(
    UrlMap::default().mount("/", hello).unwrap().mount("/echo", echo).unwrap()
));
```

- Borrowed request fields, such as `method`, `path` and `headers`, last for the duration of `call`. `body`, `tunnel` and `host` are owned, and stay usable until the host has finished with the response.
- A chunk read from `body` or `tunnel` is copied out of host memory, since the host lends it only until its next read or the end of the request, and a borrow can be tied to neither.
- A deferred response is polled on nack's worker threads, one per core, and dropped unresolved when the host stops wanting it. `call` itself runs on the host's thread, and waits on a stream through `nack::block_on`.
- A panic in `call`, in a deferred response or in a body never reaches the host. It becomes a 500, or a body failure once the status has been sent.
- `Request::connection` holds state shared by every request on one connection, which may be in flight at once.

## Middleware

- `ContentLength` declares the length of a full body that declares none.
- `Head` drops the body of a response to HEAD.
- `Lint` answers 500 to a response that breaks a rule NSGI states for it, and fails a streamed body that does.

## Test kit

`nack::mock::Mock` is an NSGI host of its own. It drives an `App` through the same C ABI functions a host calls, over request memory it lends as a host does:

```rust
use nack::mock::{Mock, MockRequest};

let res = Mock::new(app).request(MockRequest { target: "/echo".into(), body: vec![b"a".to_vec()], ..Default::default() });
assert_eq!(res.body, b"a");
```

## License

MIT
