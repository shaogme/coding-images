use std::{collections::BTreeMap, net::IpAddr, pin::Pin, sync::Arc};

use async_trait::async_trait;
use futures_util::{Stream, StreamExt, stream};
use reqwest::{
    Client, RequestBuilder,
    header::{HeaderName, HeaderValue, USER_AGENT},
    redirect::Policy,
};
use url::Url;

use crate::{NetError, TransportError};

pub type HttpHeaders = BTreeMap<String, String>;
pub type HttpBodyStream = Pin<Box<dyn Stream<Item = Result<Vec<u8>, TransportError>> + Send>>;

#[derive(Clone, Debug)]
pub struct HttpRequest {
    url: Url,
    user_agent: String,
    headers: HttpHeaders,
}

impl HttpRequest {
    pub fn url(&self) -> &Url {
        &self.url
    }

    pub fn user_agent(&self) -> &str {
        &self.user_agent
    }

    pub fn headers(&self) -> &HttpHeaders {
        &self.headers
    }
}

pub struct HttpResponse {
    status: u16,
    content_length: Option<u64>,
    body: HttpBodyStream,
}

impl HttpResponse {
    pub fn from_bytes(status: u16, body: impl Into<Vec<u8>>) -> Self {
        let body = body.into();
        let content_length = Some(body.len() as u64);
        let stream = stream::iter([Ok(body)]);
        Self::from_stream(status, content_length, Box::pin(stream))
    }

    pub fn from_stream(status: u16, content_length: Option<u64>, body: HttpBodyStream) -> Self {
        Self {
            status,
            content_length,
            body,
        }
    }

    pub fn status(&self) -> u16 {
        self.status
    }

    pub fn content_length(&self) -> Option<u64> {
        self.content_length
    }

    pub(crate) fn body_mut(&mut self) -> &mut HttpBodyStream {
        &mut self.body
    }

    pub(crate) fn into_body(self) -> HttpBodyStream {
        self.body
    }
}

#[async_trait]
pub trait HttpTransport: Send + Sync {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, TransportError>;
}

pub(crate) struct ReqwestTransport {
    client: Client,
}

impl ReqwestTransport {
    pub(crate) fn allows_url(url: &Url) -> bool {
        if url.scheme() == "https" {
            return url.host_str().is_some();
        }
        url.scheme() == "http" && is_loopback_url(url)
    }

    pub(crate) fn create() -> Result<Arc<dyn HttpTransport>, NetError> {
        let client = Client::builder()
            .redirect(Policy::custom(|attempt| {
                if attempt.previous().len() < 10 && Self::allows_url(attempt.url()) {
                    attempt.follow()
                } else {
                    attempt.stop()
                }
            }))
            .build()
            .map_err(|error| NetError::ClientBuild {
                reason: error.to_string(),
            })?;
        Ok(Arc::new(Self { client }))
    }

    fn request_builder(&self, request: HttpRequest) -> Result<RequestBuilder, TransportError> {
        let mut builder = self
            .client
            .get(request.url)
            .header(USER_AGENT, request.user_agent);
        for (name, value) in request.headers {
            if name.eq_ignore_ascii_case("user-agent") {
                return Err(TransportError::permanent(
                    "request headers cannot override the configured user-agent",
                ));
            }
            let header_name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|error| TransportError::permanent(error.to_string()))?;
            let header_value = HeaderValue::from_str(&value)
                .map_err(|error| TransportError::permanent(error.to_string()))?;
            builder = builder.header(header_name, header_value);
        }
        Ok(builder)
    }
}

fn is_loopback_url(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    if host == "localhost" || host.ends_with(".localhost") {
        return true;
    }
    let address = host
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(host);
    address
        .parse::<IpAddr>()
        .is_ok_and(|address| address.is_loopback())
}

#[async_trait]
impl HttpTransport for ReqwestTransport {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, TransportError> {
        let request_builder = self.request_builder(request)?;
        let response = request_builder.send().await.map_err(|error| {
            if error.is_timeout() || error.is_connect() || error.is_request() {
                TransportError::retryable(error.to_string())
            } else {
                TransportError::permanent(error.to_string())
            }
        })?;
        let status = response.status().as_u16();
        let content_length = response.content_length();
        let body_stream = response.bytes_stream().map(|chunk| {
            chunk.map(|bytes| bytes.to_vec()).map_err(|error| {
                if error.is_timeout() || error.is_connect() || error.is_request() {
                    TransportError::retryable(error.to_string())
                } else {
                    TransportError::permanent(error.to_string())
                }
            })
        });
        Ok(HttpResponse::from_stream(
            status,
            content_length,
            Box::pin(body_stream),
        ))
    }
}

impl HttpRequest {
    pub(crate) fn new(url: Url, user_agent: String, headers: HttpHeaders) -> Self {
        Self {
            url,
            user_agent,
            headers,
        }
    }
}
