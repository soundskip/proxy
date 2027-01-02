use soundskip_proxy::config::{self, Config};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

const TIMEOUT: Duration = Duration::from_secs(10);

struct Instance(Child);

impl Drop for Instance {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start(path: &Path) -> (Instance, SocketAddr, String) {
    let mut proxy = Instance(
        Command::new(env!("CARGO_BIN_EXE_soundskip-proxy"))
            .args(["web", "--config"])
            .arg(path)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let stdout = proxy.0.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut line = String::new();
        BufReader::new(stdout).read_line(&mut line).unwrap();
        let _ = tx.send(line);
    });
    let line = rx.recv_timeout(TIMEOUT).unwrap();
    let link = url::Url::parse(line.trim()).unwrap();
    assert_eq!(link.host_str(), Some("127.0.0.1"));
    assert_eq!(link.path(), "/");
    assert!(link.query().is_none());
    let token = link.fragment().unwrap().to_owned();
    assert!(config::valid_id(&token));
    (proxy, ([127, 0, 0, 1], link.port().unwrap()).into(), token)
}

fn request(addr: SocketAddr, path: &str, token: Option<&str>) -> (u16, String) {
    let mut stream = TcpStream::connect_timeout(&addr, TIMEOUT).unwrap();
    stream.set_read_timeout(Some(TIMEOUT)).unwrap();
    let message = if let Some(token) = token {
        format!(
            "POST {path} HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{{}}"
        )
    } else {
        format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\n\r\n")
    };
    stream.write_all(message.as_bytes()).unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    let status = headers
        .split_ascii_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    (status, body.to_owned())
}

#[test]
fn web_separates_rss_and_rotates_the_admin_secret_on_restart() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("private/config.json");
    let mut settings = Config::new(&path).unwrap();
    let rss = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    settings.listen = rss;
    settings.public_base = url::Url::parse(&format!("http://{rss}")).unwrap();
    config::save(&path, &settings).unwrap();
    let (proxy, web, token) = start(&path);
    assert_ne!(web, rss);
    assert_eq!(request(rss, "/healthz", None).0, 200);
    for path in ["/", "/app.js", "/api/library"] {
        assert_ne!(request(rss, path, None).0, 200);
    }
    for path in ["/", "/app.js", "/shared.js"] {
        let (code, body) = request(web, path, None);
        assert_eq!(code, 200);
        assert!(!body.contains(&token));
    }
    let (code, json) = request(web, "/api/library", Some(&token));
    assert_eq!(code, 200);
    let library: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(library["feeds"], serde_json::json!([]));
    assert!(!json.contains(&token));
    drop(proxy);
    let (_proxy, web, fresh) = start(&path);
    assert_eq!(request(web, "/api/library", Some(&token)).0, 403);
    assert_eq!(request(web, "/api/library", Some(&fresh)).0, 200);
}
