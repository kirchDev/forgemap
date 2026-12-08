//! One HTTP request per connection, with limits on its size and time.
use std::{
    io::{self, Read, Write},
    net::{Shutdown, TcpStream},
    time::{Duration, Instant},
};

const MAX_HEAD: usize = 32 * 1024;
const MAX_HEADERS: usize = 64;
const MAX_BODY: usize = 64 * 1024;
/// For a whole request, and again for a whole response.
const TIME: Duration = Duration::from_secs(10);

/// Sent with every response. The page loads only its own files and stays out of frames.
const HEADERS: &str = "\
Connection: close\r
Cache-Control: no-store\r
Content-Security-Policy: default-src 'none'; script-src 'self'; style-src 'self'; \
connect-src 'self'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'; \
require-trusted-types-for 'script'; trusted-types 'none'\r
Cross-Origin-Opener-Policy: same-origin\r
Cross-Origin-Resource-Policy: same-origin\r
Referrer-Policy: no-referrer\r
X-Content-Type-Options: nosniff\r
X-Frame-Options: DENY\r
";

pub struct Reply {
    pub status: u16,
    pub kind: &'static str,
    pub body: String,
}

impl Reply {
    pub fn json(status: u16, value: &serde_json::Value) -> Self {
        Self {
            status,
            kind: "application/json",
            body: value.to_string(),
        }
    }

    pub fn error(status: u16, message: &str) -> Self {
        Self::json(status, &serde_json::json!({ "error": message }))
    }
}

/// A stream that fails at a fixed time, also for a client that sends or reads byte by byte.
struct Timed {
    stream: TcpStream,
    end: Instant,
}

impl Timed {
    fn left(&self) -> io::Result<Option<Duration>> {
        match self.end.saturating_duration_since(Instant::now()) {
            Duration::ZERO => Err(io::ErrorKind::TimedOut.into()),
            left => Ok(Some(left)),
        }
    }
}

impl Read for Timed {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(self.left()?)?;
        self.stream.read(buffer)
    }
}

impl Write for Timed {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.stream.set_write_timeout(self.left()?)?;
        self.stream.write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Default)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub query: String,
    headers: Vec<(String, String)>,
    /// What arrived of the body together with the head.
    start: Vec<u8>,
}

impl Request {
    /// The value of a header. Nothing decides between two of them.
    pub fn header(&self, name: &str) -> Result<Option<&str>, Reply> {
        let mut values = self
            .headers
            .iter()
            .filter(|(header, _)| header.eq_ignore_ascii_case(name));
        let value = values.next().map(|(_, value)| value.as_str());
        match values.next() {
            Some(_) => Err(Reply::error(400, "A header is repeated")),
            None => Ok(value),
        }
    }
}

pub struct Connection {
    stream: Timed,
    used: bool,
}

impl Connection {
    pub fn new(stream: TcpStream) -> Self {
        let end = Instant::now() + TIME;
        Self {
            stream: Timed { stream, end },
            used: false,
        }
    }

    fn receive(&mut self, into: &mut Vec<u8>) -> Result<(), Reply> {
        let mut buffer = [0; 4096];
        match self.stream.read(&mut buffer) {
            Ok(0) => Err(Reply::error(400, "The request is incomplete")),
            Ok(n) => {
                self.used = true;
                into.extend_from_slice(&buffer[..n]);
                Ok(())
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => Ok(()),
            Err(_) => Err(Reply::error(408, "The request took too long")),
        }
    }

    pub fn head(&mut self) -> Result<Request, Reply> {
        let mut data = Vec::new();
        loop {
            self.receive(&mut data)?;
            let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
            let mut parsed = httparse::Request::new(&mut headers);
            let length = match parsed.parse(&data) {
                Ok(httparse::Status::Complete(length)) if length <= MAX_HEAD => length,
                Ok(httparse::Status::Partial) if data.len() <= MAX_HEAD => continue,
                Ok(_) | Err(httparse::Error::TooManyHeaders) => {
                    return Err(Reply::error(431, "The request header is too large"));
                }
                Err(_) => return Err(Reply::error(400, "The request is invalid")),
            };
            let target = parsed.path.unwrap_or_default();
            let (path, query) = target.split_once('?').unwrap_or((target, ""));
            return Ok(Request {
                method: parsed.method.unwrap_or_default().into(),
                path: path.into(),
                query: query.into(),
                headers: parsed
                    .headers
                    .iter()
                    .map(|h| (h.name.into(), String::from_utf8_lossy(h.value).into()))
                    .collect(),
                start: data[length..].to_vec(),
            });
        }
    }

    /// Read the body. Callers check the header first.
    pub fn body(&mut self, request: &mut Request) -> Result<Vec<u8>, Reply> {
        if request.header("transfer-encoding")?.is_some() {
            return Err(Reply::error(411, "The request has no fixed length"));
        }
        let length = request
            .header("content-length")?
            .filter(|text| text.bytes().all(|b| b.is_ascii_digit()))
            .ok_or_else(|| Reply::error(411, "The request has no fixed length"))?;
        // A number that does not fit is too large as well.
        let length = length.parse().unwrap_or(usize::MAX);
        if length > MAX_BODY {
            return Err(Reply::error(413, "The request is too large"));
        }
        let mut body = std::mem::take(&mut request.start);
        while body.len() < length {
            self.receive(&mut body)?;
        }
        body.truncate(length);
        Ok(body)
    }

    pub fn send(mut self, reply: &Reply) {
        if !self.used {
            // A browser opens connections in advance and may never need them.
            return;
        }
        self.stream.end = Instant::now() + TIME;
        let reason = match reply.status {
            200 => "OK",
            403 => "Forbidden",
            _ => "Error",
        };
        let head = format!(
            "HTTP/1.1 {} {reason}\r\nContent-Type: {}; charset=utf-8\r\nContent-Length: {}\r\n{HEADERS}\r\n",
            reply.status,
            reply.kind,
            reply.body.len(),
        );
        let sent = self
            .stream
            .write_all(head.as_bytes())
            .and_then(|()| self.stream.write_all(reply.body.as_bytes()))
            .and_then(|()| self.stream.stream.shutdown(Shutdown::Write));
        if sent.is_ok() {
            // Closing with unread data would reset the connection before the client has
            // read the response.
            self.stream.end = Instant::now() + Duration::from_secs(1);
            let _ = io::copy(&mut self.stream.take(1024 * 1024), &mut io::sink());
        }
    }
}
