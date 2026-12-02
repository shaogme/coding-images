use std::{io::Error as IoError, sync::Arc};

use futures_util::StreamExt;
use tokio::{
    io::{AsyncWrite, AsyncWriteExt},
    sync::{OwnedSemaphorePermit, Semaphore},
    time::{sleep, timeout},
};
use tracing::debug;
use url::Url;

use rust_tool_model::Artifact;

use crate::{
    HttpBodyStream, HttpHeaders, HttpOptions, HttpRequest, HttpResponse, HttpTransport, NetError,
    transport::ReqwestTransport,
};

const DOWNLOAD_CHUNK_SIZE: usize = 64 * 1024;

struct AttemptResponse {
    response: HttpResponse,
    attempts: usize,
}

struct ErrorBody {
    text: String,
    truncated: bool,
    failure: Option<String>,
}

pub struct HttpClient {
    options: HttpOptions,
    transport: Arc<dyn HttpTransport>,
    concurrency: Arc<Semaphore>,
}

impl HttpClient {
    pub fn new(options: HttpOptions) -> Result<Self, NetError> {
        options.validate()?;
        let transport = ReqwestTransport::create()?;
        Ok(Self::with_validated_transport(options, transport))
    }

    pub fn with_transport(
        options: HttpOptions,
        transport: Arc<dyn HttpTransport>,
    ) -> Result<Self, NetError> {
        options.validate()?;
        Ok(Self::with_validated_transport(options, transport))
    }

    fn with_validated_transport(options: HttpOptions, transport: Arc<dyn HttpTransport>) -> Self {
        let concurrency = Arc::new(Semaphore::new(options.max_concurrent_requests()));
        Self {
            options,
            transport,
            concurrency,
        }
    }

    pub async fn get_bytes(&self, url: &str) -> Result<Vec<u8>, NetError> {
        self.get_bytes_with_headers(url, &HttpHeaders::new()).await
    }

    pub async fn get_bytes_with_headers(
        &self,
        url: &str,
        headers: &HttpHeaders,
    ) -> Result<Vec<u8>, NetError> {
        let request = self.make_request(url, headers)?;
        let request_url = request.url().to_string();
        let _permit = self.acquire_request_slot(request.url()).await?;
        let AttemptResponse {
            mut response,
            attempts,
        } = self.send_with_retries(request).await?;
        let response_url = request_url;
        let response_limit = self.options.max_response_bytes();
        let limit = usize_to_u64(response_limit);
        if response
            .content_length()
            .is_some_and(|length| length > limit)
        {
            return Err(NetError::ResponseTooLarge {
                url: response_url,
                limit,
            });
        }
        let body_future = collect_body(response.body_mut(), response_url.clone(), response_limit);
        match timeout(self.options.request_timeout(), body_future).await {
            Ok(result) => result,
            Err(_) => Err(NetError::Timeout {
                url: response_url,
                timeout: self.options.request_timeout(),
                attempts,
            }),
        }
    }

    pub async fn get_text(&self, url: &str) -> Result<String, NetError> {
        self.get_text_with_headers(url, &HttpHeaders::new()).await
    }

    pub async fn get_text_with_headers(
        &self,
        url: &str,
        headers: &HttpHeaders,
    ) -> Result<String, NetError> {
        self.get_bytes_with_headers(url, headers)
            .await
            .map(|body| String::from_utf8_lossy(&body).into_owned())
    }

    pub async fn download_to<W>(&self, url: &str, destination: &mut W) -> Result<u64, NetError>
    where
        W: AsyncWrite + Unpin + Send,
    {
        self.download_to_with_headers(url, &HttpHeaders::new(), destination)
            .await
    }

    pub async fn download_artifact_to<W>(
        &self,
        artifact: &Artifact,
        destination: &mut W,
    ) -> Result<u64, NetError>
    where
        W: AsyncWrite + Unpin + Send,
    {
        self.download_to(&artifact.url, destination).await
    }

    pub async fn download_to_with_headers<W>(
        &self,
        url: &str,
        headers: &HttpHeaders,
        destination: &mut W,
    ) -> Result<u64, NetError>
    where
        W: AsyncWrite + Unpin + Send,
    {
        let request = self.make_request(url, headers)?;
        let request_url = request.url().to_string();
        let _permit = self.acquire_request_slot(request.url()).await?;
        let AttemptResponse {
            mut response,
            attempts,
        } = self.send_with_retries(request).await?;
        let response_url = request_url;
        let limit = self.options.max_download_bytes();
        if response
            .content_length()
            .is_some_and(|content_length| content_length > limit)
        {
            return Err(NetError::ResponseTooLarge {
                url: response_url,
                limit,
            });
        }
        let write_future = write_body(
            response.body_mut(),
            response_url.clone(),
            limit,
            destination,
        );
        match timeout(self.options.request_timeout(), write_future).await {
            Ok(result) => result,
            Err(_) => Err(NetError::Timeout {
                url: response_url,
                timeout: self.options.request_timeout(),
                attempts,
            }),
        }
    }

    fn make_request(&self, input: &str, headers: &HttpHeaders) -> Result<HttpRequest, NetError> {
        let url = Url::parse(input).map_err(|error| NetError::InvalidUrl {
            url: input.to_owned(),
            reason: error.to_string(),
        })?;
        if !ReqwestTransport::allows_url(&url) {
            return Err(NetError::InvalidUrl {
                url: input.to_owned(),
                reason: "HTTPS is required except for loopback HTTP fixture URLs".to_owned(),
            });
        }
        Ok(HttpRequest::new(
            url,
            self.options.user_agent().to_owned(),
            headers.clone(),
        ))
    }

    async fn acquire_request_slot(&self, url: &Url) -> Result<OwnedSemaphorePermit, NetError> {
        match timeout(
            self.options.request_timeout(),
            self.concurrency.clone().acquire_owned(),
        )
        .await
        {
            Ok(Ok(permit)) => Ok(permit),
            Ok(Err(_)) => Err(NetError::InvalidOptions {
                reason: "HTTP request semaphore is closed".to_owned(),
            }),
            Err(_) => Err(NetError::Timeout {
                url: url.to_string(),
                timeout: self.options.request_timeout(),
                attempts: 0,
            }),
        }
    }

    async fn send_with_retries(&self, request: HttpRequest) -> Result<AttemptResponse, NetError> {
        let url = request.url().to_string();
        let retry_policy = self.options.retry_policy();
        for attempt in 1..=retry_policy.max_attempts() {
            let send = timeout(
                self.options.request_timeout(),
                self.transport.send(request.clone()),
            )
            .await;
            let response = match send {
                Err(_) => {
                    if attempt < retry_policy.max_attempts() {
                        self.pause_before_retry(attempt).await;
                        continue;
                    }
                    return Err(NetError::Timeout {
                        url,
                        timeout: self.options.request_timeout(),
                        attempts: attempt,
                    });
                }
                Ok(Err(source)) => {
                    if source.is_retryable() && attempt < retry_policy.max_attempts() {
                        debug!(attempt, "retrying transient HTTP transport failure");
                        self.pause_before_retry(attempt).await;
                        continue;
                    }
                    return Err(NetError::RequestFailed {
                        url,
                        attempts: attempt,
                        source,
                    });
                }
                Ok(Ok(response)) => response,
            };
            if (200..300).contains(&response.status()) {
                return Ok(AttemptResponse {
                    response,
                    attempts: attempt,
                });
            }

            let status = response.status();
            let body_future =
                read_error_body(response.into_body(), self.options.max_error_body_bytes());
            let error_body = match timeout(self.options.request_timeout(), body_future).await {
                Ok(body) => body,
                Err(_) => {
                    return Err(NetError::Timeout {
                        url,
                        timeout: self.options.request_timeout(),
                        attempts: attempt,
                    });
                }
            };
            if is_retryable_status(status) && attempt < retry_policy.max_attempts() {
                debug!(attempt, status, "retrying transient HTTP status");
                self.pause_before_retry(attempt).await;
                continue;
            }
            return Err(NetError::HttpStatus {
                url,
                status,
                attempts: attempt,
                body: error_body.display_text(),
            });
        }
        Err(NetError::RetryLimitReached {
            url,
            attempts: retry_policy.max_attempts(),
        })
    }

    async fn pause_before_retry(&self, failed_attempt: usize) {
        sleep(
            self.options
                .retry_policy()
                .delay_before_attempt(failed_attempt),
        )
        .await;
    }
}

impl ErrorBody {
    fn display_text(&self) -> String {
        let mut text = self.text.clone();
        if self.truncated {
            text.push_str(" [body truncated]");
        }
        if let Some(failure) = &self.failure {
            text.push_str(" [body read failed: ");
            text.push_str(failure);
            text.push(']');
        }
        text
    }
}

async fn collect_body(
    body: &mut HttpBodyStream,
    url: String,
    limit: usize,
) -> Result<Vec<u8>, NetError> {
    let mut bytes = Vec::new();
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(|source| NetError::BodyRead {
            url: url.clone(),
            source,
        })?;
        if bytes.len().saturating_add(chunk.len()) > limit {
            return Err(NetError::ResponseTooLarge {
                url,
                limit: usize_to_u64(limit),
            });
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn write_body<W>(
    body: &mut HttpBodyStream,
    url: String,
    limit: u64,
    destination: &mut W,
) -> Result<u64, NetError>
where
    W: AsyncWrite + Unpin,
{
    let mut total = 0_u64;
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(|source| NetError::BodyRead {
            url: url.clone(),
            source,
        })?;
        let chunk_len = u64::try_from(chunk.len()).unwrap_or(u64::MAX);
        if total.saturating_add(chunk_len) > limit {
            return Err(NetError::ResponseTooLarge { url, limit });
        }
        for segment in chunk.chunks(DOWNLOAD_CHUNK_SIZE) {
            destination
                .write_all(segment)
                .await
                .map_err(|source: IoError| NetError::BodyWrite {
                    url: url.clone(),
                    source,
                })?;
        }
        total += chunk_len;
    }
    Ok(total)
}

async fn read_error_body(mut body: HttpBodyStream, limit: usize) -> ErrorBody {
    let mut bytes = Vec::with_capacity(limit.min(DOWNLOAD_CHUNK_SIZE));
    let mut truncated = false;
    let mut failure = None;
    while let Some(chunk) = body.next().await {
        match chunk {
            Ok(chunk) => {
                let remaining = limit.saturating_sub(bytes.len());
                let take = chunk.len().min(remaining);
                bytes.extend_from_slice(&chunk[..take]);
                if take < chunk.len() {
                    truncated = true;
                    break;
                }
            }
            Err(error) => {
                failure = Some(error.to_string());
                break;
            }
        }
    }
    ErrorBody {
        text: String::from_utf8_lossy(&bytes).trim().to_owned(),
        truncated,
        failure,
    }
}

fn is_retryable_status(status: u16) -> bool {
    matches!(status, 408 | 425 | 429 | 500..=599 | 618)
}

fn usize_to_u64(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}
