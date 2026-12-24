//! What a side of a TLS connection needs: the server's certificate and key, and whom the client trusts.
//!
//! There is no way to trust any certificate. A client trusts what the operating system trusts, and the authorities of one
//! more file if it is given one, or else exactly one certificate, by its fingerprint.

use std::cell::Cell;
use std::fmt;
use std::fs;
use std::path::Path;
use std::str::FromStr;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::Resumption;
use rustls::crypto::{self, CryptoProvider};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::server::NoServerSessionStorage;
use rustls::{
    CertificateError, ClientConfig, ClientConnection, DigitallySignedStruct, DistinguishedName, ServerConfig, ServerConnection,
    SignatureScheme,
};
use rustls_platform_verifier::Verifier;

use crate::NetError;

/// Why a server's certificate was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CertificateFault {
    /// Its time is over, or has not begun.
    Expired,
    /// It is for another host.
    WrongName,
    /// No authority that this client trusts issued it.
    UnknownIssuer,
    Revoked,
    /// It is not the pinned certificate.
    NotPinned,
    Other(String),
}

impl fmt::Display for CertificateFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CertificateFault::Expired => write!(f, "it has expired or is not valid yet"),
            CertificateFault::WrongName => write!(f, "it is not for this host name"),
            CertificateFault::UnknownIssuer => write!(f, "its issuer is not trusted"),
            CertificateFault::Revoked => write!(f, "it was revoked"),
            CertificateFault::NotPinned => write!(f, "it is not the pinned one"),
            CertificateFault::Other(why) => write!(f, "{why}"),
        }
    }
}

impl From<CertificateError> for CertificateFault {
    fn from(e: CertificateError) -> Self {
        match e {
            CertificateError::Expired
            | CertificateError::ExpiredContext { .. }
            | CertificateError::NotValidYet
            | CertificateError::NotValidYetContext { .. } => CertificateFault::Expired,
            CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. } => CertificateFault::WrongName,
            CertificateError::UnknownIssuer => CertificateFault::UnknownIssuer,
            CertificateError::Revoked => CertificateFault::Revoked,
            // Only the verifier of a pin says this.
            CertificateError::ApplicationVerificationFailure => CertificateFault::NotPinned,
            other => {
                let why = other.to_string();
                // The Windows verifier gives a chain that ends before any root as the text of CERT_E_CHAINING, which is in
                // the system's language but for its number.
                if why.contains("-2146762486") {
                    CertificateFault::UnknownIssuer
                } else {
                    CertificateFault::Other(why)
                }
            }
        }
    }
}

/// The SHA-256 of a certificate in DER. It is written in hexadecimal, and read with or without colons between the bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fingerprint([u8; 32]);

impl Fingerprint {
    fn of(certificate: &CertificateDer<'_>) -> Self {
        let digest = ring::digest::digest(&ring::digest::SHA256, certificate);
        let mut bytes = [0; 32];
        bytes.copy_from_slice(digest.as_ref());
        Self(bytes)
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, byte) in self.0.iter().enumerate() {
            write!(f, "{}{byte:02X}", if i > 0 { ":" } else { "" })?;
        }
        Ok(())
    }
}

impl FromStr for Fingerprint {
    type Err = NetError;

    fn from_str(text: &str) -> Result<Self, NetError> {
        let wrong = || NetError::TlsConfig(format!("{text}: not a SHA-256 fingerprint, which is 64 hexadecimal digits"));
        let digits: Vec<u8> = text
            .chars()
            .filter(|c| *c != ':')
            .map(|c| c.to_digit(16).and_then(|digit| u8::try_from(digit).ok()))
            .collect::<Option<_>>()
            .ok_or_else(wrong)?;
        let mut bytes = [0; 32];
        if digits.len() != 2 * bytes.len() {
            return Err(wrong());
        }
        for (byte, pair) in bytes.iter_mut().zip(digits.chunks_exact(2)) {
            *byte = pair[0] << 4 | pair[1];
        }
        Ok(Self(bytes))
    }
}

/// The server's certificate chain and private key. One acceptor serves every connection, by reference, and its certificate can
/// be replaced while it does: a handshake that starts later gets the new one, and a connection that is open keeps going.
pub struct TlsAcceptor {
    identity: RwLock<Identity>,
}

#[derive(Clone)]
struct Identity {
    config: Arc<ServerConfig>,
    fingerprint: Fingerprint,
}

impl fmt::Debug for TlsAcceptor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TlsAcceptor").field("fingerprint", &self.fingerprint()).finish_non_exhaustive()
    }
}

impl TlsAcceptor {
    /// Reads the certificate chain, the server's own certificate first, and its private key (PKCS#8, PKCS#1 or SEC1, not
    /// encrypted) from PEM files. They may be the same file.
    pub fn from_pem_files(certificates: impl AsRef<Path>, key: impl AsRef<Path>) -> Result<Self, NetError> {
        Ok(Self { identity: RwLock::new(Identity::read(certificates.as_ref(), key.as_ref())?) })
    }

    /// As `from_pem_files`, from the contents of the files.
    pub fn from_pem(certificates: &[u8], key: &[u8]) -> Result<Self, NetError> {
        Ok(Self { identity: RwLock::new(Identity::parse(certificates, key)?) })
    }

    /// Replaces the certificate and key with those of the files. On an error the ones in use stay.
    pub fn reload_pem_files(&self, certificates: impl AsRef<Path>, key: impl AsRef<Path>) -> Result<(), NetError> {
        self.replace(Identity::read(certificates.as_ref(), key.as_ref())?);
        Ok(())
    }

    /// As `reload_pem_files`, from the contents of the files.
    pub fn reload_pem(&self, certificates: &[u8], key: &[u8]) -> Result<(), NetError> {
        self.replace(Identity::parse(certificates, key)?);
        Ok(())
    }

    /// The fingerprint of the server's own certificate, for a client to pin.
    pub fn fingerprint(&self) -> Fingerprint {
        self.identity().fingerprint
    }

    fn replace(&self, identity: Identity) {
        *self.identity.write().unwrap_or_else(PoisonError::into_inner) = identity;
    }

    fn identity(&self) -> Identity {
        self.identity.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub(crate) fn connection(&self) -> Result<ServerConnection, NetError> {
        ServerConnection::new(self.identity().config).map_err(|e| NetError::Tls(e.to_string()))
    }
}

impl Identity {
    fn read(certificates: &Path, key: &Path) -> Result<Self, NetError> {
        Self::parse(&read(certificates)?, &read(key)?)
            .map_err(|e| in_file(&format!("{}, {}", certificates.display(), key.display()), e))
    }

    fn parse(certificates: &[u8], key: &[u8]) -> Result<Self, NetError> {
        let chain = certificates_in(certificates)?;
        let fingerprint = Fingerprint::of(&chain[0]);
        // The parser's errors quote the lines they stop at, which here are of the key: they are not repeated.
        let key = PrivateKeyDer::from_pem_slice(key)
            .map_err(|_| NetError::TlsConfig("no private key in PEM (PKCS#8, PKCS#1 or SEC1, not encrypted)".to_string()))?;
        let mut config = ServerConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .map_err(config_error)?
            .with_no_client_auth()
            .with_single_cert(chain, key)
            .map_err(|e| match e {
                rustls::Error::InconsistentKeys(_) => {
                    NetError::TlsConfig("the private key is not that of the first certificate".to_string())
                }
                other => config_error(other),
            })?;
        // A connection lasts, so there is little to win from resuming one, and each handshake then uses the certificate of
        // its time.
        config.session_storage = Arc::new(NoServerSessionStorage {});
        config.send_tls13_tickets = 0;
        Ok(Self { config: Arc::new(config), fingerprint })
    }
}

/// Whom a client trusts. It is made once and cloned for each connection, which is cheap.
#[derive(Clone)]
pub struct TlsConnector {
    config: Arc<ClientConfig>,
}

impl fmt::Debug for TlsConnector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TlsConnector").finish_non_exhaustive()
    }
}

impl TlsConnector {
    /// Trusts the authorities that the operating system trusts and, if a PEM file is given, those in it too. The server's
    /// certificate has to be for the host that the client connects to.
    ///
    /// What decides depends on the system (`rustls-platform-verifier`). On Windows and macOS it is the system's own verifier,
    /// not a copy of its list of roots: Windows fetches a root only when a certificate first needs it, so the list on disk is
    /// not whole, and a copy knows of no revocation or policy. That verifier may use the network, on Windows for at most a few
    /// times its limit of 10 seconds, which the deadline of the handshake does not count (see `Link::connect_to`). On Linux
    /// and other Unix systems it is rustls's own verifier (webpki) over the CA files of the system: it checks no revocation,
    /// and with no CA file installed and none given here this is `NetError::TlsConfig`.
    pub fn new(extra_authorities: Option<&Path>) -> Result<Self, NetError> {
        match extra_authorities {
            None => Self::trusting(Vec::new()),
            Some(path) => {
                Self::with_authorities_pem(&read(path)?).map_err(|e| in_file(&path.display().to_string(), e))
            }
        }
    }

    /// As `new`, with the contents of the file.
    pub fn with_authorities_pem(extra_authorities: &[u8]) -> Result<Self, NetError> {
        Self::trusting(certificates_in(extra_authorities)?)
    }

    fn trusting(extra: Vec<CertificateDer<'static>>) -> Result<Self, NetError> {
        let verifier = if extra.is_empty() {
            Verifier::new(provider())
        } else {
            Verifier::new_with_extra_roots(extra, provider())
        };
        Self::verified_by(Arc::new(verifier.map_err(config_error)?))
    }

    /// Trusts the one certificate with this fingerprint, and no other. The server proves that it holds its key, and nothing
    /// else is asked of it: no authority, host name or dates. A server that gets a new certificate needs a new pin.
    pub fn pinned(fingerprint: Fingerprint) -> Result<Self, NetError> {
        Self::verified_by(Arc::new(PinVerifier { fingerprint, provider: provider() }))
    }

    pub(crate) fn verified_by(verifier: Arc<dyn ServerCertVerifier>) -> Result<Self, NetError> {
        let mut config = ClientConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .map_err(config_error)?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Timed(verifier)))
            .with_no_client_auth();
        // A resumed connection would skip the verification.
        config.resumption = Resumption::disabled();
        Ok(Self { config: Arc::new(config) })
    }

    pub(crate) fn connection(&self, name: ServerName<'static>) -> Result<ClientConnection, NetError> {
        ClientConnection::new(Arc::clone(&self.config), name).map_err(|e| NetError::Tls(e.to_string()))
    }
}

thread_local! {
    /// The time that this thread has spent verifying certificates since `take_verification_time`. A verifier is called by
    /// the thread that reads the connection, which finds here how long of that was its own.
    static VERIFYING: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

pub(crate) fn take_verification_time() -> Duration {
    VERIFYING.take()
}

/// A verifier that keeps the time it takes, and is otherwise the one it wraps.
#[derive(Debug)]
struct Timed(Arc<dyn ServerCertVerifier>);

impl ServerCertVerifier for Timed {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let started = Instant::now();
        let verified = self.0.verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now);
        VERIFYING.set(VERIFYING.get() + started.elapsed());
        verified
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls12_signature(message, cert, signature)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls13_signature(message, cert, signature)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_verify_schemes()
    }

    fn requires_raw_public_keys(&self) -> bool {
        self.0.requires_raw_public_keys()
    }

    fn root_hint_subjects(&self) -> Option<&[DistinguishedName]> {
        self.0.root_hint_subjects()
    }
}

#[derive(Debug)]
struct PinVerifier {
    fingerprint: Fingerprint,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if Fingerprint::of(end_entity) == self.fingerprint {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(CertificateError::ApplicationVerificationFailure.into())
        }
    }

    // The two below are what ties the certificate to the peer: it signs the handshake with the certificate's key.
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        crypto::verify_tls12_signature(message, cert, signature, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        crypto::verify_tls13_signature(message, cert, signature, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

/// The provider is always named, never the process's default one: other crates may turn on another provider, or set it.
// Deprecated for its lack of post-quantum key exchange, which only aws-lc-rs has.
#[allow(deprecated)]
fn provider() -> Arc<CryptoProvider> {
    Arc::new(crypto::ring::default_provider())
}

fn read(path: &Path) -> Result<Vec<u8>, NetError> {
    fs::read(path).map_err(|e| NetError::TlsConfig(format!("{}: {e}", path.display())))
}

/// The certificates of a PEM file, of which there is at least one.
fn certificates_in(pem: &[u8]) -> Result<Vec<CertificateDer<'static>>, NetError> {
    // The parser's errors quote the file, which may hold the key as well.
    let found: Vec<_> = CertificateDer::pem_slice_iter(pem)
        .collect::<Result<_, _>>()
        .map_err(|_| NetError::TlsConfig("the certificates are not valid PEM".to_string()))?;
    if found.is_empty() {
        return Err(NetError::TlsConfig("no certificate in PEM".to_string()));
    }
    Ok(found)
}

fn config_error(e: rustls::Error) -> NetError {
    NetError::TlsConfig(e.to_string())
}

fn in_file(file: &str, e: NetError) -> NetError {
    match e {
        NetError::TlsConfig(why) => NetError::TlsConfig(format!("{file}: {why}")),
        other => other,
    }
}
