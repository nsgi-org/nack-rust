use crate::{App, Reply, Request, ResponseBody};

/// Drops the body of a response to HEAD, unless it switches to a tunnel.
pub struct Head<A>(pub A);

impl<A: App> App for Head<A> {
    fn call(&self, req: Request<'_>) -> Reply {
        if req.method() != b"HEAD" {
            return self.0.call(req);
        }
        self.0.call(req).map(|mut res| {
            if res.status != 101 {
                res.body = ResponseBody::default();
            }
            res
        })
    }
}
