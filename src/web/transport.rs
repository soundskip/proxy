use crate::http::Request;
use std::{
    io,
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

const MAX_CONNECTIONS: usize = 8;
const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; font-src 'self'; img-src 'self' blob:; media-src 'self' blob:; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'; object-src 'none'";
type HandlerResult = Result<(&'static str, Vec<u8>), &'static str>;

struct Permit(Arc<AtomicUsize>);

impl Permit {
    fn acquire(active: &Arc<AtomicUsize>) -> Option<Self> {
        active
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count < MAX_CONNECTIONS).then_some(count + 1)
            })
            .ok()
            .map(|_| Self(Arc::clone(active)))
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(crate) fn serve(
    listener: TcpListener,
    token: String,
    handler: impl Fn(&str, &[u8]) -> HandlerResult + Send + Sync + 'static,
) -> io::Result<()> {
    let address = listener.local_addr()?;
    if !matches!(address, SocketAddr::V4(addr) if *addr.ip() == Ipv4Addr::LOCALHOST)
        || token.is_empty()
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let host = address.to_string();
    let origin = format!("http://{host}");
    let bearer = format!("Bearer {token}");
    let handler = Arc::new(handler);
    let active = Arc::new(AtomicUsize::new(0));
    for incoming in listener.incoming() {
        let stream = incoming?;
        let peer = stream.peer_addr()?;
        if !peer.ip().is_loopback() || !peer.is_ipv4() {
            continue;
        }
        let Some(permit) = Permit::acquire(&active) else {
            // Do not let slow readers turn overload responses into another queue.
            continue;
        };
        let handler = Arc::clone(&handler);
        let host = host.clone();
        let origin = origin.clone();
        let bearer = bearer.clone();
        thread::Builder::new()
            .name("soundskip-web".into())
            .spawn(move || {
                let _permit = permit;
                let _ = connection(stream, &host, &origin, &bearer, &*handler);
            })?;
    }
    Ok(())
}

fn header<'a>(request: &'a Request, name: &'static str) -> Option<&'a str> {
    request
        .headers()
        .iter()
        .find(|h| h.field.equiv(name))
        .map(|h| h.value.as_str())
}

fn token_matches(actual: &str, expected: &str) -> bool {
    if actual.len() != expected.len() {
        return false;
    }
    actual
        .bytes()
        .zip(expected.bytes())
        .fold(0, |different, (a, b)| different | (a ^ b))
        == 0
}

fn canonical_path(path: &str) -> bool {
    path.starts_with('/')
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
        && !path.contains("//")
        && !path.split('/').any(|part| matches!(part, "." | ".."))
}

fn route(
    request: &Request,
    host: &str,
    origin: &str,
    bearer: &str,
    handler: &impl Fn(&str, &[u8]) -> HandlerResult,
) -> (u16, &'static str, Vec<u8>) {
    if header(request, "Host") != Some(host) {
        return error(403, "Open the local launch URL from the terminal.");
    }
    if !canonical_path(request.url()) {
        return error(404, "Not found.");
    }
    if let Some(name) = request.url().strip_prefix("/api/") {
        if request.method() != &tiny_http::Method::Post {
            return error(405, "Use a JSON POST request.");
        }
        if header(request, "Origin") != Some(origin)
            || !header(request, "Authorization").is_some_and(|value| token_matches(value, bearer))
        {
            return error(403, "Open the local launch URL from the terminal.");
        }
        if name.is_empty()
            || name.len() > 32
            || !name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
        {
            return error(404, "Not found.");
        }
        if header(request, "Content-Type") != Some("application/json")
            || header(request, "Content-Length").is_none()
            || header(request, "Content-Encoding").is_some()
        {
            return error(415, "Send an application/json object.");
        }
        if !serde_json::from_slice::<serde_json::Value>(request.body())
            .is_ok_and(|value| value.is_object())
        {
            return error(400, "Send a valid JSON object.");
        }
        match handler(name, request.body()) {
            Ok((mime, bytes)) => (200, mime, bytes),
            Err(message) => error(400, message),
        }
    } else {
        if request.method() != &tiny_http::Method::Get {
            return error(405, "Use a GET request for local assets.");
        }
        if !request.body().is_empty()
            || header(request, "Content-Encoding").is_some()
            || header(request, "Origin").is_some_and(|value| value != origin)
        {
            return error(400, "Invalid asset request.");
        }
        match super::asset(request.url()) {
            Some((mime, bytes)) => (200, mime, bytes.to_vec()),
            None => error(404, "Not found."),
        }
    }
}

fn error(status: u16, message: &'static str) -> (u16, &'static str, Vec<u8>) {
    (
        status,
        "application/json",
        serde_json::to_vec(&serde_json::json!({"error": message})).unwrap(),
    )
}

fn response(
    writer: &mut impl io::Write,
    status: u16,
    mime: &'static str,
    bytes: &[u8],
) -> io::Result<()> {
    tiny_http::Header::from_bytes("Content-Type", mime).map_err(|_| io::ErrorKind::InvalidInput)?;
    // tiny_http filters Connection headers; this listener never accepts keep-alive.
    let mut head = format!(
        "HTTP/1.1 {status} {}\r\nContent-Length: {}\r\n",
        tiny_http::StatusCode(status).default_reason_phrase(),
        bytes.len(),
    );
    for (name, value) in [
        ("Content-Type", mime),
        ("Cache-Control", "private, no-store"),
        ("Content-Security-Policy", CSP),
        ("Referrer-Policy", "no-referrer"),
        ("X-Content-Type-Options", "nosniff"),
        ("Cross-Origin-Resource-Policy", "same-origin"),
        ("Cross-Origin-Opener-Policy", "same-origin"),
        (
            "Permissions-Policy",
            "camera=(), microphone=(), geolocation=()",
        ),
        ("Connection", "close"),
    ] {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    writer.write_all(head.as_bytes())?;
    writer.write_all(bytes)?;
    writer.flush()
}

fn connection(
    stream: TcpStream,
    host: &str,
    origin: &str,
    bearer: &str,
    handler: &impl Fn(&str, &[u8]) -> HandlerResult,
) -> io::Result<()> {
    let mut fallback = stream.try_clone()?;
    let mut request = match Request::read_web(stream) {
        Ok(request) => request,
        Err(_) => {
            let (status, mime, bytes) = error(400, "Invalid or incomplete request.");
            fallback.set_write_timeout(Some(Duration::from_secs(1)))?;
            return response(&mut fallback, status, mime, &bytes);
        }
    };
    let (status, mime, bytes) = route(&request, host, origin, bearer, handler);
    let body = if request.method() == &tiny_http::Method::Head {
        &[][..]
    } else {
        &bytes
    };
    // Decoding or rendering may take longer than the socket request deadline.
    response(request.begin_response(), status, mime, body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    fn exchange(
        raw: &[u8],
        handler: impl Fn(&str, &[u8]) -> HandlerResult + Send + 'static,
    ) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let mut client = TcpStream::connect(address).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            connection(
                stream,
                "127.0.0.1:1234",
                "http://127.0.0.1:1234",
                "Bearer test-token",
                &handler,
            )
            .unwrap();
        });
        client.write_all(raw).unwrap();
        client.shutdown(std::net::Shutdown::Write).unwrap();
        let mut result = String::new();
        client.read_to_string(&mut result).unwrap();
        server.join().unwrap();
        result
    }

    fn api(body: &str) -> String {
        format!(
            "POST /api/library HTTP/1.1\r\nHost: 127.0.0.1:1234\r\nOrigin: http://127.0.0.1:1234\r\nAuthorization: Bearer test-token\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
    }

    fn forbidden(_: &str, _: &[u8]) -> HandlerResult {
        panic!("invalid request reached the handler")
    }

    fn assert_status(result: &str, status: u16) {
        assert_eq!(
            result.split_whitespace().nth(1),
            Some(status.to_string().as_str())
        );
    }

    #[test]
    fn authenticated_json_dispatch_and_security_headers() {
        let result = exchange(api("{}").as_bytes(), |name, body| {
            assert_eq!(name, "library");
            assert_eq!(body, b"{}");
            Ok(("application/json", b"{\"feeds\":[]}".to_vec()))
        });
        assert_status(&result, 200);
        let (headers, body) = result.split_once("\r\n\r\n").unwrap();
        let headers = headers.to_ascii_lowercase();
        for expected in [
            "cache-control: private, no-store",
            "referrer-policy: no-referrer",
            "x-content-type-options: nosniff",
            "connection: close",
        ] {
            assert!(headers.lines().any(|line| line == expected));
        }
        assert!(
            headers
                .lines()
                .any(|line| line == format!("content-security-policy: {CSP}"))
        );
        assert!(!headers.contains("access-control-allow"));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(body).unwrap()["feeds"],
            serde_json::json!([])
        );
    }

    #[test]
    fn host_origin_and_bearer_are_required_and_exact() {
        let good = api("{}");
        for (from, to) in [
            ("Host: 127.0.0.1:1234", "Host: localhost:1234"),
            ("Host: 127.0.0.1:1234", "Host: 127.0.0.1:1235"),
            ("Host: 127.0.0.1:1234\r\n", ""),
            ("Origin: http://127.0.0.1:1234", "Origin: null"),
            (
                "Origin: http://127.0.0.1:1234",
                "Origin: https://127.0.0.1:1234",
            ),
            ("Origin: http://127.0.0.1:1234\r\n", ""),
            ("Bearer test-token", "Bearer test-tokem"),
            ("Bearer test-token", "bearer test-token"),
            ("Authorization: Bearer test-token\r\n", ""),
        ] {
            assert_status(&exchange(good.replace(from, to).as_bytes(), forbidden), 403);
        }
    }

    #[test]
    fn only_exact_json_objects_reach_handler() {
        for body in [
            "",
            "[]",
            "null",
            "1",
            "true",
            "\"x\"",
            "{}{}",
            "{",
            "{\"x\":NaN}",
        ] {
            assert_status(&exchange(api(body).as_bytes(), forbidden), 400);
        }
        let good = api("{}");
        for (from, to) in [
            ("application/json", "text/plain"),
            ("application/json", "application/json; charset=utf-8"),
            ("Content-Type: application/json\r\n", ""),
            ("Content-Length: 2\r\n", ""),
            (
                "Content-Type: application/json",
                "Content-Type: application/json\r\nContent-Encoding: gzip",
            ),
        ] {
            assert_status(&exchange(good.replace(from, to).as_bytes(), forbidden), 415);
        }
        assert_status(
            &exchange(api(" {\"nested\": [true, null]} \n").as_bytes(), |_, _| {
                Ok(("application/json", b"{}".to_vec()))
            }),
            200,
        );
    }

    #[test]
    fn ambiguous_or_oversized_framing_is_rejected() {
        let good = api("{}");
        for (from, to) in [
            ("Content-Length: 2", "Content-Length: 65537"),
            ("Content-Length: 2", "Content-Length: 02"),
            ("Content-Length: 2", "Content-Length: +2"),
            ("Content-Length: 2", "Content-Length: -2"),
            (
                "Content-Length: 2",
                "Content-Length: 9999999999999999999999999999999",
            ),
            (
                "Content-Length: 2",
                "Content-Length: 2\r\ncontent-length: 2",
            ),
            (
                "Content-Length: 2",
                "Content-Length: 2\r\nTransfer-Encoding: chunked",
            ),
            (
                "Content-Length: 2",
                "Content-Length: 2\r\nExpect: 100-continue",
            ),
            (
                "Host: 127.0.0.1:1234",
                "Host: 127.0.0.1:1234\r\nhost: 127.0.0.1:1234",
            ),
            ("Content-Length: 2", "Content-Length : 2"),
            ("Content-Length: 2", " Content-Length: 2"),
            ("HTTP/1.1", "HTTP/1.0"),
            ("\r\n", "\n"),
        ] {
            assert_status(&exchange(good.replace(from, to).as_bytes(), forbidden), 400);
        }
        assert_status(
            &exchange(&good.as_bytes()[..good.len() - 1], forbidden),
            400,
        );
        let huge_header = good.replace(
            "Content-Length: 2",
            &format!("X-Large: {}\r\nContent-Length: 2", "x".repeat(8192)),
        );
        assert_status(&exchange(huge_header.as_bytes(), forbidden), 400);
    }

    #[test]
    fn body_limit_includes_exact_boundary() {
        let body = format!("{{\"padding\":\"{}\"}}", "x".repeat(65_522));
        assert_eq!(body.len(), 65_536);
        assert_status(
            &exchange(api(&body).as_bytes(), |_, body| {
                assert_eq!(body.len(), 65_536);
                Ok(("application/json", b"{}".to_vec()))
            }),
            200,
        );
    }

    #[test]
    fn path_and_method_confusion_never_dispatches() {
        for path in [
            "/api/",
            "/api/a/b",
            "/api/../library",
            "/api/%6cibrary",
            "/api/library?token=test-token",
            "/api//library",
            "/api/Library",
            "/api/library#fragment",
            "http://127.0.0.1:1234/api/library",
        ] {
            let result = exchange(
                api("{}").replace("/api/library", path).as_bytes(),
                forbidden,
            );
            assert!(matches!(
                result.split_whitespace().nth(1),
                Some("400" | "404")
            ));
        }
        assert_status(
            &exchange(api("{}").replace("POST", "GET").as_bytes(), forbidden),
            405,
        );
        assert_status(
            &exchange(
                b"OPTIONS /api/library HTTP/1.1\r\nHost: 127.0.0.1:1234\r\n\r\n",
                forbidden,
            ),
            405,
        );
        assert_status(
            &exchange(
                b"POST / HTTP/1.1\r\nHost: 127.0.0.1:1234\r\n\r\n",
                forbidden,
            ),
            405,
        );
    }

    #[test]
    fn local_assets_need_exact_host_but_no_token() {
        let get = "GET / HTTP/1.1\r\nHost: 127.0.0.1:1234\r\n\r\n";
        assert_status(&exchange(get.as_bytes(), forbidden), 200);
        assert_status(
            &exchange(
                get.replace("127.0.0.1:1234", "localhost:1234").as_bytes(),
                forbidden,
            ),
            403,
        );
        assert_status(
            &exchange(
                get.replace("Host:", "Origin: https://example.org\r\nHost:")
                    .as_bytes(),
                forbidden,
            ),
            400,
        );
        assert_status(
            &exchange(
                get.replace("Host:", "Content-Length: 2\r\nHost:")
                    .replace("\r\n\r\n", "\r\n\r\n{}")
                    .as_bytes(),
                forbidden,
            ),
            400,
        );
        assert_status(
            &exchange(get.replace("GET / ", "GET /missing ").as_bytes(), forbidden),
            404,
        );
    }

    #[test]
    fn pipelined_bytes_never_dispatch_a_second_command() {
        let mut raw = api("{}");
        raw.push_str(&api("{}"));
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&calls);
        assert_status(
            &exchange(raw.as_bytes(), move |_, _| {
                seen.fetch_add(1, Ordering::SeqCst);
                Ok(("application/json", b"{}".to_vec()))
            }),
            200,
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn head_errors_have_no_body() {
        let result = exchange(
            b"HEAD / HTTP/1.1\r\nHost: 127.0.0.1:1234\r\n\r\n",
            forbidden,
        );
        assert_status(&result, 405);
        assert_eq!(result.split_once("\r\n\r\n").unwrap().1, "");
    }

    #[test]
    fn binary_responses_have_exact_length_and_no_chunking() {
        let body = vec![255; 65_537];
        let mut output = Vec::new();
        response(&mut output, 200, "audio/wav", &body).unwrap();
        let boundary = output
            .windows(4)
            .position(|bytes| bytes == b"\r\n\r\n")
            .unwrap()
            + 4;
        assert_eq!(&output[boundary..], body);
        let headers = std::str::from_utf8(&output[..boundary]).unwrap();
        assert!(headers.lines().any(|line| line == "Content-Length: 65537"));
        assert!(!headers.contains("Transfer-Encoding"));
        let mut invalid = Vec::new();
        assert!(response(&mut invalid, 200, "text/plain\r\nInjected: yes", b"").is_err());
        assert!(invalid.is_empty());
    }

    #[test]
    fn static_error_messages_are_json_escaped() {
        let result = exchange(api("{}").as_bytes(), |_, _| {
            Err("Use \"preview\" first.\nThen approve.")
        });
        assert_status(&result, 400);
        let (_, body) = result.split_once("\r\n\r\n").unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(body).unwrap()["error"],
            "Use \"preview\" first.\nThen approve."
        );
    }

    #[test]
    fn connection_admission_is_bounded_and_released() {
        let active = Arc::new(AtomicUsize::new(0));
        let permits = (0..MAX_CONNECTIONS)
            .map(|_| Permit::acquire(&active).unwrap())
            .collect::<Vec<_>>();
        assert!(Permit::acquire(&active).is_none());
        drop(permits);
        assert!(Permit::acquire(&active).is_some());
    }

    #[test]
    fn non_loopback_listener_or_invalid_token_is_rejected() {
        for token in ["", "has space", "newline\n"] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            assert_eq!(
                serve(listener, token.into(), forbidden).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
        let listener = TcpListener::bind("0.0.0.0:0").unwrap();
        assert_eq!(
            serve(listener, "test-token".into(), forbidden)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
    }
}
