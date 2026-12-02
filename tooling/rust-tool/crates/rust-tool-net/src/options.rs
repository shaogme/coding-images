use std::time::Duration;

use crate::NetError;

const DEFAULT_USER_AGENT: &str = "rust-tool/0.1.0";
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_RETRY_ATTEMPTS: usize = 3;
const DEFAULT_RETRY_DELAY: Duration = Duration::from_millis(200);
const DEFAULT_MAX_RETRY_DELAY: Duration = Duration::from_secs(5);
const DEFAULT_RESPONSE_LIMIT: usize = 1_048_576;
const DEFAULT_ERROR_BODY_LIMIT: usize = 16_384;
const DEFAULT_DOWNLOAD_LIMIT: u64 = 8 * 1024 * 1024 * 1024;
const DEFAULT_MAX_CONCURRENT_REQUESTS: usize = 10;
const MAX_RETRY_ATTEMPTS: usize = 10;
const MAX_RETRY_DELAY: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetryPolicy {
    max_attempts: usize,
    base_delay: Duration,
    max_delay: Duration,
}

impl RetryPolicy {
    pub fn new(max_attempts: usize, base_delay: Duration, max_delay: Duration) -> Self {
        Self {
            max_attempts,
            base_delay,
            max_delay,
        }
    }

    pub fn max_attempts(&self) -> usize {
        self.max_attempts
    }

    pub fn delay_before_attempt(&self, attempt: usize) -> Duration {
        let exponent = attempt.saturating_sub(1).min(31) as u32;
        self.base_delay
            .saturating_mul(2u32.saturating_pow(exponent))
            .min(self.max_delay)
    }

    fn validate(&self) -> Result<(), NetError> {
        if !(1..=MAX_RETRY_ATTEMPTS).contains(&self.max_attempts) {
            return Err(NetError::InvalidOptions {
                reason: format!("retry attempts must be between 1 and {MAX_RETRY_ATTEMPTS}"),
            });
        }
        if self.max_delay > MAX_RETRY_DELAY || self.base_delay > self.max_delay {
            return Err(NetError::InvalidOptions {
                reason: "retry delays must be ordered and no greater than 30 seconds".to_owned(),
            });
        }
        Ok(())
    }
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self::new(
            DEFAULT_RETRY_ATTEMPTS,
            DEFAULT_RETRY_DELAY,
            DEFAULT_MAX_RETRY_DELAY,
        )
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HttpOptions {
    user_agent: String,
    request_timeout: Duration,
    retry_policy: RetryPolicy,
    max_response_bytes: usize,
    max_error_body_bytes: usize,
    max_download_bytes: u64,
    max_concurrent_requests: usize,
}

impl HttpOptions {
    pub fn with_user_agent(mut self, user_agent: impl Into<String>) -> Self {
        self.user_agent = user_agent.into();
        self
    }

    pub fn with_request_timeout(mut self, request_timeout: Duration) -> Self {
        self.request_timeout = request_timeout;
        self
    }

    pub fn with_retry_policy(mut self, retry_policy: RetryPolicy) -> Self {
        self.retry_policy = retry_policy;
        self
    }

    pub fn with_max_response_bytes(mut self, max_response_bytes: usize) -> Self {
        self.max_response_bytes = max_response_bytes;
        self
    }

    pub fn with_max_error_body_bytes(mut self, max_error_body_bytes: usize) -> Self {
        self.max_error_body_bytes = max_error_body_bytes;
        self
    }

    pub fn with_max_download_bytes(mut self, max_download_bytes: u64) -> Self {
        self.max_download_bytes = max_download_bytes;
        self
    }

    pub fn with_max_concurrent_requests(mut self, max_concurrent_requests: usize) -> Self {
        self.max_concurrent_requests = max_concurrent_requests;
        self
    }

    pub fn user_agent(&self) -> &str {
        &self.user_agent
    }

    pub fn request_timeout(&self) -> Duration {
        self.request_timeout
    }

    pub fn retry_policy(&self) -> &RetryPolicy {
        &self.retry_policy
    }

    pub fn max_response_bytes(&self) -> usize {
        self.max_response_bytes
    }

    pub fn max_error_body_bytes(&self) -> usize {
        self.max_error_body_bytes
    }

    pub fn max_download_bytes(&self) -> u64 {
        self.max_download_bytes
    }

    pub fn max_concurrent_requests(&self) -> usize {
        self.max_concurrent_requests
    }

    pub(crate) fn validate(&self) -> Result<(), NetError> {
        if self.user_agent.trim().is_empty() {
            return Err(NetError::InvalidOptions {
                reason: "user-agent cannot be empty".to_owned(),
            });
        }
        if self.request_timeout.is_zero() {
            return Err(NetError::InvalidOptions {
                reason: "request timeout must be greater than zero".to_owned(),
            });
        }
        if self.max_response_bytes == 0
            || self.max_error_body_bytes == 0
            || self.max_download_bytes == 0
        {
            return Err(NetError::InvalidOptions {
                reason: "response, error body, and download limits must be greater than zero"
                    .to_owned(),
            });
        }
        if self.max_concurrent_requests == 0 {
            return Err(NetError::InvalidOptions {
                reason: "maximum concurrent requests must be greater than zero".to_owned(),
            });
        }
        self.retry_policy.validate()
    }
}

impl Default for HttpOptions {
    fn default() -> Self {
        Self {
            user_agent: DEFAULT_USER_AGENT.to_owned(),
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            retry_policy: RetryPolicy::default(),
            max_response_bytes: DEFAULT_RESPONSE_LIMIT,
            max_error_body_bytes: DEFAULT_ERROR_BODY_LIMIT,
            max_download_bytes: DEFAULT_DOWNLOAD_LIMIT,
            max_concurrent_requests: DEFAULT_MAX_CONCURRENT_REQUESTS,
        }
    }
}
