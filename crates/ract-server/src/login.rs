//! The login service of `Auth::Url`: it is asked whose a credential is.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::Deserialize;
use ureq::http::{HeaderValue, Uri};

use crate::access::Denied;
use crate::auth::{hash, is_user, Hash};

/// How long the service has to answer.
const TIMEOUT: Duration = Duration::from_secs(5);
/// How long an answer that a credential is somebody's is kept, so that a client that reconnects does not ask again.
const KEEP: Duration = Duration::from_secs(60);
/// The most answers kept.
const MAX_KEPT: usize = 1024;
/// The most bytes of an answer that are read.
const MAX_ANSWER: u64 = 64 << 10;

/// What the service answers with a 200. It may say more, which is not looked at.
#[derive(Deserialize)]
struct Answer {
    user: String,
}

pub(crate) struct Login {
    url: String,
    agent: ureq::Agent,
    kept: Mutex<Kept>,
}

impl Login {
    pub(crate) fn new(url: &str) -> Result<Self, String> {
        let local = check(url)?;
        // The ring provider is passed explicitly: ureq would otherwise need aws-lc-rs for its default.
        let tls = ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::Rustls)
            .unversioned_rustls_crypto_provider(Arc::new({ #[allow(deprecated)] let p = rustls::crypto::ring::default_provider(); p }))
            .build();
        let mut config = ureq::Agent::config_builder()
            .tls_config(tls)
            // The credential goes to the address that was given and to no other.
            .max_redirects(0)
            .max_redirects_will_error(false)
            .http_status_as_error(false);
        if local {
            // What is on this machine is not reached through a proxy, which would read the credential.
            config = config.proxy(None);
        }
        Ok(Self { url: url.to_string(), agent: ureq::Agent::new_with_config(config.build()), kept: Mutex::default() })
    }

    /// Whose `credential` is. The service is asked on this thread, and not past `deadline`. A service that
    /// fails never makes it somebody's.
    pub(crate) fn user_of(&self, credential: &str, deadline: Instant) -> Result<String, Denied> {
        let hash = hash(credential);
        if let Some(user) = self.kept().get(&hash, Instant::now()) {
            return Ok(user);
        }
        let user = self.ask(credential, deadline)?;
        self.kept().keep(hash, user.clone(), Instant::now());
        Ok(user)
    }

    /// The same, always asked of the service. A credential that it no longer takes opens nothing from then on, however short a
    /// while ago it did.
    pub(crate) fn ask_again(&self, credential: &str, deadline: Instant) -> Result<String, Denied> {
        let answer = self.ask(credential, deadline);
        if let Err(Denied::Nobody(_)) = answer {
            self.kept().0.remove(&hash(credential));
        }
        answer
    }

    fn kept(&self) -> std::sync::MutexGuard<'_, Kept> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn ask(&self, credential: &str, deadline: Instant) -> Result<String, Denied> {
        let failed = |why: &str| Denied::Unavailable(format!("the credential cannot be checked (HTTP 503): the login service: {why}"));
        let left = deadline.saturating_duration_since(Instant::now()).min(TIMEOUT);
        if left.is_zero() {
            return Err(failed("there is no time left to ask it"));
        }
        let mut bearer =
            HeaderValue::from_str(&format!("Bearer {credential}")).map_err(|_| failed("the credential cannot be sent"))?;
        bearer.set_sensitive(true);
        let request = self.agent.post(&self.url).config().timeout_global(Some(left)).build();
        let mut answer =
            request.header("Authorization", bearer).send_empty().map_err(|e| failed(&e.to_string()))?;
        match answer.status().as_u16() {
            200 => {}
            // Only these two are a no to the credential. The other 4xx are about the request, its address or its rate.
            status @ (401 | 403) => {
                return Err(Denied::Nobody(format!(
                    "the credential is not accepted (HTTP 401): the login service answered with status {status}"
                )))
            }
            status => return Err(failed(&format!("it answered with status {status}"))),
        }
        let body = answer.body_mut().with_config().limit(MAX_ANSWER).read_to_vec().map_err(|e| failed(&e.to_string()))?;
        // The error of the JSON may repeat part of the answer, which is not for the log.
        let Answer { user } = serde_json::from_slice(&body).map_err(|_| failed("its answer is not JSON with a \"user\""))?;
        if !is_user(&user) {
            return Err(failed("the name in its answer cannot be used"));
        }
        Ok(user)
    }
}

/// Whether the service at `url` is on this machine, or why it cannot be used. The error does not repeat the address, which
/// may hold a secret.
fn check(url: &str) -> Result<bool, String> {
    let unusable = |why: &str| Err(format!("the address of the login service {why}"));
    let Ok(uri) = url.parse::<Uri>() else {
        return unusable("cannot be read");
    };
    let (Some(scheme), Some(authority)) = (uri.scheme_str(), uri.authority()) else {
        return unusable("has to start with https://");
    };
    if authority.as_str().contains('@') {
        return unusable("cannot have a user or a password in it");
    }
    let host = authority.host().trim_matches(['[', ']']);
    let local = host.eq_ignore_ascii_case("localhost")
        || host.parse::<IpAddr>().is_ok_and(|ip| ip.to_canonical().is_loopback());
    match scheme {
        "https" => Ok(local),
        "http" if local => Ok(true),
        "http" => unusable("has to be https://: with http:// the credentials would cross the network unprotected"),
        _ => unusable("has to start with https://"),
    }
}

/// Whose the credentials were that the service took a short while ago, by their hashes.
#[derive(Default)]
struct Kept(HashMap<Hash, (String, Instant)>);

impl Kept {
    fn get(&self, hash: &Hash, now: Instant) -> Option<String> {
        self.0.get(hash).filter(|(_, since)| now.saturating_duration_since(*since) < KEEP).map(|(user, _)| user.clone())
    }

    fn keep(&mut self, hash: Hash, user: String, now: Instant) {
        self.0.retain(|_, (_, since)| now.saturating_duration_since(*since) < KEEP);
        if self.0.len() >= MAX_KEPT {
            let oldest = self.0.iter().min_by_key(|(_, (_, since))| *since).map(|(hash, _)| *hash);
            oldest.map(|hash| self.0.remove(&hash));
        }
        self.0.insert(hash, (user, now));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_service_is_reached_over_https_or_on_this_machine() {
        for (url, local) in [
            ("https://example.com/login?app=1", false),
            ("https://localhost:8443/", true),
            ("http://127.0.0.1:8080/login", true),
            ("http://[::1]:8080", true),
            ("http://localhost", true),
        ] {
            assert_eq!(check(url), Ok(local), "{url}");
        }
        for url in [
            "http://example.com/hush",
            "http://127.0.0.1.example.com/hush",
            "https://ana:hush@example.com/",
            "http://localhost@example.com/hush",
            "ftp://127.0.0.1/hush",
            "/hush",
            "example.com/hush",
            "",
        ] {
            let error = check(url).expect_err(url);
            assert!(!error.contains("hush"), "{error}");
        }
    }

    #[test]
    fn answers_are_kept_for_a_while_and_no_more_than_so_many() {
        let start = Instant::now();
        let mut kept = Kept::default();
        kept.keep(hash("one"), "ana".to_string(), start);
        assert_eq!(kept.get(&hash("one"), start + KEEP / 2).as_deref(), Some("ana"));
        assert_eq!(kept.get(&hash("two"), start), None);
        assert_eq!(kept.get(&hash("one"), start + KEEP), None);

        for n in 0..MAX_KEPT {
            kept.keep(hash(&n.to_string()), "bia".to_string(), start + Duration::from_millis(1 + n as u64));
        }
        assert_eq!(kept.0.len(), MAX_KEPT);
        assert_eq!(kept.get(&hash("one"), start), None, "the oldest answer is still there");
        kept.keep(hash("later"), "eva".to_string(), start + KEEP * 3);
        assert_eq!(kept.0.len(), 1, "answers that are too old are still there");
    }
}
