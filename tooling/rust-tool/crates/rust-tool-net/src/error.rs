use std::{io::Error as IoError, time::Duration};

use thiserror::Error;

#[derive(Clone, Debug, Eq, Error, PartialEq)]
#[error("{message}")]
pub struct TransportError {
    message: String,
    retryable: bool,
}

impl TransportError {
    pub fn retryable(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retryable: true,
        }
    }

    pub fn permanent(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retryable: false,
        }
    }

    pub fn is_retryable(&self) -> bool {
        self.retryable
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

#[derive(Debug, Error)]
pub enum NetError {
    #[error("invalid HTTP URL `{url}`: {reason}")]
    InvalidUrl { url: String, reason: String },
    #[error("invalid HTTP options: {reason}")]
    InvalidOptions { reason: String },
    #[error("failed to build HTTP client: {reason}")]
    ClientBuild { reason: String },
    #[error("HTTP request to `{url}` timed out after {timeout:?} on attempt {attempts}")]
    Timeout {
        url: String,
        timeout: Duration,
        attempts: usize,
    },
    #[error("HTTP request to `{url}` returned status {status} after {attempts} attempts: {body}")]
    HttpStatus {
        url: String,
        status: u16,
        attempts: usize,
        body: String,
    },
    #[error("HTTP request to `{url}` failed after {attempts} attempts: {source}")]
    RequestFailed {
        url: String,
        attempts: usize,
        #[source]
        source: TransportError,
    },
    #[error("HTTP response from `{url}` exceeds the {limit}-byte body limit")]
    ResponseTooLarge { url: String, limit: u64 },
    #[error("failed to read HTTP response body from `{url}`: {source}")]
    BodyRead {
        url: String,
        #[source]
        source: TransportError,
    },
    #[error("failed to write HTTP response body from `{url}`: {source}")]
    BodyWrite {
        url: String,
        #[source]
        source: IoError,
    },
    #[error("HTTP retry policy exhausted for `{url}` after {attempts} attempts")]
    RetryLimitReached { url: String, attempts: usize },
}
