//! Errors of the gateway, mirroring `ApiError` in `src/security.ts` of the TypeScript service.
//!
//! An [`ApiError`] becomes `{"error":{"code","message","request_id"}}` with its status and extra
//! headers. Anything else ([`Error::Internal`]) is logged with the request id and answered with
//! `500 internal_error`, as the TypeScript `errorResponse` did.

use std::fmt;

/// A deliberate API error: status, stable code, human message and optional response headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    pub status: u16,
    pub code: String,
    pub message: String,
    pub headers: Vec<(String, String)>,
}

impl ApiError {
    pub fn new(status: u16, code: impl Into<String>, message: impl Into<String>) -> Self {
        ApiError {
            status,
            code: code.into(),
            message: message.into(),
            headers: Vec::new(),
        }
    }

    pub fn with_headers(mut self, headers: Vec<(String, String)>) -> Self {
        self.headers = headers;
        self
    }
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}: {}", self.status, self.code, self.message)
    }
}

/// Every failure a route can produce.
#[derive(Debug)]
pub enum Error {
    /// A deliberate API error (TypeScript `ApiError`).
    Api(ApiError),
    /// No product identity is linked to the account (TypeScript `ProductIdentityNotLinkedError`).
    ProductNotLinked(&'static str),
    /// An unexpected failure (TypeScript: any other thrown error).
    Internal(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn internal(message: impl Into<String>) -> Self {
        Error::Internal(message.into())
    }

    /// The HTTP status the TypeScript code recorded for this error in usage logs
    /// (`error instanceof ApiError ? error.status : fallback`).
    pub fn status_or(&self, fallback: u16) -> u16 {
        match self {
            Error::Api(e) => e.status,
            _ => fallback,
        }
    }
}

impl From<ApiError> for Error {
    fn from(e: ApiError) -> Self {
        Error::Api(e)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Api(e) => e.fmt(f),
            Error::ProductNotLinked(product) => write!(f, "No {product} product identity is linked to this account."),
            Error::Internal(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for Error {}
