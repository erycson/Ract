//! What stands between the network and a session: the server's certificate, and whose the credentials of its clients
//! are. It is all in the server's own process, and the process of a session gets none of it.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant, SystemTime};

use ract_net::TlsAcceptor;

use crate::auth::{Auth, Tokens};
use crate::login::Login;
use crate::{Options, TlsFiles};

/// How often the files of the certificate and of the credentials are looked at for a change, when no other time is given.
pub(crate) const DEFAULT_RELOAD_EVERY: Duration = Duration::from_secs(30);

pub(crate) struct Access {
    tls: Option<(TlsAcceptor, TlsFiles, Mutex<Watched>)>,
    verifier: Option<Verifier>,
}

/// What says whose a credential is.
enum Verifier {
    Tokens(RwLock<Tokens>, PathBuf, Mutex<Watched>),
    Service(Login),
}

/// Why a credential opens nothing, and what the log says of it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Denied {
    /// It is nobody's.
    Nobody(String),
    /// Whose it is cannot be told now: the login service does not do its work.
    Unavailable(String),
}

impl Access {
    /// Reads what the options name. An error says which file and why.
    pub(crate) fn new(options: &Options) -> Result<Self, String> {
        let tls = match &options.tls {
            Some(files) => {
                // Watched before they are read, so that a change in between is seen later.
                let watched = Watched::new(vec![files.certificate.clone(), files.key.clone()], options.reload_every);
                let acceptor = TlsAcceptor::from_pem_files(&files.certificate, &files.key).map_err(|e| e.to_string())?;
                Some((acceptor, files.clone(), Mutex::new(watched)))
            }
            None => None,
        };
        let verifier = match &options.auth {
            Auth::None => None,
            Auth::Tokens(file) => {
                let watched = Watched::new(vec![file.clone()], options.reload_every);
                Some(Verifier::Tokens(RwLock::new(Tokens::read(file)?), file.clone(), Mutex::new(watched)))
            }
            Auth::Url(url) => Some(Verifier::Service(Login::new(url)?)),
        };
        Ok(Self { tls, verifier })
    }

    /// Whether a client has to say who it is.
    pub(crate) fn is_restricted(&self) -> bool {
        self.verifier.is_some()
    }

    /// Whose `credential` is. Called on the connection's own thread, which may wait for the answer until `deadline`.
    pub(crate) fn user_of(&self, credential: &str, deadline: Instant) -> Result<String, Denied> {
        let nobody = || Denied::Nobody("the credential is not accepted (HTTP 401)".to_string());
        match self.verifier.as_ref().ok_or_else(nobody)? {
            Verifier::Tokens(tokens, ..) => {
                tokens.read().unwrap_or_else(PoisonError::into_inner).user_of(credential).ok_or_else(nobody)
            }
            Verifier::Service(login) => login.user_of(credential, deadline),
        }
    }

    pub(crate) fn tls(&self) -> Option<&TlsAcceptor> {
        self.tls.as_ref().map(|(acceptor, ..)| acceptor)
    }

    /// Reads the files again that have changed, if it is time to look. What cannot be read leaves the old in place, says so in
    /// the log, and is tried again. Called for each connection accepted, so an idle server has nothing to do.
    pub(crate) fn refresh(&self) {
        if let Some((acceptor, files, watched)) = &self.tls {
            reload(watched, "the certificate", || {
                acceptor.reload_pem_files(&files.certificate, &files.key).map_err(|e| e.to_string())?;
                Ok(format!("its SHA-256 is {}", acceptor.fingerprint()))
            });
        }
        if let Some(Verifier::Tokens(tokens, file, watched)) = &self.verifier {
            reload(watched, "the file of credentials", || {
                let read = Tokens::read(file)?;
                let now = format!("it has {}", read.len());
                *tokens.write().unwrap_or_else(PoisonError::into_inner) = read;
                Ok(now)
            });
        }
    }
}

fn reload(watched: &Mutex<Watched>, what: &str, read: impl FnOnce() -> Result<String, String>) {
    let mut watched = watched.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(changed) = watched.changed(Instant::now()) else {
        return;
    };
    match read() {
        Ok(now) => {
            eprintln!("ract-server: {what} was read again: {now}");
            watched.seen = changed;
        }
        Err(e) => eprintln!("ract-server: warning: {what} has changed and cannot be read, the old one stays: {e}"),
    }
}

/// When a file was last written, and its size. None for a file that is not there.
type Stamp = Option<(SystemTime, u64)>;

fn stamp(path: impl AsRef<Path>) -> Stamp {
    let file = std::fs::metadata(path).ok()?;
    Some((file.modified().ok()?, file.len()))
}

/// Files that are looked at for a change, at most once in `every`.
struct Watched {
    files: Vec<PathBuf>,
    seen: Vec<Stamp>,
    looked: Instant,
    every: Duration,
}

impl Watched {
    fn new(files: Vec<PathBuf>, every: Duration) -> Self {
        let seen = files.iter().map(stamp).collect();
        Self { files, seen, looked: Instant::now(), every }
    }

    /// What the files are now, if they are not as they were read and it is time to look.
    fn changed(&mut self, now: Instant) -> Option<Vec<Stamp>> {
        if now.saturating_duration_since(self.looked) < self.every {
            return None;
        }
        self.looked = now;
        let found: Vec<Stamp> = self.files.iter().map(stamp).collect();
        (found != self.seen).then_some(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_looked_at_once_in_a_while_and_until_they_are_read() {
        let file = std::env::temp_dir().join(format!("ract-watched-{}", std::process::id()));
        std::fs::write(&file, "one").unwrap();
        let every = Duration::from_secs(30);
        let mut watched = Watched::new(vec![file.clone()], every);
        let start = watched.looked;
        std::fs::write(&file, "second").unwrap();
        assert!(watched.changed(start + every / 2).is_none(), "looked at too soon");
        assert!(watched.changed(start + every).is_some());
        // It could not be read, so the next look finds it changed still.
        assert!(watched.changed(start + every * 3 / 2).is_none());
        let found = watched.changed(start + every * 2).expect("a change that was not read");
        watched.seen = found;
        assert!(watched.changed(start + every * 3).is_none());
        std::fs::remove_file(&file).unwrap();
        assert!(watched.changed(start + every * 4).is_some(), "a file that is gone has changed");
    }
}
