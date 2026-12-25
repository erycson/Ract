//! Which server a client connects to, and how it knows it.

use std::fmt;
use std::net::SocketAddr;
use std::path::Path;

use ract_net::{Endpoint, Link, NetError, TlsConnector};

/// What tells a server who its client is. It goes in the `Authorization` header of the handshake, and is in no error or `Debug`.
#[derive(Clone)]
pub struct Credential(String);

impl fmt::Debug for Credential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Credential(..)")
    }
}

impl Credential {
    /// The spaces and line ends around `text` are not part of the credential.
    pub fn new(text: &str) -> Result<Self, String> {
        let text = text.trim_start_matches('\u{feff}').trim();
        if text.is_empty() {
            return Err("the credential is empty".to_string());
        }
        if !text.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err("a credential is one word of ASCII letters, digits and signs".to_string());
        }
        Ok(Self(text.to_string()))
    }

    /// The credential that is all there is in a file.
    pub fn from_file(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::new(&text).map_err(|e| format!("{}: {e}", path.display()))
    }
}

/// The server's address, and for `wss://` whom to trust.
#[derive(Debug, Clone)]
pub struct Target {
    endpoint: Endpoint,
    tls: Option<TlsConnector>,
    credential: Option<Credential>,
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
        Ok(Self { endpoint, tls, credential: None })
    }

    /// Sends `credential` to the server. It has to be over TLS or on this machine, unless `over_plain` lets anyone on the
    /// network read it.
    pub fn with_credential(self, credential: Credential, over_plain: bool) -> Result<Self, String> {
        if !self.endpoint.is_secure() && !self.endpoint.is_loopback() && !over_plain {
            return Err(format!(
                "{} is without TLS, so the credential would cross the network unprotected: use wss://, or --auth-over-plain \
                 to send it all the same",
                self.endpoint
            ));
        }
        Ok(Self { credential: Some(credential), ..self })
    }

    pub(crate) fn has_credential(&self) -> bool {
        self.credential.is_some()
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    pub(crate) fn connect(&self) -> Result<Link, NetError> {
        match &self.credential {
            Some(Credential(secret)) => {
                let bearer = format!("Bearer {secret}");
                Link::connect_with(&self.endpoint, self.tls.as_ref(), &[("Authorization", &bearer)])
            }
            None => Link::connect_to(&self.endpoint, self.tls.as_ref()),
        }
    }
}

/// A server without TLS.
impl From<SocketAddr> for Target {
    fn from(addr: SocketAddr) -> Self {
        Self { endpoint: addr.into(), tls: None, credential: None }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_credential_goes_only_where_nobody_else_reads_it() {
        let target = |text: &str| Target::new(text.parse().unwrap(), None).unwrap();
        let secret = || Credential::new("hush\r\n").unwrap();
        for safe in ["wss://example.com:1", "ws://127.0.0.1:1", "localhost:1", "ws://[::1]:1"] {
            assert!(target(safe).with_credential(secret(), false).is_ok(), "{safe}");
        }
        for open in ["ws://example.com:1", "192.168.0.1:1"] {
            let error = target(open).with_credential(secret(), false).unwrap_err();
            assert!(error.contains("--auth-over-plain") && !error.contains("hush"), "{error}");
            let sent = target(open).with_credential(secret(), true).unwrap();
            assert!(!format!("{sent:?}").contains("hush"), "{sent:?}");
        }
        for unusable in ["", " \n", "hush hush", "hush\nhush", "h\u{fc}sh-hush"] {
            assert!(!Credential::new(unusable).unwrap_err().contains("hush"));
        }
    }
}
