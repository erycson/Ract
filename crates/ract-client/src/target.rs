//! Which server a client connects to, and how it knows it.

use std::net::SocketAddr;

use ract_net::{Endpoint, Link, NetError, TlsConnector};

/// The server's address, and for `wss://` whom to trust.
#[derive(Debug, Clone)]
pub struct Target {
    endpoint: Endpoint,
    tls: Option<TlsConnector>,
}

impl Target {
    /// `tls` says whom to trust. Without it a `wss://` server is one that the system trusts. It is an error for `ws://`,
    /// where it would protect nothing.
    pub fn new(endpoint: Endpoint, tls: Option<TlsConnector>) -> Result<Self, String> {
        let tls = match (endpoint.is_secure(), tls) {
            (true, None) => Some(TlsConnector::new(None).map_err(|e| e.to_string())?),
            (false, Some(_)) => {
                return Err(format!("{endpoint} is without TLS, so no certificate is checked: use wss://"));
            }
            (_, tls) => tls,
        };
        Ok(Self { endpoint, tls })
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    pub(crate) fn connect(&self) -> Result<Link, NetError> {
        Link::connect_to(&self.endpoint, self.tls.as_ref())
    }
}

/// A server without TLS.
impl From<SocketAddr> for Target {
    fn from(addr: SocketAddr) -> Self {
        Self { endpoint: addr.into(), tls: None }
    }
}
