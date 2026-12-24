//! Where a client connects to, as a person writes it.

use std::fmt;
use std::net::SocketAddr;
use std::str::FromStr;

use rustls::pki_types::ServerName;

use crate::NetError;

/// A server's host and port, and whether it is spoken to over TLS. It is read from `wss://host:port`, `ws://host:port`, or
/// `host:port`, which is the same as `ws://`. An IPv6 address goes in brackets. With a scheme the port may be left out, and is
/// then the scheme's own (443 or 80).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    /// With no brackets around an IPv6 address.
    host: String,
    port: u16,
    secure: bool,
}

impl Endpoint {
    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Whether this is `wss://`, which needs a `TlsConnector`.
    pub fn is_secure(&self) -> bool {
        self.secure
    }

    /// The name that the server's certificate has to be for.
    pub(crate) fn server_name(&self) -> Result<ServerName<'static>, NetError> {
        ServerName::try_from(self.host.clone())
            .map_err(|_| NetError::Address(format!("{}: neither a host name nor an address", self.host)))
    }
}

impl From<SocketAddr> for Endpoint {
    fn from(addr: SocketAddr) -> Self {
        Self { host: addr.ip().to_string(), port: addr.port(), secure: false }
    }
}

impl fmt::Display for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let scheme = if self.secure { "wss" } else { "ws" };
        if self.host.contains(':') {
            write!(f, "{scheme}://[{}]:{}", self.host, self.port)
        } else {
            write!(f, "{scheme}://{}:{}", self.host, self.port)
        }
    }
}

impl FromStr for Endpoint {
    type Err = NetError;

    fn from_str(text: &str) -> Result<Self, NetError> {
        let wrong = |why: &str| NetError::Address(format!("{text}: {why}"));
        let (secure, default_port, rest) = match text.split_once("://") {
            None => (false, None, text),
            Some((scheme, rest)) if scheme.eq_ignore_ascii_case("ws") => (false, Some(80), rest),
            Some((scheme, rest)) if scheme.eq_ignore_ascii_case("wss") => (true, Some(443), rest),
            Some(_) => return Err(wrong("only ws:// and wss:// are known")),
        };
        let rest = rest.strip_suffix('/').unwrap_or(rest);
        let (host, port) = match rest.strip_prefix('[') {
            Some(rest) => {
                let (host, after) = rest.split_once(']').ok_or_else(|| wrong("a [ with no ]"))?;
                match after.strip_prefix(':') {
                    Some(port) => (host, Some(port)),
                    None if after.is_empty() => (host, None),
                    None => return Err(wrong("something other than a port after the address")),
                }
            }
            None => match rest.split_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (rest, None),
            },
        };
        let port = match port {
            Some(port) => port.parse().map_err(|_| wrong("the port is not a number from 0 to 65535"))?,
            None => default_port.ok_or_else(|| wrong("no port"))?,
        };
        let endpoint = Self { host: host.to_string(), port, secure };
        endpoint.server_name().map_err(|_| wrong("neither a host name nor an address"))?;
        Ok(endpoint)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_endpoint_is_read_and_written() {
        for (text, host, port, secure, written) in [
            ("127.0.0.1:7878", "127.0.0.1", 7878, false, "ws://127.0.0.1:7878"),
            ("ws://localhost:1/", "localhost", 1, false, "ws://localhost:1"),
            ("wss://app.example.com:7878", "app.example.com", 7878, true, "wss://app.example.com:7878"),
            ("WSS://app.example.com", "app.example.com", 443, true, "wss://app.example.com:443"),
            ("ws://host", "host", 80, false, "ws://host:80"),
            ("wss://[::1]:7878", "::1", 7878, true, "wss://[::1]:7878"),
            ("[::1]:7878", "::1", 7878, false, "ws://[::1]:7878"),
        ] {
            let endpoint: Endpoint = text.parse().unwrap_or_else(|e| panic!("{text}: {e}"));
            assert_eq!((endpoint.host(), endpoint.port(), endpoint.is_secure()), (host, port, secure), "{text}");
            assert_eq!(endpoint.to_string(), written);
        }
    }

    #[test]
    fn what_is_no_endpoint_is_refused() {
        for text in [
            "",
            "host",
            "https://host:1",
            "wss://",
            "wss://:1",
            "wss://host:99999",
            "wss://host:1/path",
            "wss://user@host:1",
            "wss://ho st:1",
            "::1:7878",
            "[::1:7878",
            "[::1]7878",
        ] {
            assert!(text.parse::<Endpoint>().is_err(), "{text:?} was taken");
        }
    }
}
