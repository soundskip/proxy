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
        let method = fields[0].parse().map_err(|_| io::ErrorKind::InvalidData)?;
        let target = fields[1].to_owned();
        let mut headers: Vec<tiny_http::Header> = Vec::new();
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
            if header.field.equiv("Transfer-Encoding")
                || header.field.equiv("Expect")
                || (header.field.equiv("Content-Length") && header.value.as_str() != "0")
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            headers.push(header);
        }
        Ok(Self {
            writer: Deadline {
                stream,
                end: Instant::now() + Duration::from_secs(120),
            },
            method,
            target,
            headers,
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
