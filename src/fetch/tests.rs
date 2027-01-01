use super::*;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::Cursor;
use std::net::{SocketAddr, TcpListener};
use std::thread;

struct FakeHttp {
    responses: RefCell<VecDeque<Response>>,
    calls: RefCell<Vec<(Url, Option<String>)>>,
}

impl FakeHttp {
    fn new(responses: Vec<Response>) -> Self {
        Self {
            responses: RefCell::new(responses.into()),
            calls: RefCell::new(Vec::new()),
        }
    }
}

impl Http for FakeHttp {
    fn get(&self, url: &Url, auth: Option<&HeaderValue>, _: Duration) -> Result<Response, Error> {
        self.calls.borrow_mut().push((
            url.clone(),
            auth.map(|value| value.to_str().unwrap().to_owned()),
        ));
        self.responses
            .borrow_mut()
            .pop_front()
            .ok_or(Error::Transport)
    }
}

fn response(status: u16, headers: &[(&str, &str)], body: &[u8]) -> Response {
    let mut map = HeaderMap::new();
    for (name, value) in headers {
        map.append(
            ureq::http::header::HeaderName::from_bytes(name.as_bytes()).unwrap(),
            HeaderValue::from_str(value).unwrap(),
        );
    }
    Response {
        status,
        headers: map,
        body: Box::new(Cursor::new(body.to_vec())),
    }
}

fn run(
    http: &dyn Http,
    auth: Option<&str>,
    limit: u64,
    output: &mut dyn Write,
) -> Result<Receipt, Error> {
    download_via(
        http,
        &Url::parse("https://feed.example/private?token=secret").unwrap(),
        auth,
        limit,
        output,
        Instant::now() + TOTAL_TIMEOUT,
    )
}

#[test]
fn denies_unsafe_urls_before_http() {
    for value in [
        "http://feed.example/private",
        "ftp://feed.example/file",
        "file:///etc/passwd",
        "https://user:secret@feed.example/",
        "https://feed.example:8443/",
        "https://feed.example/#secret",
        "https://localhost/",
        "https://foo.localhost/",
        "https://foo.local/",
        "https://foo.internal/",
        "https://metadata/",
        "https://127.1/",
        "https://0x7f000001/",
        "https://2130706433/",
        "https://169.254.169.254/",
        "https://[::1]/",
        "https://[::ffff:127.0.0.1]/",
    ] {
        let http = FakeHttp::new(vec![]);
        let result = download_via(
            &http,
            &Url::parse(value).unwrap(),
            Some("Bearer secret"),
            100,
            &mut Vec::new(),
            Instant::now() + TOTAL_TIMEOUT,
        );
        assert_eq!(result.unwrap_err(), Error::Destination, "{value}");
        assert!(http.calls.borrow().is_empty());
    }
}

#[test]
fn rejects_unsafe_ip_ranges() {
    for value in [
        "0.0.0.0",
        "10.0.0.1",
        "100.64.0.1",
        "100.127.255.255",
        "127.255.255.255",
        "169.254.169.254",
        "168.63.129.16",
        "172.16.0.1",
        "172.31.255.255",
        "192.0.0.9",
        "192.0.2.1",
        "192.88.99.1",
        "192.168.1.1",
        "198.18.0.1",
        "198.19.255.255",
        "198.51.100.1",
        "203.0.113.1",
        "224.0.0.1",
        "239.255.255.255",
        "240.0.0.1",
        "255.255.255.255",
        "::",
        "::1",
        "::ffff:8.8.8.8",
        "64:ff9b::808:808",
        "100::1",
        "fc00::1",
        "fe80::1",
        "ff02::1",
        "2001::1",
        "2001:2::1",
        "2001:20::1",
        "2001:db8::1",
        "2002:808:808::1",
        "3fff::1",
    ] {
        assert!(!public_ip(value.parse().unwrap()), "{value}");
    }
    for value in [
        "8.8.8.8",
        "1.1.1.1",
        "100.128.0.1",
        "172.32.0.1",
        "198.20.0.1",
        "2001:4860:4860::8888",
        "2606:4700:4700::1111",
    ] {
        assert!(public_ip(value.parse().unwrap()), "{value}");
    }
}

#[test]
fn mixed_dns_results_fail_closed() {
    let mut addresses = PublicResolver.empty();
    assert!(validate_addresses(&addresses).is_err());
    addresses.push("8.8.8.8:443".parse().unwrap());
    assert!(validate_addresses(&addresses).is_ok());
    addresses.push("127.0.0.1:443".parse().unwrap());
    assert!(validate_addresses(&addresses).is_err());
}

#[test]
fn validates_authorization_before_transport() {
    for value in [
        "",
        "Bearer bad\r\nInjected: value",
        "Bearer bad\0value",
        "Bearer \u{80}",
    ] {
        let http = FakeHttp::new(vec![]);
        assert_eq!(
            run(&http, Some(value), 100, &mut Vec::new()).unwrap_err(),
            Error::Authorization
        );
        assert!(http.calls.borrow().is_empty());
    }
    let http = FakeHttp::new(vec![]);
    assert_eq!(
        run(&http, Some(&"x".repeat(8193)), 100, &mut Vec::new()).unwrap_err(),
        Error::Authorization
    );
}

#[test]
fn follows_relative_redirect_and_preserves_same_origin_auth() {
    let http = FakeHttp::new(vec![
        response(302, &[("location", "/next")], b"ignored"),
        response(
            200,
            &[
                ("content-type", "Audio/MPEG; charset=binary"),
                ("content-length", "4"),
            ],
            b"fake",
        ),
    ]);
    let mut output = Vec::new();
    let receipt = run(&http, Some("Bearer secret"), 4, &mut output).unwrap();
    assert_eq!(output, b"fake");
    assert_eq!(receipt.final_url.as_str(), "https://feed.example/next");
    assert_eq!(receipt.mime.as_deref(), Some("audio/mpeg"));
    assert_eq!(receipt.bytes, 4);
    assert!(
        http.calls
            .borrow()
            .iter()
            .all(|(_, auth)| auth.as_deref() == Some("Bearer secret"))
    );
}

#[test]
fn strips_auth_permanently_after_origin_change() {
    let http = FakeHttp::new(vec![
        response(301, &[("location", "https://cdn.example/media")], b""),
        response(307, &[("location", "https://feed.example/back")], b""),
        response(200, &[], b"ok"),
    ]);
    run(&http, Some("Bearer secret"), 2, &mut Vec::new()).unwrap();
    let calls = http.calls.borrow();
    assert_eq!(calls[0].1.as_deref(), Some("Bearer secret"));
    assert!(calls[1].1.is_none());
    assert!(calls[2].1.is_none());
}

#[test]
fn refuses_redirect_downgrade_and_private_targets_before_connect() {
    for target in [
        "http://feed.example/",
        "https://127.0.0.1/",
        "https://[::1]/",
        "https://metadata.internal/",
        "https://feed.example:444/",
        "https://secret@feed.example/",
    ] {
        let http = FakeHttp::new(vec![response(302, &[("location", target)], b"")]);
        assert_eq!(
            run(&http, None, 100, &mut Vec::new()).unwrap_err(),
            Error::Destination
        );
        assert_eq!(http.calls.borrow().len(), 1);
    }
}

#[test]
fn bounds_redirects_and_rejects_missing_or_duplicate_location() {
    let http = FakeHttp::new(
        (0..6)
            .map(|_| response(302, &[("location", "/again")], b""))
            .collect(),
    );
    assert_eq!(
        run(&http, None, 100, &mut Vec::new()).unwrap_err(),
        Error::Redirect
    );
    assert_eq!(http.calls.borrow().len(), 6);
    for headers in [vec![], vec![("location", "/a"), ("location", "/b")]] {
        let http = FakeHttp::new(vec![response(302, &headers, b"")]);
        assert!(run(&http, None, 100, &mut Vec::new()).is_err());
    }
}

#[test]
fn accepts_all_supported_redirect_statuses() {
    let http = FakeHttp::new(
        [301, 302, 303, 307, 308]
            .into_iter()
            .map(|code| response(code, &[("location", "/next")], b""))
            .chain([response(200, &[], b"x")])
            .collect(),
    );
    assert_eq!(run(&http, None, 1, &mut Vec::new()).unwrap().bytes, 1);
}

#[test]
fn refuses_non_original_and_encoded_responses_before_output() {
    for status in [204, 206, 304, 400, 401, 404, 500] {
        let http = FakeHttp::new(vec![response(status, &[], b"secret")]);
        let mut output = Vec::new();
        assert_eq!(
            run(&http, None, 100, &mut output).unwrap_err(),
            Error::Response
        );
        assert!(output.is_empty());
    }
    for headers in [
        vec![("content-range", "bytes 0-3/10")],
        vec![("content-encoding", "gzip")],
        vec![("content-length", "4"), ("content-length", "4")],
        vec![("content-length", "4, 4")],
        vec![("content-length", "-1")],
        vec![("content-length", "18446744073709551616")],
        vec![("content-length", "4"), ("transfer-encoding", "chunked")],
        vec![("transfer-encoding", "gzip, chunked")],
        vec![("content-type", "invalid")],
    ] {
        let http = FakeHttp::new(vec![response(200, &headers, b"fake")]);
        let mut output = Vec::new();
        assert_eq!(
            run(&http, None, 100, &mut output).unwrap_err(),
            Error::Response
        );
        assert!(output.is_empty());
    }
}

#[test]
fn enforces_announced_and_streamed_limits() {
    let http = FakeHttp::new(vec![response(200, &[("content-length", "5")], b"12345")]);
    let mut output = Vec::new();
    assert_eq!(run(&http, None, 4, &mut output).unwrap_err(), Error::Size);
    assert!(output.is_empty());
    for headers in [vec![], vec![("transfer-encoding", "chunked")]] {
        let http = FakeHttp::new(vec![response(200, &headers, &vec![b'x'; 70000])]);
        let mut output = Vec::new();
        assert_eq!(
            run(&http, None, 65536, &mut output).unwrap_err(),
            Error::Size
        );
        assert!(output.len() <= 65536);
    }
}

#[test]
fn checks_zero_budget_exact_eof_and_truncation() {
    for length in [None, Some("0")] {
        let headers = length
            .map(|value| vec![("content-length", value)])
            .unwrap_or_default();
        let http = FakeHttp::new(vec![response(200, &headers, b"")]);
        assert_eq!(run(&http, None, 0, &mut Vec::new()).unwrap().bytes, 0);
    }
    let http = FakeHttp::new(vec![response(200, &[], b"x")]);
    assert_eq!(
        run(&http, None, 0, &mut Vec::new()).unwrap_err(),
        Error::Size
    );
    for (length, body) in [("5", &b"1234"[..]), ("3", &b"1234"[..])] {
        let http = FakeHttp::new(vec![response(200, &[("content-length", length)], body)]);
        assert_eq!(
            run(&http, None, 10, &mut Vec::new()).unwrap_err(),
            Error::Body
        );
    }
}

#[test]
fn bounds_deadline_before_network_and_body() {
    let http = FakeHttp::new(vec![]);
    assert_eq!(
        download_via(
            &http,
            &Url::parse("https://feed.example/").unwrap(),
            None,
            10,
            &mut Vec::new(),
            Instant::now()
        )
        .unwrap_err(),
        Error::Timeout
    );
    assert!(http.calls.borrow().is_empty());
}

struct FailingWriter;
impl Write for FailingWriter {
    fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other("private path secret"))
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn redacts_output_errors_and_receipts() {
    let http = FakeHttp::new(vec![response(200, &[], b"x")]);
    let error = run(&http, Some("Bearer secret"), 10, &mut FailingWriter).unwrap_err();
    assert_eq!(error, Error::Output);
    assert!(!format!("{error:?} {error}").contains("secret"));
    let receipt = Receipt {
        final_url: Url::parse("https://feed.example/private?token=secret").unwrap(),
        mime: Some("secret".into()),
        bytes: 4,
    };
    assert!(!format!("{receipt:?}").contains("secret"));
}

#[derive(Clone, Debug)]
struct FixtureResolver(SocketAddr);
impl Resolver for FixtureResolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        _: &ureq::config::Config,
        _: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        assert_eq!(uri.host(), Some("fixture.invalid"));
        let mut addresses = self.empty();
        addresses.push(self.0);
        Ok(addresses)
    }
}

fn fixture(bytes: &'static [u8]) -> (UreqHttp<FixtureResolver>, thread::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut request = Vec::new();
        let mut byte = [0];
        while !request.ends_with(b"\r\n\r\n") {
            assert!(request.len() < 32768);
            assert_eq!(stream.read(&mut byte).unwrap(), 1);
            request.push(byte[0]);
        }
        stream.write_all(bytes).unwrap();
        String::from_utf8(request).unwrap()
    });
    (UreqHttp(FixtureResolver(address)), handle)
}

#[test]
fn real_http_pins_injected_dns_and_uses_identity_without_automatic_redirects() {
    let (http, handle) = fixture(b"HTTP/1.1 302 Found\r\nLocation: https://127.0.0.1/never\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    let mut auth = HeaderValue::from_static("Bearer fixture-secret");
    auth.set_sensitive(true);
    let result = http
        .get(
            &Url::parse("http://fixture.invalid/private").unwrap(),
            Some(&auth),
            Duration::from_secs(5),
        )
        .unwrap();
    assert_eq!(result.status, 302);
    let request = handle.join().unwrap().to_ascii_lowercase();
    assert!(request.contains("host: fixture.invalid\r\n"));
    assert!(request.contains("accept-encoding: identity\r\n"));
    assert!(request.contains("authorization: bearer fixture-secret\r\n"));
}

#[test]
fn real_http_detects_truncated_content_length() {
    let (http, handle) =
        fixture(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\nConnection: close\r\n\r\nfake");
    let mut result = http
        .get(
            &Url::parse("http://fixture.invalid/").unwrap(),
            None,
            Duration::from_secs(5),
        )
        .unwrap();
    let mut output = Vec::new();
    assert!(result.body.read_to_end(&mut output).is_err());
    handle.join().unwrap();
}

#[test]
fn real_http_decodes_chunk_framing_without_changing_content() {
    let (http, handle) = fixture(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n4\r\nfake\r\n0\r\n\r\n");
    let mut result = http
        .get(
            &Url::parse("http://fixture.invalid/").unwrap(),
            None,
            Duration::from_secs(5),
        )
        .unwrap();
    let mut output = Vec::new();
    result.body.read_to_end(&mut output).unwrap();
    assert_eq!(output, b"fake");
    handle.join().unwrap();
}

struct FixtureHttp(UreqHttp<FixtureResolver>);

impl Http for FixtureHttp {
    fn get(
        &self,
        url: &Url,
        auth: Option<&HeaderValue>,
        remaining: Duration,
    ) -> Result<Response, Error> {
        let mut local_url = url.clone();
        local_url.set_host(Some("fixture.invalid")).unwrap();
        local_url.set_scheme("http").unwrap();
        self.0.get(&local_url, auth, remaining)
    }
}

#[test]
fn integrated_socket_download_streams_original_bytes() {
    let (http, handle) = fixture(b"HTTP/1.1 200 OK\r\nContent-Type: audio/mpeg\r\nContent-Length: 4\r\nConnection: close\r\n\r\nfake");
    let mut output = Vec::new();
    let receipt = run(&FixtureHttp(http), None, 4, &mut output).unwrap();
    assert_eq!(output, b"fake");
    assert_eq!(receipt.bytes, 4);
    assert_eq!(receipt.mime.as_deref(), Some("audio/mpeg"));
    handle.join().unwrap();
}

#[test]
fn integrated_socket_download_enforces_streaming_limit() {
    let (http, handle) = fixture(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n4\r\nfake\r\n0\r\n\r\n");
    let mut output = Vec::new();
    assert_eq!(
        run(&FixtureHttp(http), None, 3, &mut output).unwrap_err(),
        Error::Size
    );
    assert!(output.len() <= 3);
    handle.join().unwrap();
}

#[test]
fn integrated_socket_download_rejects_truncated_chunk_framing() {
    let (http, handle) = fixture(
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n4\r\nfake\r\n",
    );
    assert_eq!(
        run(&FixtureHttp(http), None, 100, &mut Vec::new()).unwrap_err(),
        Error::Body
    );
    handle.join().unwrap();
}

#[test]
fn integrated_socket_download_rejects_encoded_bytes() {
    let (http, handle) = fixture(b"HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: 4\r\nConnection: close\r\n\r\nfake");
    let mut output = Vec::new();
    assert_eq!(
        run(&FixtureHttp(http), None, 100, &mut output).unwrap_err(),
        Error::Response
    );
    assert!(output.is_empty());
    handle.join().unwrap();
}

#[test]
fn real_http_never_falls_back_from_tls_to_plaintext() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut buffer = [0; 4096];
        let n = stream.read(&mut buffer).unwrap();
        assert!(n > 0);
        assert_ne!(&buffer[..3], b"GET");
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
            .unwrap();
    });
    let result = UreqHttp(FixtureResolver(address)).get(
        &Url::parse("https://fixture.invalid/").unwrap(),
        None,
        Duration::from_secs(5),
    );
    assert!(matches!(result, Err(Error::Transport)));
    handle.join().unwrap();
}
