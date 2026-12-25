//! What stands between the network and a session: the server's certificate, and whose the credentials of its clients
//! are. It is all in the server's own process, and the process of a session gets none of it.

use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex, PoisonError, RwLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use ract_net::TlsAcceptor;

use crate::auth::{hash, Auth, Hash, Secret, Tokens};
use crate::login::Login;
use crate::{Options, TlsFiles};

/// How often the files of the certificate and of the credentials are looked at for a change, when no other time is given.
pub(crate) const DEFAULT_RELOAD_EVERY: Duration = Duration::from_secs(30);

/// What the client of a session is told whose credential opens nothing any more.
pub(crate) const WITHDRAWN: &str = "your access was withdrawn";
/// How often a session looks whether its credential still holds, at most and at the least. Looking costs next to nothing: the
/// files are read, and the login service asked, at times of their own.
const LOOK_EVERY: (Duration, Duration) = (Duration::from_millis(50), Duration::from_secs(1));
/// How long an answer about a credential that is asked about again is waited for.
const RECHECK_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) struct Access {
    tls: Option<(TlsAcceptor, TlsFiles, Mutex<Watched>)>,
    verifier: Option<Verifier>,
    reload_every: Duration,
    recheck: Duration,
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
        Ok(Self { tls, verifier, reload_every: options.reload_every, recheck: options.auth_recheck })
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

    /// What a session keeps of the `credential` that opened its connection, and that was found to be of `user`.
    pub(crate) fn lease(&self, credential: &str, user: &str) -> Lease {
        let user = user.to_string();
        let (proof, every) = match &self.verifier {
            Some(Verifier::Tokens(..)) => (Proof::File { hash: hash(credential), user }, self.reload_every),
            Some(Verifier::Service(_)) if !self.recheck.is_zero() => {
                let secret = Arc::new(Secret::new(credential));
                (Proof::Service { secret, user, asked: Instant::now(), answer: None }, self.recheck)
            }
            _ => return Lease::default(),
        };
        Lease(Some((proof, Instant::now(), every.clamp(LOOK_EVERY.0, LOOK_EVERY.1))))
    }

    /// Whether the credential behind `lease` opens nothing any more. This is called by each session as it runs, so that a change
    /// is seen with no new connection, and it never waits: the login service is asked on a thread that ends with its answer. A
    /// service that does not work withdraws nothing, and is asked again after another `auth_recheck`.
    pub(crate) fn withdrawn(self: &Arc<Self>, lease: &mut Lease) -> bool {
        let Some((proof, looked, every)) = &mut lease.0 else {
            return false;
        };
        if looked.elapsed() < *every {
            return false;
        }
        *looked = Instant::now();
        match (proof, &self.verifier) {
            (Proof::File { hash, user }, Some(Verifier::Tokens(tokens, ..))) => {
                self.refresh();
                !tokens.read().unwrap_or_else(PoisonError::into_inner).has(hash, user)
            }
            (Proof::Service { secret, user, asked, answer }, Some(Verifier::Service(_))) => {
                match answer.as_ref().map(mpsc::Receiver::try_recv) {
                    Some(Err(mpsc::TryRecvError::Empty)) => return false,
                    Some(Ok(Ok(now))) if now != *user => return true,
                    Some(Ok(Err(Denied::Nobody(_)))) => return true,
                    Some(Ok(Err(Denied::Unavailable(e)))) => eprintln!("ract-server: a session goes on unchecked: {e}"),
                    Some(Ok(Ok(_)) | Err(mpsc::TryRecvError::Disconnected)) | None => {}
                }
                *answer = None;
                if asked.elapsed() >= self.recheck {
                    *asked = Instant::now();
                    *answer = self.ask_again(Arc::clone(secret));
                }
                false
            }
            _ => false,
        }
    }

    /// Asks the login service again about a credential. None if there is no thread to do it.
    fn ask_again(self: &Arc<Self>, secret: Arc<Secret>) -> Option<mpsc::Receiver<Result<String, Denied>>> {
        let (tx, rx) = mpsc::channel();
        let access = Arc::clone(self);
        let asking = thread::Builder::new().name("ract-recheck".to_string()).spawn(move || {
            if let Some(Verifier::Service(login)) = &access.verifier {
                let _ = tx.send(login.ask_again(secret.as_str(), Instant::now() + RECHECK_TIMEOUT));
            }
        });
        asking.is_ok().then_some(rx)
    }

    pub(crate) fn tls(&self) -> Option<&TlsAcceptor> {
        self.tls.as_ref().map(|(acceptor, ..)| acceptor)
    }

    /// Reads the files again that have changed, if it is time to look. What cannot be read leaves the old in place, says so in
    /// the log, and is tried again. Called for each connection accepted, and by the sessions that a file of credentials opened, so an
    /// idle server has nothing to do.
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

/// What a session holds of the credential that opened its connection, when it may be withdrawn: the proof, when it was last looked
/// at, and how often it is.
#[derive(Default)]
pub(crate) struct Lease(Option<(Proof, Instant, Duration)>);

enum Proof {
    /// A line of the file of credentials.
    File { hash: Hash, user: String },
    /// A credential that the login service took, when it was last asked about it, and the answer that is on its way.
    Service { secret: Arc<Secret>, user: String, asked: Instant, answer: Option<mpsc::Receiver<Result<String, Denied>>> },
}

impl Lease {
    /// What is left of it once the client is gone. A credential is forgotten: the client shows it again when it comes back.
    pub(crate) fn parked(self) -> Self {
        Self(self.0.filter(|(proof, ..)| matches!(proof, Proof::File { .. })))
    }

    /// How long until it is to be looked at again, or `Duration::MAX`.
    pub(crate) fn next_look(&self) -> Duration {
        self.0.as_ref().map_or(Duration::MAX, |(_, looked, every)| every.saturating_sub(looked.elapsed()))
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
