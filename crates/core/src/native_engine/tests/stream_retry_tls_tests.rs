//! Local TLS evidence: alerts during the handshake and after the HTTP request.
//! No external endpoint or credentials.
use super::*;
use crate::native_engine::{provider_manager::ResolvedProvider, request_options::RequestOptions};
use crate::performance::{ErrorClass, RequestStage};
use rustls::{pki_types::PrivatePkcs8KeyDer, ServerConfig, ServerConnection};
use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
};

const CERT: &[u8] = include_bytes!("../../../tests/fixtures/tls/localhost.der");
const EXPIRED_CERT: &[u8] = include_bytes!("../../../tests/fixtures/tls/expired.der");
const KEY: &[u8] = include_bytes!("../../../tests/fixtures/tls/localhost-key.der");
const CONTENT: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"once\"}}]}\n\n";

struct TlsFixture {
    url: String,
    accepted: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    release_alert: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl TlsFixture {
    fn new(failures: usize, partial: bool, tls12: bool) -> Self {
        Self::with_certificate(failures, partial, tls12, CERT)
    }
    fn with_certificate(failures: usize, partial: bool, tls12: bool, cert: &[u8]) -> Self {
        Self::with_handshake_alert(failures, partial, tls12, cert, None)
    }
    fn with_handshake_alert(
        failures: usize,
        partial: bool,
        tls12: bool,
        cert: &[u8],
        handshake_alert: Option<rustls::AlertDescription>,
    ) -> Self {
        let versions = if tls12 {
            vec![&rustls::version::TLS12]
        } else {
            vec![&rustls::version::TLS13]
        };
        let config =
            ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_protocol_versions(&versions)
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(
                    vec![cert.to_vec().into()],
                    PrivatePkcs8KeyDer::from(KEY.to_vec()).into(),
                )
                .unwrap();
        let config = Arc::new(config);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!(
            "https://localhost:{}",
            listener.local_addr().unwrap().port()
        );
        let accepted = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let release_alert = Arc::new(AtomicBool::new(false));
        let alert_gate = release_alert.clone();
        let (count, captured, stopping) = (accepted.clone(), requests.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            // Keep failed sockets open: a retry must establish a different TLS
            // connection even when the peer has not closed the old TCP socket.
            let mut failed_sockets = Vec::new();
            while !stopping.load(Ordering::SeqCst) {
                let (mut socket, peer) = match listener.accept() {
                    Ok(value) => value,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(2));
                        continue;
                    }
                    Err(e) => panic!("accept: {e}"),
                };
                let number = count.fetch_add(1, Ordering::SeqCst) + 1;
                // On macOS an accepted socket inherits the listener's
                // non-blocking mode; reads below must wait for the client.
                socket.set_nonblocking(false).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                socket
                    .set_write_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                if let Some(alert) = handshake_alert.filter(|_| number <= failures) {
                    // A real plaintext TLS alert is valid before ServerHello,
                    // for both TLS 1.2 and 1.3. Consume ClientHello first so the
                    // failure is in the TLS handshake, before any HTTP bytes.
                    let mut header = [0; 5];
                    socket.read_exact(&mut header).unwrap();
                    assert_eq!(header[0], 22, "expected TLS handshake record");
                    let mut hello = vec![0; u16::from_be_bytes([header[3], header[4]]) as usize];
                    socket.read_exact(&mut hello).unwrap();
                    assert_eq!(hello[0], 1, "expected ClientHello");
                    eprintln!("{} handshake connection={number} peer={peer} alert={alert:?}; no HTTP request",
                        chrono::Utc::now().to_rfc3339());
                    socket
                        .write_all(&[21, 3, 3, 0, 2, 2, u8::from(alert)])
                        .unwrap();
                    socket.flush().unwrap();
                    failed_sockets.push(socket);
                    continue;
                }
                let mut tls = ServerConnection::new(config.clone()).unwrap();
                while tls.is_handshaking() {
                    if tls.complete_io(&mut socket).is_err() {
                        break;
                    }
                }
                if tls.is_handshaking() {
                    continue;
                }
                let mut request = Vec::new();
                let mut buffer = [0; 4096];
                loop {
                    match rustls::Stream::new(&mut tls, &mut socket).read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => request.extend_from_slice(&buffer[..n]),
                    }
                    if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&request[..end]);
                        let length = headers
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                name.eq_ignore_ascii_case("content-length")
                                    .then(|| value.trim().parse::<usize>().unwrap())
                            })
                            .unwrap_or(0);
                        if request.len() >= end + 4 + length {
                            break;
                        }
                    }
                }
                if request.is_empty() {
                    continue;
                }
                captured
                    .lock()
                    .unwrap()
                    .push(String::from_utf8(request).unwrap());
                eprintln!(
                    "{} TLS{} connection={number} peer={peer} HTTP request received",
                    chrono::Utc::now().to_rfc3339(),
                    if tls12 { "1.2" } else { "1.3" }
                );
                if number <= failures {
                    if partial {
                        let head = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 9999\r\n\r\n{CONTENT}");
                        let mut stream = rustls::Stream::new(&mut tls, &mut socket);
                        stream.write_all(head.as_bytes()).unwrap();
                        stream.flush().unwrap();
                        // Wait until the consumer has actually observed the
                        // content; wall-clock sleeps cannot prove that boundary.
                        let deadline = std::time::Instant::now() + Duration::from_secs(5);
                        while !alert_gate.load(Ordering::SeqCst) && !stopping.load(Ordering::SeqCst)
                        {
                            assert!(
                                std::time::Instant::now() < deadline,
                                "consumer never exposed content"
                            );
                            std::thread::sleep(Duration::from_millis(2));
                        }
                    }
                    // Feed an invalid encrypted application record into the
                    // established server. rustls produces the real fatal alert.
                    let mut corrupt = vec![23, 3, 3, 0, 64];
                    corrupt.extend([0u8; 64]);
                    tls.read_tls(&mut &corrupt[..]).unwrap();
                    assert!(matches!(
                        tls.process_new_packets(),
                        Err(rustls::Error::DecryptError)
                    ));
                    while tls.wants_write() {
                        tls.write_tls(&mut socket).unwrap();
                    }
                    failed_sockets.push(socket);
                } else {
                    let body = format!("{CONTENT}data: [DONE]\n\n");
                    let response = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{body}", body.len());
                    let mut stream = rustls::Stream::new(&mut tls, &mut socket);
                    stream.write_all(response.as_bytes()).unwrap();
                    stream.flush().unwrap();
                }
            }
        });
        Self {
            url,
            accepted,
            requests,
            stop,
            release_alert,
            thread: Some(thread),
        }
    }
    fn client(&self, trusted: bool) -> reqwest::Client {
        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .http1_only()
            .timeout(Duration::from_secs(5));
        if trusted {
            builder = builder.add_root_certificate(reqwest::Certificate::from_der(CERT).unwrap());
        }
        builder.build().unwrap()
    }
    fn handshake_client(&self, tls12: bool) -> reqwest::Client {
        let version = if tls12 {
            reqwest::tls::Version::TLS_1_2
        } else {
            reqwest::tls::Version::TLS_1_3
        };
        reqwest::Client::builder()
            .no_proxy()
            .http1_only()
            .min_tls_version(version)
            .max_tls_version(version)
            .timeout(Duration::from_secs(5))
            .add_root_certificate(reqwest::Certificate::from_der(CERT).unwrap())
            .build()
            .unwrap()
    }
    fn provider(&self) -> ResolvedProvider {
        ResolvedProvider {
            provider: serde_json::from_value(serde_json::json!({"id":"fixture","name":"fixture","base_url":self.url,"api_key":"fixture-only","api_format":"openai","enabled":true,"models":[]})).unwrap(),
            model: serde_json::from_value(serde_json::json!({"id":"fixture","name":"fixture","enabled":true,"supports_web_search":false})).unwrap(),
        }
    }

    async fn send(
        &self,
        request: reqwest::RequestBuilder,
        budget: &AttemptBudget,
        attempts: &AttemptCounter,
    ) -> Result<reqwest::Response> {
        let mut open = builder_opener(
            request,
            RequestOptions::default(),
            self.provider(),
            "openai",
        );
        super::send(
            &mut open,
            &RequestIdentity::new(None, false, "main"),
            budget,
            attempts,
        )
        .await
    }
}
impl Drop for TlsFixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let result = self.thread.take().unwrap().join();
        if !std::thread::panicking() {
            result.unwrap();
        }
    }
}

fn inspect(error: &reqwest::Error) -> bool {
    eprintln!(
        "reqwest request={} connect={} body={} timeout={}",
        error.is_request(),
        error.is_connect(),
        error.is_body(),
        error.is_timeout()
    );
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(error);
    let mut found = false;
    while let Some(cause) = source {
        eprintln!(
            "cause={cause:?}; hyper={} io={} rustls={}",
            cause.is::<hyper::Error>(),
            cause.is::<std::io::Error>(),
            cause.is::<rustls::Error>()
        );
        let mut inner = Some(cause);
        while let Some(value) = inner {
            if let Some(tls) = value.downcast_ref::<rustls::Error>() {
                eprintln!("typed TLS: {tls:?}");
                found |= matches!(
                    tls,
                    rustls::Error::AlertReceived(rustls::AlertDescription::BadRecordMac)
                );
            }
            inner = value
                .downcast_ref::<std::io::Error>()
                .and_then(|io| io.get_ref())
                .map(|error| error as &(dyn std::error::Error + 'static));
        }
        source = cause.source();
    }
    found
}

#[tokio::test]
async fn tls_bad_record_mac_actual_error_chain() {
    for tls12 in [false, true] {
        let fixture = TlsFixture::new(1, false, tls12);
        let error = fixture
            .client(true)
            .post(&fixture.url)
            .json(&serde_json::json!({"model":"fixture","messages":[],"stream":true}))
            .send()
            .await
            .unwrap_err();
        assert!(error.is_request());
        assert!(!error.is_connect());
        assert!(inspect(&error));
        eprintln!(
            "classification={:?}",
            crate::performance::classify(&error.into())
        );
        assert_eq!(fixture.accepted.load(Ordering::SeqCst), 1);
    }
    let fixture = TlsFixture::new(0, false, false);
    let error = fixture
        .client(false)
        .post(&fixture.url)
        .json(&serde_json::json!({"model":"fixture","messages":[],"stream":true}))
        .send()
        .await
        .unwrap_err();
    assert!(error.is_connect());
    assert!(!inspect(&error));
    eprintln!(
        "untrusted certificate classification={:?}",
        crate::performance::classify(&error.into())
    );
}

#[tokio::test]
async fn tls_bad_record_mac_retries_on_a_new_connection_and_preserves_identity() {
    for tls12 in [false, true] {
        let fixture = TlsFixture::new(1, false, tls12);
        let request = fixture
            .client(true)
            .post(&fixture.url)
            .json(&serde_json::json!({"model":"fixture","messages":[],"stream":true}));
        let budget = AttemptBudget::new(3);
        let attempts = AttemptCounter::default();
        let response = fixture.send(request, &budget, &attempts).await.unwrap();
        assert!(response.text().await.unwrap().contains("once"));
        assert_eq!(budget.used(), 2);
        assert_eq!(attempts.attempts(), Some(2));
        assert_eq!(fixture.accepted.load(Ordering::SeqCst), 2);
        let requests = fixture.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert!(requests
            .iter()
            .all(|request| request.starts_with("POST / HTTP/1.1")));
        assert_eq!(
            requests[0].split_once("\r\n\r\n").unwrap().1,
            requests[1].split_once("\r\n\r\n").unwrap().1
        );
        let header = |index: usize, name: &str| {
            requests[index]
                .lines()
                .find(|line| line.starts_with(name))
                .unwrap()
                .to_owned()
        };
        assert_eq!(header(0, "x-request-id:"), header(1, "x-request-id:"));
        assert_eq!(header(0, "x-dcl-retry-count:"), "x-dcl-retry-count: 0");
        assert_eq!(header(1, "x-dcl-retry-count:"), "x-dcl-retry-count: 1");
    }
}

#[tokio::test]
async fn tls_bad_record_mac_budget_exhaustion_reports_actual_attempts() {
    let fixture = TlsFixture::new(usize::MAX, false, false);
    let budget = AttemptBudget::new(3);
    let attempts = AttemptCounter::default();
    let error = fixture
        .send(
            fixture
                .client(true)
                .post(&fixture.url)
                .json(&serde_json::json!({"model":"fixture","messages":[],"stream":true})),
            &budget,
            &attempts,
        )
        .await
        .unwrap_err();
    let failure = crate::performance::find_failure(&error).unwrap();
    assert_eq!(failure.class(), ErrorClass::Transient);
    assert_eq!(failure.stage(), RequestStage::Send);
    assert_eq!(failure.attempts(), Some(3));
    assert_eq!(failure.retries(), Some(2));
    assert_eq!(failure.status(), None);
    assert_eq!(attempts.attempts(), Some(3));
    assert_eq!(fixture.accepted.load(Ordering::SeqCst), 3);
    assert_eq!(fixture.requests.lock().unwrap().len(), 3);
    eprintln!("exhausted: {}", failure.diagnostic());
}

#[tokio::test]
async fn tls_certificate_hostname_and_protocol_failures_are_not_retried() {
    for scenario in ["unknown-ca", "hostname", "protocol", "expired"] {
        let fixture = TlsFixture::with_certificate(
            0,
            false,
            scenario == "protocol",
            if scenario == "expired" {
                EXPIRED_CERT
            } else {
                CERT
            },
        );
        let client = if scenario == "protocol" {
            reqwest::Client::builder()
                .no_proxy()
                .add_root_certificate(reqwest::Certificate::from_der(CERT).unwrap())
                .min_tls_version(reqwest::tls::Version::TLS_1_3)
                .build()
                .unwrap()
        } else if scenario == "expired" {
            reqwest::Client::builder()
                .no_proxy()
                .add_root_certificate(reqwest::Certificate::from_der(EXPIRED_CERT).unwrap())
                .build()
                .unwrap()
        } else {
            fixture.client(scenario != "unknown-ca")
        };
        let url = if scenario == "hostname" {
            fixture.url.replace("localhost", "127.0.0.1")
        } else {
            fixture.url.clone()
        };
        let budget = AttemptBudget::new(3);
        let error = fixture
            .send(
                client
                    .post(url)
                    .json(&serde_json::json!({"model":"fixture","messages":[],"stream":true})),
                &budget,
                &AttemptCounter::default(),
            )
            .await
            .unwrap_err();
        let failure = crate::performance::find_failure(&error).unwrap();
        eprintln!("{scenario}: {}", failure.diagnostic());
        assert_eq!(failure.class(), ErrorClass::Permanent, "{scenario}");
        assert_eq!(failure.attempts(), Some(1), "{scenario}");
        assert_eq!(failure.retries(), Some(0), "{scenario}");
        assert_eq!(fixture.accepted.load(Ordering::SeqCst), 1, "{scenario}");
        assert!(fixture.requests.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn tls_bad_record_mac_after_content_is_never_replayed() {
    for tls12 in [false, true] {
        let fixture = TlsFixture::new(usize::MAX, true, tls12);
        let (mut stream, counter) = response(
            fixture
                .client(true)
                .post(&fixture.url)
                .json(&serde_json::json!({"model":"fixture","messages":[],"stream":true})),
            RequestIdentity::new(None, false, "main"),
            RequestOptions::default(),
            fixture.provider(),
            "openai",
        )
        .await
        .unwrap();
        let mut text = String::new();
        let failure = loop {
            match tokio::time::timeout(Duration::from_secs(5), stream.next())
                .await
                .unwrap()
                .unwrap()
            {
                Ok(chunk) => {
                    text.push_str(&chunk);
                    fixture.release_alert.store(true, Ordering::SeqCst);
                }
                Err(error) => break error,
            }
        };
        let failure = crate::performance::find_failure(&failure).unwrap();
        assert_eq!(text, CONTENT);
        assert_eq!(failure.stage(), RequestStage::Stream);
        assert_eq!(failure.content_started(), Some(true));
        assert_eq!(failure.attempts(), Some(1));
        assert_eq!(failure.retries(), Some(0));
        assert_eq!(failure.status(), Some(200));
        assert!(failure.cause().contains("BadRecordMac"));
        assert_eq!(counter.attempts(), Some(1));
        assert_eq!(fixture.accepted.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn tls_handshake_bad_record_mac_actual_error_chain() {
    let mut classes = Vec::new();
    for tls12 in [true, false] {
        let fixture = TlsFixture::with_handshake_alert(
            1,
            false,
            tls12,
            CERT,
            Some(rustls::AlertDescription::BadRecordMac),
        );
        let error = fixture
            .handshake_client(tls12)
            .post(&fixture.url)
            .json(&serde_json::json!({"model":"fixture","messages":[],"stream":true}))
            .send()
            .await
            .unwrap_err();
        assert!(error.is_request());
        assert!(error.is_connect());
        assert!(!error.is_body());
        assert!(!error.is_timeout());
        assert!(inspect(&error));
        let error = anyhow::Error::new(error);
        let failure = RequestFailure::from_error(&error, 1);
        assert_eq!(failure.stage(), RequestStage::Connect);
        eprintln!(
            "TLS{} handshake: {}",
            if tls12 { "1.2" } else { "1.3" },
            failure.diagnostic()
        );
        classes.push(failure.class());
        assert_eq!(fixture.accepted.load(Ordering::SeqCst), 1);
        assert!(fixture.requests.lock().unwrap().is_empty());
    }
    assert_eq!(classes, vec![ErrorClass::Transient; 2]);
}

#[tokio::test]
async fn tls_handshake_bad_record_mac_retries_on_a_new_connection() {
    for tls12 in [true, false] {
        let fixture = TlsFixture::with_handshake_alert(
            1,
            false,
            tls12,
            CERT,
            Some(rustls::AlertDescription::BadRecordMac),
        );
        let request = fixture
            .handshake_client(tls12)
            .post(&fixture.url)
            .json(&serde_json::json!({"model":"fixture","messages":[],"stream":true}));
        let budget = AttemptBudget::new(3);
        let attempts = AttemptCounter::default();
        let response = fixture.send(request, &budget, &attempts).await.unwrap();
        assert!(response.text().await.unwrap().contains("once"));
        assert_eq!(budget.used(), 2);
        assert_eq!(attempts.attempts(), Some(2));
        assert_eq!(attempts.status(), Some(200));
        assert_eq!(fixture.accepted.load(Ordering::SeqCst), 2);
        let requests = fixture.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].starts_with("POST / HTTP/1.1"));
        assert!(requests[0]
            .lines()
            .any(|line| line == "x-dcl-retry-count: 1"));
    }
}

#[tokio::test]
async fn tls_handshake_bad_record_mac_budget_exhaustion_reports_connect() {
    for tls12 in [true, false] {
        let fixture = TlsFixture::with_handshake_alert(
            usize::MAX,
            false,
            tls12,
            CERT,
            Some(rustls::AlertDescription::BadRecordMac),
        );
        let budget = AttemptBudget::new(3);
        let attempts = AttemptCounter::default();
        let error = fixture
            .send(
                fixture
                    .handshake_client(tls12)
                    .post(&fixture.url)
                    .json(&serde_json::json!({"model":"fixture","messages":[],"stream":true})),
                &budget,
                &attempts,
            )
            .await
            .unwrap_err();
        let failure = crate::performance::find_failure(&error).unwrap();
        assert_eq!(failure.stage(), RequestStage::Connect);
        assert_eq!(failure.class(), ErrorClass::Transient);
        assert_eq!(failure.status(), None);
        assert_eq!(failure.attempts(), Some(3));
        assert_eq!(failure.retries(), Some(2));
        assert_eq!(budget.used(), 3);
        assert_eq!(attempts.attempts(), Some(3));
        assert_eq!(fixture.accepted.load(Ordering::SeqCst), 3);
        assert!(fixture.requests.lock().unwrap().is_empty());
        eprintln!(
            "TLS{} handshake exhausted: {}",
            if tls12 { "1.2" } else { "1.3" },
            failure.diagnostic()
        );
    }
}

#[tokio::test]
async fn tls_other_handshake_alerts_are_permanent() {
    for alert in [
        rustls::AlertDescription::UnknownCA,
        rustls::AlertDescription::ProtocolVersion,
        rustls::AlertDescription::HandshakeFailure,
    ] {
        let fixture = TlsFixture::with_handshake_alert(usize::MAX, false, false, CERT, Some(alert));
        let budget = AttemptBudget::new(3);
        let error = fixture
            .send(
                fixture.handshake_client(false).post(&fixture.url),
                &budget,
                &AttemptCounter::default(),
            )
            .await
            .unwrap_err();
        let failure = crate::performance::find_failure(&error).unwrap();
        assert_eq!(failure.stage(), RequestStage::Connect);
        assert_eq!(failure.class(), ErrorClass::Permanent);
        assert_eq!(failure.attempts(), Some(1));
        assert_eq!(failure.retries(), Some(0));
        assert_eq!(fixture.accepted.load(Ordering::SeqCst), 1);
        assert!(fixture.requests.lock().unwrap().is_empty());
        eprintln!("{alert:?}: {}", failure.diagnostic());
    }
}
