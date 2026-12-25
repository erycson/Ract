//! Where a client connects to, as a person writes it.

use std::borrow::Cow;
use std::fmt;
use std::net::{IpAddr, Ipv6Addr, SocketAddr, SocketAddrV6, ToSocketAddrs};
use std::str::FromStr;

use rustls::pki_types::ServerName;

use crate::NetError;

/// A server's host and port, and whether it is spoken to over TLS. It is read from `wss://host:port`, `ws://host:port`, or
/// `host:port`, which is the same as `ws://`. An IPv6 address goes in brackets, with its zone after a `%` if it has one, as
/// a link-local address does: the number of the interface, `[fe80::1%3]:7878`, or its name, `[fe80::1%eth0]:7878`. On Windows
/// that is the name it is shown with, `[fe80::1%Ethernet 3]:7878`, or the one that the system made for it, `ethernet_32769`.
/// With a scheme the port may be left out, and is then the scheme's own (443 or 80).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    /// With no brackets around an IPv6 address, and with its zone.
    host: String,
    port: u16,
    secure: bool,
    /// The address itself, if `host` is one and not a name: what a `SocketAddr` holds is not all in its text.
    addr: Option<SocketAddr>,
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

    /// Whether this is this machine itself, so that nothing sent to it is on a network: a loopback address, or `localhost`.
    /// Another name is not, whatever it resolves to.
    pub fn is_loopback(&self) -> bool {
        match self.addr {
            Some(addr) => addr.ip().to_canonical().is_loopback(),
            None => self.host.eq_ignore_ascii_case("localhost"),
        }
    }

    /// Where to connect to: the address that was given, or those of the host name. The name of a zone is looked up each time, as
    /// the number behind it may change.
    pub(crate) fn addresses(&self) -> Result<Vec<SocketAddr>, NetError> {
        if let Some(addr) = self.addr {
            return Ok(vec![addr]);
        }
        // The system's resolver does not take the names of zones on every system.
        if let Some((ip, zone)) = self.host.split_once('%') {
            if let Ok(ip) = ip.parse() {
                let index = interface(zone).ok_or_else(|| {
                    NetError::Address(format!("{}: this machine has no network interface {zone:?}", self.host))
                })?;
                return Ok(vec![SocketAddrV6::new(ip, self.port, 0, index).into()]);
            }
        }
        Ok((self.host.as_str(), self.port).to_socket_addrs()?.collect())
    }

    /// What the WebSocket handshake asks for.
    pub(crate) fn request_url(&self) -> String {
        let host = self.host_without_zone().to_string();
        format!("{}/", Self { host, ..self.clone() })
    }

    /// The host as others know it: a zone names an interface of this machine.
    fn host_without_zone(&self) -> &str {
        match self.host.split_once('%') {
            Some((ip, _)) if is_ipv6(&self.host) => ip,
            _ => &self.host,
        }
    }

    /// The name that the server's certificate has to be for.
    pub(crate) fn server_name(&self) -> Result<ServerName<'static>, NetError> {
        ServerName::try_from(self.host_without_zone().to_string())
            .map_err(|_| NetError::Address(format!("{}: neither a host name nor an address", self.host)))
    }
}

/// `text` as an error may repeat it: with `***` for all that is before its last `@`, but the scheme. A password may hold
/// any character, and an error ends up in a log.
fn without_userinfo(text: &str) -> Cow<'_, str> {
    let Some((before, after)) = text.rsplit_once('@') else {
        return Cow::Borrowed(text);
    };
    match before.split_once("://") {
        Some((scheme, _)) if scheme.bytes().all(|byte| byte.is_ascii_alphabetic()) => {
            Cow::Owned(format!("{scheme}://***@{after}"))
        }
        _ => Cow::Owned(format!("***@{after}")),
    }
}

/// Whether `zone` may be what follows the `%` of an IPv6 address: the number of an interface, or its name, which on Windows is
/// what a person has called it, such as `vEthernet (Default Switch)`.
fn is_zone(zone: &str) -> bool {
    !zone.is_empty() && zone.trim() == zone && !zone.chars().any(|c| c.is_control() || matches!(c, '%' | '[' | ']'))
}

/// The number of this machine's network interface that is called `name`.
#[cfg(windows)]
fn interface(name: &str) -> Option<u32> {
    use windows::core::{HSTRING, PCSTR};
    use windows::Win32::NetworkManagement::IpHelper::{
        if_nametoindex, ConvertInterfaceAliasToLuid, ConvertInterfaceLuidToIndex,
    };
    use windows::Win32::NetworkManagement::Ndis::NET_LUID_LH;

    let (mut luid, mut index) = (NET_LUID_LH::default(), 0);
    // SAFETY: the name outlives the call, and what the calls write to is this function's own.
    let shown = unsafe {
        ConvertInterfaceAliasToLuid(&HSTRING::from(name), &mut luid).is_ok()
            && ConvertInterfaceLuidToIndex(&luid, &mut index).is_ok()
    };
    if !shown {
        let name = std::ffi::CString::new(name).ok()?;
        // SAFETY: the name ends in a zero, and outlives the call.
        index = unsafe { if_nametoindex(PCSTR(name.as_ptr().cast())) };
    }
    (index != 0).then_some(index)
}

#[cfg(unix)]
fn interface(name: &str) -> Option<u32> {
    extern "C" {
        fn if_nametoindex(name: *const std::ffi::c_char) -> std::ffi::c_uint;
    }
    let name = std::ffi::CString::new(name).ok()?;
    // SAFETY: the name ends in a zero, and outlives the call.
    let index = unsafe { if_nametoindex(name.as_ptr()) };
    (index != 0).then_some(index)
}

/// Whether `host` is an IPv6 address, with or without a zone.
fn is_ipv6(host: &str) -> bool {
    let (ip, zone) = host.split_once('%').map_or((host, None), |(ip, zone)| (ip, Some(zone)));
    ip.parse::<Ipv6Addr>().is_ok() && zone.is_none_or(is_zone)
}

/// The address that `host` is, if it is one whose zone, if any, is a number.
fn literal(host: &str, port: u16) -> Option<SocketAddr> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Some(SocketAddr::new(ip, port));
    }
    let (ip, zone) = host.split_once('%')?;
    Some(SocketAddrV6::new(ip.parse().ok()?, port, 0, zone.parse().ok()?).into())
}

impl From<SocketAddr> for Endpoint {
    fn from(addr: SocketAddr) -> Self {
        let host = match addr {
            SocketAddr::V6(v6) if v6.scope_id() != 0 => format!("{}%{}", v6.ip(), v6.scope_id()),
            _ => addr.ip().to_string(),
        };
        Self { host, port: addr.port(), secure: false, addr: Some(addr) }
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
        let wrong = |why: &str| NetError::Address(format!("{}: {why}", without_userinfo(text)));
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
                if !is_ipv6(host) {
                    return Err(wrong("something other than an IPv6 address in [ ]"));
                }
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
            // `parse` alone would take a sign.
            Some(port) => Some(port)
                .filter(|port| port.bytes().all(|byte| byte.is_ascii_digit()))
                .and_then(|port| port.parse().ok())
                .ok_or_else(|| wrong("the port is not a number from 0 to 65535"))?,
            None => default_port.ok_or_else(|| wrong("no port"))?,
        };
        let endpoint = Self { host: host.to_string(), port, secure, addr: literal(host, port) };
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
    fn a_link_local_address_keeps_its_zone() {
        let addr: SocketAddr = "[fe80::1%3]:7878".parse().unwrap();
        let given = Endpoint::from(addr);
        assert_eq!(given.addresses().unwrap(), [addr]);
        assert_eq!((given.host(), given.to_string().as_str()), ("fe80::1%3", "ws://[fe80::1%3]:7878"));
        for text in ["[fe80::1%3]:7878", "ws://[fe80::1%3]:7878/"] {
            let read: Endpoint = text.parse().unwrap_or_else(|e| panic!("{text}: {e}"));
            assert_eq!(read, given, "{text}");
            assert_eq!(read.addresses().unwrap(), [addr]);
        }
        // A zone may be the name of an interface, which the system knows.
        let named: Endpoint = "wss://[fe80::1%eth0]:1".parse().unwrap();
        assert_eq!(named.host(), "fe80::1%eth0");
        let shown: Endpoint = "[fe80::1%vEthernet (Default Switch)]:1".parse().unwrap();
        assert_eq!(shown.host(), "fe80::1%vEthernet (Default Switch)");
        let error = "[fe80::1%no such 7]:1".parse::<Endpoint>().unwrap().addresses().unwrap_err().to_string();
        assert!(error.contains("no network interface \"no such 7\""), "{error}");
        // The certificate is for the address: the zone means something only on this machine. So does the request.
        assert_eq!(named.server_name().unwrap(), ServerName::try_from("fe80::1").unwrap());
        assert_eq!(named.request_url(), "wss://[fe80::1]:1/");
        assert_eq!(given.request_url(), "ws://[fe80::1]:7878/");
    }

    #[test]
    fn an_error_does_not_repeat_a_password() {
        for text in [
            "wss://user:s3cret@host:1",
            "user:s3cret@host:1",
            "wss://s3cret@host",
            "https://user:s3cret@host:1",
            "wss://user:s3@cret@host:1",
            "wss://user:s3cret/x@host:1",
            "user:s3cret://x@host:1",
        ] {
            let said = text.parse::<Endpoint>().expect_err(text);
            let said = format!("{said} {said:?}");
            assert!(!said.contains("s3") && !said.contains("cret") && !said.contains("user"), "{text}: {said}");
            assert!(said.contains("***@host"), "{said}");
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
            "host:+80",
            "host:-0",
            "host:",
            "[example.com]:1",
            "[127.0.0.1]:1",
            "[::1%]:1",
            "[::1% 3]:1",
            "host%3:1",
        ] {
            assert!(text.parse::<Endpoint>().is_err(), "{text:?} was taken");
        }
    }

    #[test]
    fn loopback_is_an_address_of_this_machine_and_the_name_for_it() {
        for text in ["127.0.0.1:1", "ws://127.8.9.1:1", "wss://[::1]:1", "[::ffff:127.0.0.1]:1", "LocalHost:1"] {
            assert!(text.parse::<Endpoint>().unwrap().is_loopback(), "{text}");
        }
        for text in ["0.0.0.0:1", "192.168.0.1:1", "[fe80::1%3]:1", "127.0.0.1.example.com:1", "localhost.example.com:1"] {
            assert!(!text.parse::<Endpoint>().unwrap().is_loopback(), "{text}");
        }
    }
}
