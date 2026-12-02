use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use rust_tool_net::{
    HttpClient, HttpOptions, HttpRequest, HttpResponse, HttpTransport, NetError, RetryPolicy,
    TransportError,
};
use tokio::{
    io::{AsyncReadExt, duplex, sink},
    join,
};

struct ResponsePlan {
    status: u16,
    body: Vec<u8>,
    delay: Duration,
}

struct HttpFixture {
    url: String,
    request_count: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<String>>>,
    server: Option<JoinHandle<()>>,
}

struct RetryOnceTransport {
    requests: AtomicUsize,
}

impl HttpFixture {
    fn start(plans: Vec<ResponsePlan>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind local HTTP fixture");
        let address = listener.local_addr().expect("get fixture address");
        let request_count = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let server_request_count = Arc::clone(&request_count);
        let server_requests = Arc::clone(&requests);
        let server = thread::spawn(move || {
            for plan in plans {
                let (mut stream, _) = listener.accept().expect("accept fixture request");
                let request = read_request(&mut stream);
                server_request_count.fetch_add(1, Ordering::SeqCst);
                server_requests
                    .lock()
                    .expect("lock captured requests")
                    .push(request);
                thread::sleep(plan.delay);
                let response = format!(
                    "HTTP/1.1 {} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    plan.status,
                    plan.body.len()
                );
                let write_result = stream
                    .write_all(response.as_bytes())
                    .and_then(|_| stream.write_all(&plan.body));
                if write_result.is_err() {
                    break;
                }
            }
        });
        Self {
            url: format!("http://{address}/fixture"),
            request_count,
            requests,
            server: Some(server),
        }
    }

    fn request_count(&self) -> usize {
        self.request_count.load(Ordering::SeqCst)
    }

    fn requests(&self) -> Vec<String> {
        self.requests
            .lock()
            .expect("lock captured requests")
            .clone()
    }
}

impl Drop for HttpFixture {
    fn drop(&mut self) {
        if let Some(server) = self.server.take() {
            let _ = server.join();
        }
    }
}

#[async_trait::async_trait]
impl HttpTransport for RetryOnceTransport {
    async fn send(&self, _request: HttpRequest) -> Result<HttpResponse, TransportError> {
        if self.requests.fetch_add(1, Ordering::SeqCst) == 0 {
            return Err(TransportError::retryable("temporary request failure"));
        }
        Ok(HttpResponse::from_bytes(200, b"ok".to_vec()))
    }
}

fn response(status: u16, body: impl Into<Vec<u8>>) -> ResponsePlan {
    ResponsePlan {
        status,
        body: body.into(),
        delay: Duration::ZERO,
    }
}

fn read_request(stream: &mut TcpStream) -> String {
    let mut request = Vec::new();
    let mut buffer = [0_u8; 1024];
    loop {
        let count = stream.read(&mut buffer).expect("read fixture request");
        if count == 0 {
            break;
        }
        request.extend_from_slice(&buffer[..count]);
        if request.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
    }
    String::from_utf8_lossy(&request).into_owned()
}

fn options(max_attempts: usize) -> HttpOptions {
    HttpOptions::default().with_retry_policy(RetryPolicy::new(
        max_attempts,
        Duration::ZERO,
        Duration::ZERO,
    ))
}

#[tokio::test]
async fn reports_status_and_a_bounded_error_body() {
    let fixture = HttpFixture::start(vec![response(404, b"not found".to_vec())]);
    let client =
        HttpClient::new(options(1).with_max_error_body_bytes(4)).expect("create HTTP client");

    let error = client
        .get_bytes(&fixture.url)
        .await
        .expect_err("404 must be an error");

    assert!(matches!(
        error,
        NetError::HttpStatus {
            status: 404,
            attempts: 1,
            body,
            ..
        } if body == "not [body truncated]"
    ));
    assert_eq!(fixture.request_count(), 1);
}

#[tokio::test]
async fn retries_transient_statuses_but_stops_at_the_configured_limit() {
    let fixture = HttpFixture::start(vec![
        response(503, b"busy".to_vec()),
        response(503, b"busy".to_vec()),
    ]);
    let client = HttpClient::new(options(2)).expect("create HTTP client");

    let error = client
        .get_bytes(&fixture.url)
        .await
        .expect_err("two failed attempts should stop before the third response");

    assert!(matches!(
        error,
        NetError::HttpStatus {
            status: 503,
            attempts: 2,
            body,
            ..
        } if body == "busy"
    ));
    assert_eq!(fixture.request_count(), 2);
}

#[tokio::test]
async fn retries_retryable_request_failures() {
    let transport = Arc::new(RetryOnceTransport {
        requests: AtomicUsize::new(0),
    });
    let client =
        HttpClient::with_transport(options(2), transport.clone()).expect("create HTTP client");

    let body = client
        .get_bytes("https://example.com/artifact.tar.gz")
        .await
        .expect("a transient request failure should be retried");

    assert_eq!(body, b"ok");
    assert_eq!(transport.requests.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn retries_expired_github_asset_redirects() {
    let fixture = HttpFixture::start(vec![
        response(618, b"expired asset redirect".to_vec()),
        response(200, b"archive".to_vec()),
    ]);
    let client = HttpClient::new(options(2)).expect("create HTTP client");

    let body = client
        .get_bytes(&fixture.url)
        .await
        .expect("the refreshed asset redirect succeeds");

    assert_eq!(body, b"archive");
    assert_eq!(fixture.request_count(), 2);
}

#[tokio::test]
async fn enforces_request_timeout() {
    let fixture = HttpFixture::start(vec![ResponsePlan {
        status: 200,
        body: b"late".to_vec(),
        delay: Duration::from_millis(100),
    }]);
    let client = HttpClient::new(options(1).with_request_timeout(Duration::from_millis(20)))
        .expect("create HTTP client");

    let error = client
        .get_bytes(&fixture.url)
        .await
        .expect_err("slow response should time out");

    assert!(matches!(error, NetError::Timeout { attempts: 1, .. }));
    assert_eq!(fixture.request_count(), 1);
}

#[tokio::test]
async fn rejects_success_bodies_above_the_response_limit() {
    let fixture = HttpFixture::start(vec![response(200, b"12345".to_vec())]);
    let client =
        HttpClient::new(options(1).with_max_response_bytes(4)).expect("create HTTP client");

    let error = client
        .get_bytes(&fixture.url)
        .await
        .expect_err("oversized response should fail");

    assert!(matches!(error, NetError::ResponseTooLarge { limit: 4, .. }));
}

#[tokio::test]
async fn rejects_downloads_above_the_download_limit() {
    let fixture = HttpFixture::start(vec![response(200, b"12345".to_vec())]);
    let client =
        HttpClient::new(options(1).with_max_download_bytes(4)).expect("create HTTP client");
    let mut destination = sink();

    let error = client
        .download_to(&fixture.url, &mut destination)
        .await
        .expect_err("oversized download should fail");

    assert!(matches!(error, NetError::ResponseTooLarge { limit: 4, .. }));
}

#[tokio::test]
async fn sends_the_configured_user_agent() {
    let fixture = HttpFixture::start(vec![response(200, b"ok".to_vec())]);
    let client = HttpClient::new(options(1).with_user_agent("rust-tool-test/1"))
        .expect("create HTTP client");

    let body = client
        .get_bytes(&fixture.url)
        .await
        .expect("request succeeds");

    assert_eq!(body, b"ok");
    assert!(fixture.requests()[0].contains("user-agent: rust-tool-test/1"));
}

#[tokio::test]
async fn rejects_non_loopback_plain_http_urls() {
    let client = HttpClient::new(options(1)).expect("create HTTP client");

    let error = client
        .get_bytes("http://example.com/package.tar.gz")
        .await
        .expect_err("plain HTTP is only accepted for local fixtures");

    assert!(matches!(error, NetError::InvalidUrl { .. }));
}

#[tokio::test]
async fn streams_downloads_to_the_writer() {
    let payload = vec![b'x'; 96 * 1024];
    let fixture = HttpFixture::start(vec![response(200, payload.clone())]);
    let client = HttpClient::new(options(1)).expect("create HTTP client");
    let (mut writer, mut reader) = duplex(1024);
    let mut received = vec![0; payload.len()];

    let (download, read) = join!(
        client.download_to(&fixture.url, &mut writer),
        reader.read_exact(&mut received)
    );

    assert_eq!(download.expect("download succeeds"), payload.len() as u64);
    read.expect("read downloaded bytes");
    assert_eq!(received, payload);
}

#[test]
fn retry_delays_start_at_the_base_and_grow_to_the_cap() {
    let policy = RetryPolicy::new(4, Duration::from_millis(100), Duration::from_millis(250));

    assert_eq!(policy.delay_before_attempt(1), Duration::from_millis(100));
    assert_eq!(policy.delay_before_attempt(2), Duration::from_millis(200));
    assert_eq!(policy.delay_before_attempt(3), Duration::from_millis(250));
}
