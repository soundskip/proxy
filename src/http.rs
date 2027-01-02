use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::TcpStream,
    time::{Duration, Instant},
};

pub(crate) struct Request {
    writer: Deadline,
    method: tiny_http::Method,
    target: String,
    headers: Vec<tiny_http::Header>,
    body: Vec<u8>,
}

struct Deadline {
    stream: TcpStream,
    end: Instant,
}

impl Read for Deadline {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let remaining = self
            .end
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or(io::ErrorKind::TimedOut)?;
        self.stream.set_read_timeout(Some(remaining))?;
        self.stream.read(bytes)
    }
}

impl Write for Deadline {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let remaining = self
            .end
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or(io::ErrorKind::TimedOut)?;
        self.stream.set_write_timeout(Some(remaining))?;
        self.stream.write(bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

impl Request {
    pub(crate) fn read(stream: TcpStream) -> io::Result<Self> {
        Self::read_bounded(stream, 0)
    }

    pub(crate) fn read_web(stream: TcpStream) -> io::Result<Self> {
        Self::read_bounded(stream, 65_536)
    }

    fn read_bounded(stream: TcpStream, max_body: usize) -> io::Result<Self> {
        let end = Instant::now() + Duration::from_secs(10);
        let mut reader = BufReader::with_capacity(
            1024,
            Deadline {
                stream: stream.try_clone()?,
                end,
            },
        );
        let mut total = 0;
        let mut line = |reader: &mut BufReader<Deadline>| -> io::Result<String> {
            if Instant::now() >= end {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let mut bytes = Vec::new();
            let read = reader.take(8193).read_until(b'\n', &mut bytes)?;
            total += read;
            if read > 8192 || total > 16384 || !bytes.ends_with(b"\r\n") {
                return Err(io::ErrorKind::InvalidData.into());
            }
            bytes.truncate(bytes.len() - 2);
            if bytes.iter().any(|b| *b < 32 && *b != b'\t' || *b > 126) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            String::from_utf8(bytes).map_err(|_| io::ErrorKind::InvalidData.into())
        };
        let first = line(&mut reader)?;
        let fields = first.split(' ').collect::<Vec<_>>();
        if fields.len() != 3
            || fields[2] != "HTTP/1.1"
            || fields[1].len() > 1024
            || !fields[1].starts_with('/')
            || fields[1].contains(['\t', '#'])
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if fields[0].is_empty()
            || !fields[0]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let method = fields[0].parse().map_err(|_| io::ErrorKind::InvalidData)?;
        let target = fields[1].to_owned();
        let mut headers: Vec<tiny_http::Header> = Vec::new();
        let mut content_length = 0;
        loop {
            let field = line(&mut reader)?;
            if field.is_empty() {
                break;
            }
            let (name, _) = field.split_once(':').ok_or(io::ErrorKind::InvalidData)?;
            if headers.len() >= 64
                || name.is_empty()
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
                || headers
                    .iter()
                    .any(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let header = field
                .parse::<tiny_http::Header>()
                .map_err(|_| io::ErrorKind::InvalidData)?;
            if header.field.equiv("Transfer-Encoding") || header.field.equiv("Expect") {
                return Err(io::ErrorKind::InvalidData.into());
            }
            if header.field.equiv("Content-Length") {
                let value = header.value.as_str();
                if value.is_empty()
                    || !value.bytes().all(|b| b.is_ascii_digit())
                    || (value.len() > 1 && value.starts_with('0'))
                {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                content_length = value
                    .parse::<usize>()
                    .map_err(|_| io::ErrorKind::InvalidData)?;
                if content_length > max_body {
                    return Err(io::ErrorKind::InvalidData.into());
                }
            }
            headers.push(header);
        }
        let mut body = vec![0; content_length];
        reader.read_exact(&mut body)?;
        Ok(Self {
            writer: Deadline {
                stream,
                end: Instant::now() + Duration::from_secs(120),
            },
            method,
            target,
            headers,
            body,
        })
    }

    pub(crate) fn method(&self) -> &tiny_http::Method {
        &self.method
    }
    pub(crate) fn url(&self) -> &str {
        &self.target
    }
    pub(crate) fn headers(&self) -> &[tiny_http::Header] {
        &self.headers
    }
    pub(crate) fn body(&self) -> &[u8] {
        &self.body
    }

    pub(crate) fn begin_response(&mut self) -> &mut impl Write {
        self.writer.end = Instant::now() + Duration::from_secs(120);
        &mut self.writer
    }

    pub(crate) fn respond<R: Read>(mut self, response: tiny_http::Response<R>) -> io::Result<()> {
        response.with_chunked_threshold(usize::MAX).raw_print(
            &mut self.writer,
            (1, 1).into(),
            &self.headers,
            self.method == tiny_http::Method::Head,
            None,
        )?;
        self.writer.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(raw: &[u8], web: bool) -> io::Result<Request> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut peer = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (stream, _) = listener.accept().unwrap();
        peer.write_all(raw).unwrap();
        peer.shutdown(std::net::Shutdown::Write).unwrap();
        if web {
            Request::read_web(stream)
        } else {
            Request::read(stream)
        }
    }

    #[test]
    fn rss_remains_body_free() {
        let get = b"GET /feeds/cap/id.xml HTTP/1.1\r\nHost: localhost\r\n\r\n";
        let request = parse(get, false).unwrap();
        assert_eq!(request.method(), &tiny_http::Method::Get);
        assert_eq!(request.url(), "/feeds/cap/id.xml");
        assert!(request.body().is_empty());
        assert!(parse(b"GET / HTTP/1.1\r\nContent-Length: 0\r\n\r\n", false).is_ok());
        for raw in [
            &b"POST / HTTP/1.1\r\nContent-Length: 2\r\n\r\n{}"[..],
            b"GET / HTTP/1.1\r\nContent-Length: 00\r\n\r\n",
            b"GET / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
            b"GET / HTTP/1.1\r\nExpect: 100-continue\r\n\r\n",
            b"GET / HTTP/1.1\r\nHost: a\r\nhost: b\r\n\r\n",
        ] {
            assert!(parse(raw, false).is_err());
        }
    }

    #[test]
    fn request_header_count_and_total_bytes_are_bounded() {
        let mut count = String::from("GET / HTTP/1.1\r\n");
        for index in 0..65 {
            count.push_str(&format!("X-{index}: value\r\n"));
        }
        count.push_str("\r\n");
        assert!(parse(count.as_bytes(), true).is_err());
        let mut bytes = String::from("GET / HTTP/1.1\r\n");
        for index in 0..4 {
            bytes.push_str(&format!("X-{index}: {}\r\n", "a".repeat(5000)));
        }
        bytes.push_str("\r\n");
        assert!(parse(bytes.as_bytes(), true).is_err());
    }

    #[test]
    fn response_deadline_can_start_after_processing() {
        let mut request = parse(b"GET / HTTP/1.1\r\n\r\n", true).unwrap();
        request.writer.end = Instant::now() - Duration::from_secs(1);
        request.begin_response();
        assert!(request.writer.end > Instant::now() + Duration::from_secs(119));
    }

    #[test]
    fn read_deadline_is_rechecked_for_each_socket_read() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut peer = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (stream, _) = listener.accept().unwrap();
        peer.write_all(b"ab").unwrap();
        let mut deadline = Deadline {
            stream,
            end: Instant::now() + Duration::from_secs(1),
        };
        let mut byte = [0];
        assert_eq!(deadline.read(&mut byte).unwrap(), 1);
        deadline.end = Instant::now() - Duration::from_millis(1);
        assert_eq!(
            deadline.read(&mut byte).unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
    }
}
