use crate::spec::{carries_no_content, omits_content_length};
use crate::{App, Reply, Request, ResponseBody};

/// Declares the length of a full body that declares none, where the response may carry one.
pub struct ContentLength<A>(pub A);

impl<A: App> App for ContentLength<A> {
    fn call(&self, req: Request<'_>) -> Reply {
        let method = req.method().to_vec();
        self.0.call(req).map(move |mut res| {
            if let ResponseBody::Full(content) = &res.body
                && !omits_content_length(res.status, &method)
                && !carries_no_content(res.status, &method)
                && res.headers.get("content-length").is_none()
            {
                let len = content.len().to_string();
                res.headers.add("content-length", len);
            }
            res
        })
    }
}
