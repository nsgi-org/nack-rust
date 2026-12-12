use std::fmt;

/// A failure the host reports, named after the NSGI status reporting it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// `NSGI_REQUEST_BODY_ERROR_TERMINATED`
    BodyTerminated,
    /// `NSGI_REQUEST_BODY_ERROR_MALFORMED`
    BodyMalformed,
    /// `NSGI_REQUEST_BODY_ERROR_TOO_LARGE`
    BodyTooLarge,
    /// `NSGI_REQUEST_BODY_ERROR_TIMEOUT`
    BodyTimeout,
    /// `NSGI_REQUEST_TRAILERS_ERROR_INCOMPLETE`
    TrailersIncomplete,
    /// `NSGI_INFORM_ERROR_INVALID`
    InformInvalid,
    /// `NSGI_INFORM_ERROR_RESPONDED`
    InformResponded,
    /// `NSGI_TUNNEL_ERROR_NOT_SWITCHED`
    TunnelNotSwitched,
    /// `NSGI_TUNNEL_ERROR_TERMINATED`
    TunnelTerminated,
    /// `NSGI_TUNNEL_ERROR_TIMEOUT`
    TunnelTimeout,
    /// `NSGI_VAR_ERROR`, or a variable the host must report but does not recognize.
    Variable,
    /// A status NSGI reserves.
    Reserved(i32),
    /// A call made once the host has finished with the response, which never reaches the host.
    Finished,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Reserved(status) => write!(f, "reserved NSGI status {status}"),
            Error::Finished => f.write_str("the host has finished with the response"),
            error => fmt::Debug::fmt(error, f),
        }
    }
}

impl std::error::Error for Error {}
