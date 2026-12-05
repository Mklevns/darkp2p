//! One HTTP/1.1 request to the server's JSON API (`/api/checkout`,
//! `/api/claim`), over the same dialer as signaling: directly, or through
//! Tor by name. TLS is the same rustls configuration. One request per
//! connection (`Connection: close`), a bounded response, and a deadline.

use std::io;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::endpoint::{NetworkProfile, ServerEndpoint};
use crate::signaling::{USER_AGENT, dial, tls_config};

/// The API answers in a few hundred bytes.
pub const MAX_RESPONSE_BYTES: usize = 64 * 1024;
/// A request body: `{"tier":"pro-30d"}`.
pub const MAX_REQUEST_BODY: usize = 1024;
pub const CLEARNET_TIMEOUT: Duration = Duration::from_secs(30);
/// A new Tor circuit to an onion service can take a minute.
pub const TOR_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
}

/// What came back. The body is never logged: it can hold a token.
#[derive(Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    /// `Retry-After` in seconds, when the server sent one.
    pub retry_after: Option<Duration>,
    pub body: Vec<u8>,
}

impl std::fmt::Debug for Response {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Response({}, {} bytes)", self.status, self.body.len())
    }
}

/// `method path` on `endpoint`, with a JSON `body` for POST.
pub async fn request(
    endpoint: &ServerEndpoint,
    profile: &NetworkProfile,
    method: Method,
    path: &str,
    body: Option<&str>,
) -> io::Result<Response> {
    let limit = if profile.is_tor() {
        TOR_TIMEOUT
    } else {
        CLEARNET_TIMEOUT
    };
    tokio::time::timeout(limit, exchange(endpoint, profile, method, path, body))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "the server did not answer"))?
}

async fn exchange(
    endpoint: &ServerEndpoint,
    profile: &NetworkProfile,
    method: Method,
    path: &str,
    body: Option<&str>,
) -> io::Result<Response> {
    let head = request_head(endpoint, method, path, body)?;
    let tcp = dial(endpoint, profile).await?;
    if endpoint.is_tls() {
        let (host, _) = endpoint.host_port();
        let name = rustls::pki_types::ServerName::try_from(host)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "not a host name"))?;
        let tls = tokio_rustls::TlsConnector::from(tls_config().clone())
            .connect(name, tcp)
            .await?;
        send_and_read(tls, &head).await
    } else {
        send_and_read(tcp, &head).await
    }
}

fn request_head(
    endpoint: &ServerEndpoint,
    method: Method,
    path: &str,
    body: Option<&str>,
) -> io::Result<Vec<u8>> {
    let invalid = |what| io::Error::new(io::ErrorKind::InvalidInput, what);
    if !path.starts_with('/') || path.bytes().any(|b| b <= b' ' || b == 0x7f || b == b'#') {
        return Err(invalid("not a request path"));
    }
    let authority = endpoint
        .origin()
        .split_once("://")
        .map_or(endpoint.origin(), |(_, a)| a);
    let verb = match method {
        Method::Get => "GET",
        Method::Post => "POST",
    };
    let mut head = format!(
        "{verb} {path} HTTP/1.1\r\nHost: {authority}\r\nUser-Agent: {USER_AGENT}\r\nOrigin: {}\r\nAccept: application/json\r\nConnection: close\r\n",
        endpoint.origin()
    );
    match (method, body) {
        (Method::Post, Some(b)) if b.len() <= MAX_REQUEST_BODY => {
            head.push_str(&format!(
                "Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{b}",
                b.len()
            ));
        }
        (Method::Post, Some(_)) => return Err(invalid("request body too large")),
        (Method::Post, None) => head.push_str("Content-Length: 0\r\n\r\n"),
        (Method::Get, Some(_)) => return Err(invalid("a GET has no body")),
        (Method::Get, None) => head.push_str("\r\n"),
    }
    Ok(head.into_bytes())
}

async fn send_and_read<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    head: &[u8],
) -> io::Result<Response> {
    stream.write_all(head).await?;
    stream.flush().await?;
    let mut raw = Vec::with_capacity(4096);
    let mut buf = [0u8; 8192];
    loop {
        // A response complete by its own framing needs no EOF (and no TLS
        // close_notify, which some servers never send).
        if let Some(done) = parse(&raw)? {
            return Ok(done);
        }
        let n = match stream.read(&mut buf).await {
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => 0,
            Err(e) => return Err(e),
        };
        if n == 0 {
            return parse_at_eof(&raw);
        }
        if raw.len() + n > MAX_RESPONSE_BYTES {
            return Err(too_large());
        }
        raw.extend_from_slice(&buf[..n]);
    }
}

fn too_large() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "response too large")
}

fn bad(what: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

/// Head of a response: status, `Retry-After`, framing, and where the body starts.
struct Head {
    status: u16,
    retry_after: Option<Duration>,
    length: Option<usize>,
    chunked: bool,
    body_at: usize,
}

fn parse_head(raw: &[u8]) -> io::Result<Option<Head>> {
    let Some(end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Ok(None);
    };
    let text = std::str::from_utf8(&raw[..end]).map_err(|_| bad("response head is not text"))?;
    let mut lines = text.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let mut parts = status_line.splitn(3, ' ');
    let (version, code) = (parts.next(), parts.next());
    if !matches!(version, Some("HTTP/1.1" | "HTTP/1.0")) {
        return Err(bad("not an HTTP/1.x response"));
    }
    let status: u16 = code
        .filter(|c| c.len() == 3)
        .and_then(|c| c.parse().ok())
        .filter(|s| (100..600).contains(s))
        .ok_or_else(|| bad("bad status line"))?;
    let mut head = Head {
        status,
        retry_after: None,
        length: None,
        chunked: false,
        body_at: end + 4,
    };
    for line in lines {
        let (name, value) = line.split_once(':').ok_or_else(|| bad("bad header line"))?;
        let value = value.trim();
        match name.trim().to_ascii_lowercase().as_str() {
            "content-length" => {
                let n: usize = value.parse().map_err(|_| bad("bad Content-Length"))?;
                if head.length.is_some_and(|l| l != n) {
                    return Err(bad("conflicting Content-Length"));
                }
                head.length = Some(n);
            }
            "transfer-encoding" => {
                head.chunked = value.eq_ignore_ascii_case("chunked");
                if !head.chunked {
                    return Err(bad("unsupported Transfer-Encoding"));
                }
            }
            "retry-after" => {
                head.retry_after = value.parse::<u64>().ok().map(Duration::from_secs);
            }
            _ => {}
        }
    }
    if head.chunked && head.length.is_some() {
        return Err(bad("both chunked and Content-Length"));
    }
    if head.length.is_some_and(|l| l > MAX_RESPONSE_BYTES) {
        return Err(too_large());
    }
    Ok(Some(head))
}

/// The response, once all of it has arrived by its framing.
fn parse(raw: &[u8]) -> io::Result<Option<Response>> {
    let Some(head) = parse_head(raw)? else {
        return Ok(None);
    };
    let rest = &raw[head.body_at..];
    let body = if head.chunked {
        match dechunk(rest)? {
            Some(b) => b,
            None => return Ok(None),
        }
    } else if let Some(len) = head.length {
        if rest.len() < len {
            return Ok(None);
        }
        rest[..len].to_vec()
    } else {
        // Delimited by the end of the connection.
        return Ok(None);
    };
    Ok(Some(Response {
        status: head.status,
        retry_after: head.retry_after,
        body,
    }))
}

fn parse_at_eof(raw: &[u8]) -> io::Result<Response> {
    if let Some(r) = parse(raw)? {
        return Ok(r);
    }
    match parse_head(raw)? {
        Some(head) if !head.chunked && head.length.is_none() => Ok(Response {
            status: head.status,
            retry_after: head.retry_after,
            body: raw[head.body_at..].to_vec(),
        }),
        _ => Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "the response was cut short",
        )),
    }
}

/// A chunked body; None until its last chunk has arrived.
fn dechunk(mut rest: &[u8]) -> io::Result<Option<Vec<u8>>> {
    let mut body = Vec::new();
    loop {
        let Some(eol) = rest.windows(2).position(|w| w == b"\r\n") else {
            return Ok(None);
        };
        let size_text = std::str::from_utf8(&rest[..eol]).map_err(|_| bad("bad chunk size"))?;
        let size_text = size_text.split(';').next().unwrap_or_default().trim();
        let size = usize::from_str_radix(size_text, 16).map_err(|_| bad("bad chunk size"))?;
        if size > MAX_RESPONSE_BYTES || body.len() + size > MAX_RESPONSE_BYTES {
            return Err(too_large());
        }
        rest = &rest[eol + 2..];
        if size == 0 {
            // Trailers are not used by the server: the body is complete.
            return Ok(Some(body));
        }
        if rest.len() < size + 2 {
            return Ok(None);
        }
        if &rest[size..size + 2] != b"\r\n" {
            return Err(bad("bad chunk end"));
        }
        body.extend_from_slice(&rest[..size]);
        rest = &rest[size + 2..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    /// A server that reads one request and answers `reply`; returns the request.
    async fn serve(reply: &'static [u8]) -> (ServerEndpoint, tokio::task::JoinHandle<Vec<u8>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut req = Vec::new();
            let mut buf = [0u8; 4096];
            while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = s.read(&mut buf).await.unwrap();
                req.extend_from_slice(&buf[..n]);
            }
            let _ = s.write_all(reply).await;
            // Hold the connection open: the client must not need EOF.
            tokio::time::sleep(Duration::from_millis(200)).await;
            req
        });
        (
            ServerEndpoint::new(&format!("http://127.0.0.1:{port}")).unwrap(),
            task,
        )
    }

    #[tokio::test]
    async fn a_post_with_its_headers() {
        let (e, task) =
            serve(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\n\r\n{\"ok\":true}").await;
        let r = request(
            &e,
            &NetworkProfile::Clearnet,
            Method::Post,
            "/api/checkout",
            Some(r#"{"tier":"pro-1d"}"#),
        )
        .await
        .unwrap();
        assert_eq!((r.status, r.body.as_slice()), (200, &b"{\"ok\":true}"[..]));
        let req = String::from_utf8(task.await.unwrap()).unwrap();
        assert!(req.starts_with("POST /api/checkout HTTP/1.1\r\n"), "{req}");
        for h in [
            &format!("Host: {}\r\n", &e.origin()[7..]),
            &format!("Origin: {}\r\n", e.origin()),
            "Content-Type: application/json\r\n",
            "Content-Length: 17\r\n",
            "Connection: close\r\n",
            "User-Agent: darkp2p-desktop\r\n",
        ] {
            assert!(req.contains(h), "{h} in {req}");
        }
        assert!(format!("{r:?}").starts_with("Response(200"));
    }

    #[tokio::test]
    async fn chunked_and_retry_after() {
        let (e, _task) = serve(
            b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 60\r\nTransfer-Encoding: chunked\r\n\r\n5\r\n{\"rea\r\n9;x=y\r\ndy\":false\r\n1\r\n}\r\n0\r\n\r\n",
        )
        .await;
        let r = request(
            &e,
            &NetworkProfile::Clearnet,
            Method::Get,
            "/api/claim?a=1",
            None,
        )
        .await
        .unwrap();
        assert_eq!(r.status, 429);
        assert_eq!(r.retry_after, Some(Duration::from_secs(60)));
        assert_eq!(r.body, b"{\"ready\":false}");
    }

    #[test]
    fn framing() {
        // Until EOF.
        let r = parse_at_eof(b"HTTP/1.0 404 Not Found\r\n\r\n{}").unwrap();
        assert_eq!((r.status, r.body.as_slice()), (404, &b"{}"[..]));
        // Cut short.
        assert!(parse_at_eof(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n{}").is_err());
        assert!(
            parse_at_eof(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nab").is_err()
        );
        // Refused outright.
        for raw in [
            &b"SSH-2.0-x\r\n\r\n"[..],
            b"HTTP/1.1 20 OK\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nContent-Length: 999999\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: 3\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nfffff\r\n",
            b"HTTP/1.1 200 OK\r\nno colon\r\n\r\n",
        ] {
            assert!(parse(raw).is_err(), "{}", String::from_utf8_lossy(raw));
        }
    }

    #[test]
    fn requests_are_checked() {
        let e = ServerEndpoint::new("https://darkp2p.com").unwrap();
        assert!(request_head(&e, Method::Get, "api", None).is_err());
        assert!(request_head(&e, Method::Get, "/a b", None).is_err());
        assert!(request_head(&e, Method::Get, "/a#frag", None).is_err());
        assert!(request_head(&e, Method::Get, "/a\r\nX: y", None).is_err());
        assert!(request_head(&e, Method::Get, "/a", Some("{}")).is_err());
        let big = "x".repeat(MAX_REQUEST_BODY + 1);
        assert!(request_head(&e, Method::Post, "/a", Some(&big)).is_err());
        let head =
            String::from_utf8(request_head(&e, Method::Get, "/api/claim?x=1", None).unwrap())
                .unwrap();
        assert!(head.starts_with("GET /api/claim?x=1 HTTP/1.1\r\nHost: darkp2p.com\r\n"));
        assert!(head.ends_with("Connection: close\r\n\r\n"));
    }

    #[tokio::test]
    async fn a_large_response_is_refused() {
        static BIG: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
        let reply = BIG.get_or_init(|| {
            let mut r = b"HTTP/1.1 200 OK\r\n\r\n".to_vec();
            r.extend(std::iter::repeat_n(b'x', MAX_RESPONSE_BYTES + 10));
            r
        });
        let (e, _task) = serve(reply).await;
        let err = request(&e, &NetworkProfile::Clearnet, Method::Get, "/", None)
            .await
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }
}
