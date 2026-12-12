use std::fmt;

use crate::request::split_authority;
use crate::{App, Reply, Request, Response};

/// Dispatches a request to the app mounted at the longest prefix of its path, preferring a mount
/// for its host, and moves that prefix from [`Request::path_info`] to [`Request::script_name`].
/// It answers 404 when no mount matches.
#[derive(Default)]
pub struct UrlMap(Vec<Mount>);

struct Mount {
    host: Option<String>,
    /// The mounted path without its trailing `/`, matching at a segment boundary.
    prefix: String,
    app: Box<dyn App>,
}

/// A reference that names no mount, or one already mounted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvalidReference(pub String);

impl fmt::Display for InvalidReference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid mount reference {:?}", self.0)
    }
}

impl std::error::Error for InvalidReference {}

impl UrlMap {
    /// Mounts `app` at `reference`: a path such as `/a`, or a host and path such as `//h/a`, the
    /// host without a port.
    pub fn mount(mut self, reference: &str, app: impl App) -> Result<Self, InvalidReference> {
        let invalid = || InvalidReference(reference.into());
        let (host, path) = match reference.strip_prefix("//") {
            Some(rest) => {
                let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
                if split_authority(host.as_bytes()) != Some((host.as_bytes(), b"")) {
                    return Err(invalid());
                }
                (
                    Some(host.to_ascii_lowercase()),
                    if path.is_empty() { "/" } else { path },
                )
            }
            None if reference.starts_with('/') => (None, reference),
            None => return Err(invalid()),
        };
        let prefix = path.strip_suffix('/').unwrap_or(path).to_owned();
        if self
            .0
            .iter()
            .any(|mount| mount.host == host && mount.prefix == prefix)
        {
            return Err(invalid());
        }
        let rank = |mount: &Mount| (mount.host.is_none(), usize::MAX - mount.prefix.len());
        let mount = Mount {
            host,
            prefix,
            app: Box::new(app),
        };
        let index = self.0.partition_point(|other| rank(other) <= rank(&mount));
        self.0.insert(index, mount);
        Ok(self)
    }
}

impl App for UrlMap {
    fn call(&self, mut req: Request<'_>) -> Reply {
        let path_info = req.path_info();
        let rooted = req.script_name().starts_with(b"/") || path_info.starts_with(b"/");
        let hostname = req.hostname();
        let mount = self.0.iter().filter(|_| rooted).find(|mount| {
            path_info
                .strip_prefix(mount.prefix.as_bytes())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(b"/"))
                && mount.host.as_ref().is_none_or(|host| {
                    hostname.is_some_and(|name| name.eq_ignore_ascii_case(host.as_bytes()))
                })
        });
        let Some(mount) = mount else {
            let headers = [("content-type", "text/plain")].into_iter().collect();
            return Response {
                status: 404,
                headers,
                body: "Not Found".into(),
            }
            .into();
        };
        req.mount(mount.prefix.len());
        mount.app.call(req)
    }
}
