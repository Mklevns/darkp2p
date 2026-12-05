//! A SOCKS5 client that names the destination by host name (RFC 1928 address
//! type 3, "SOCKS5h"): the proxy resolves it, so Tor mode makes no local DNS
//! lookup. With an isolation value it authenticates with that value as user
//! name and password (RFC 1929); Tor then keeps each value on its own circuit.

use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Tor builds a circuit before it answers the CONNECT: give it time.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(90);

const VERSION: u8 = 5;
const NO_AUTH: u8 = 0;
const USER_PASS: u8 = 2;
const NO_ACCEPTABLE: u8 = 0xFF;
const CONNECT: u8 = 1;
const ATYP_IPV4: u8 = 1;
const ATYP_DOMAIN: u8 = 3;
const ATYP_IPV6: u8 = 4;

/// Opens a TCP stream to `host:port` through the SOCKS5 proxy at `proxy`.
pub async fn connect(
    proxy: SocketAddr,
    host: &str,
    port: u16,
    isolation: Option<&str>,
) -> io::Result<TcpStream> {
    tokio::time::timeout(CONNECT_TIMEOUT, handshake(proxy, host, port, isolation))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "SOCKS proxy timed out"))?
}

async fn handshake(
    proxy: SocketAddr,
    host: &str,
    port: u16,
    isolation: Option<&str>,
) -> io::Result<TcpStream> {
    // A literal address is still sent as a name: the proxy decides, never us.
    if host.is_empty() || host.len() > 255 {
        return Err(invalid("host name length"));
    }
    if let Some(i) = isolation
        && (i.is_empty() || i.len() > 255)
    {
        return Err(invalid("isolation value length"));
    }
    let mut s = TcpStream::connect(proxy).await?;
    s.set_nodelay(true)?;

    let method = if isolation.is_some() {
        USER_PASS
    } else {
        NO_AUTH
    };
    s.write_all(&[VERSION, 1, method]).await?;
    let mut reply = [0u8; 2];
    s.read_exact(&mut reply).await?;
    if reply[0] != VERSION {
        return Err(invalid("not a SOCKS5 proxy"));
    }
    match (reply[1], isolation) {
        (m, _) if m == NO_ACCEPTABLE => return Err(refused("no acceptable method")),
        (NO_AUTH, None) => {}
        (USER_PASS, Some(i)) => {
            let mut auth = Vec::with_capacity(3 + 2 * i.len());
            auth.extend_from_slice(&[1, i.len() as u8]);
            auth.extend_from_slice(i.as_bytes());
            auth.push(i.len() as u8);
            auth.extend_from_slice(i.as_bytes());
            s.write_all(&auth).await?;
            s.read_exact(&mut reply).await?;
            if reply != [1, 0] {
                return Err(refused("authentication"));
            }
        }
        _ => return Err(invalid("method we did not offer")),
    }

    let mut req = Vec::with_capacity(7 + host.len());
    req.extend_from_slice(&[VERSION, CONNECT, 0, ATYP_DOMAIN, host.len() as u8]);
    req.extend_from_slice(host.as_bytes());
    req.extend_from_slice(&port.to_be_bytes());
    s.write_all(&req).await?;

    let mut head = [0u8; 4];
    s.read_exact(&mut head).await?;
    if head[0] != VERSION {
        return Err(invalid("reply version"));
    }
    if head[1] != 0 {
        return Err(refused(match head[1] {
            1 => "general failure",
            2 => "not allowed by ruleset",
            3 => "network unreachable",
            4 => "host unreachable",
            5 => "connection refused",
            6 => "TTL expired",
            7 => "command not supported",
            8 => "address type not supported",
            _ => "unknown error",
        }));
    }
    // The bound address: read and ignored.
    let skip = match head[3] {
        ATYP_IPV4 => 4,
        ATYP_IPV6 => 16,
        ATYP_DOMAIN => {
            let mut n = [0u8; 1];
            s.read_exact(&mut n).await?;
            usize::from(n[0])
        }
        _ => return Err(invalid("bound address type")),
    };
    let mut rest = vec![0u8; skip + 2];
    s.read_exact(&mut rest).await?;
    Ok(s)
}

fn invalid(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("SOCKS: {what}"))
}

fn refused(what: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::ConnectionRefused,
        format!("SOCKS proxy: {what}"),
    )
}

/// The first of Tor's usual ports (9050 for the daemon, 9150 for Tor Browser)
/// that accepts a connection on this machine.
pub async fn detect_tor() -> Option<SocketAddr> {
    for port in [9050u16, 9150] {
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        if let Ok(Ok(_)) =
            tokio::time::timeout(Duration::from_secs(2), TcpStream::connect(addr)).await
        {
            return Some(addr);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    /// One SOCKS5 exchange as a proxy sees it: returns the bytes it was sent.
    async fn proxy_once(listener: TcpListener, method: u8, status: u8) -> Vec<u8> {
        let (mut s, _) = listener.accept().await.unwrap();
        let mut seen = Vec::new();
        let mut greet = [0u8; 3];
        s.read_exact(&mut greet).await.unwrap();
        seen.extend_from_slice(&greet);
        s.write_all(&[5, method]).await.unwrap();
        if method == USER_PASS {
            let mut b = [0u8; 2];
            s.read_exact(&mut b).await.unwrap();
            let mut user = vec![0u8; b[1] as usize + 1];
            s.read_exact(&mut user).await.unwrap();
            let mut pass = vec![0u8; *user.last().unwrap() as usize];
            s.read_exact(&mut pass).await.unwrap();
            seen.extend_from_slice(&b);
            seen.extend_from_slice(&user);
            seen.extend_from_slice(&pass);
            s.write_all(&[1, 0]).await.unwrap();
        }
        let mut head = [0u8; 5];
        s.read_exact(&mut head).await.unwrap();
        let mut name = vec![0u8; head[4] as usize + 2];
        s.read_exact(&mut name).await.unwrap();
        seen.extend_from_slice(&head);
        seen.extend_from_slice(&name);
        s.write_all(&[5, status, 0, 1, 0, 0, 0, 0, 0, 0])
            .await
            .unwrap();
        seen
    }

    #[tokio::test]
    async fn names_the_host_and_never_resolves_it() {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let proxy = tokio::spawn(proxy_once(l, NO_AUTH, 0));
        connect(addr, "example.onion", 80, None).await.unwrap();
        let mut want = vec![5, 1, 0, 5, 1, 0, 3, 13];
        want.extend_from_slice(b"example.onion");
        want.extend_from_slice(&80u16.to_be_bytes());
        assert_eq!(proxy.await.unwrap(), want);
    }

    #[tokio::test]
    async fn isolation_is_the_user_name_and_password() {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let proxy = tokio::spawn(proxy_once(l, USER_PASS, 0));
        connect(addr, "h", 443, Some("room-a")).await.unwrap();
        let seen = proxy.await.unwrap();
        assert_eq!(&seen[..3], &[5, 1, USER_PASS]);
        assert_eq!(&seen[3..18], b"\x01\x06room-a\x06room-a");
    }

    #[tokio::test]
    async fn a_refusal_is_an_error() {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(proxy_once(l, NO_AUTH, 4));
        let err = connect(addr, "h", 1, None).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::ConnectionRefused);
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            let mut g = [0u8; 3];
            s.read_exact(&mut g).await.unwrap();
            s.write_all(&[5, NO_ACCEPTABLE]).await.unwrap();
        });
        assert!(connect(addr, "h", 1, None).await.is_err());
        assert!(connect(addr, &"x".repeat(256), 1, None).await.is_err());
    }
}
