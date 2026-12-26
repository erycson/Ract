//! What a server started with `Options::state_dir` finds of the one before it: why sessions ended whose clients have not been
//! told. It is one small file, written whole each time it changes. A session is in it by the SHA-256 of its token, so the file
//! resumes nothing for whoever reads it.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::auth::{is_user, Hash};
use crate::{profile, MAX_REFUSAL_BYTES};

const FILE: &str = "ended.json";
/// Where the file is written before it takes the place of the one that is there.
const UNFINISHED: &str = "ended.json.new";
/// Held locked by the server that uses the folder.
const LOCK: &str = "ract-server-state.lock";
const VERSION: u32 = 1;
/// The most bytes of the file that are read: far more than a server writes.
const MAX_BYTES: u64 = 64 << 20;

#[derive(Serialize, Deserialize)]
struct Contents {
    version: u32,
    /// When the server that wrote it started, in seconds since 1970.
    started: u64,
    /// The oldest first.
    ended: Vec<Entry>,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    /// The SHA-256 of the session's token, in hexadecimal.
    session: String,
    user: String,
    reason: String,
    /// Until when it is kept, in seconds since 1970.
    expires: u64,
}

/// Why a session ended, as it is kept over a restart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Kept {
    pub session: Hash,
    pub user: String,
    pub reason: String,
    pub expires: SystemTime,
}

pub(crate) struct State {
    dir: PathBuf,
    started: u64,
    /// Whether the last write failed, which the log says once.
    failing: bool,
    lock: File,
}

impl Drop for State {
    fn drop(&mut self) {
        // Closing the file is not enough on Unix: a process being started holds a copy of it until it runs its program.
        let _ = self.lock.unlock();
    }
}

impl State {
    /// Takes the folder `dir` for this server, and reads what is still to be kept of what the last one left. A file that cannot
    /// be used is said in the log and is as none. An error is a folder that cannot be used at all, or that another server uses.
    pub(crate) fn open(dir: &Path) -> io::Result<(Self, Vec<Kept>)> {
        let named = |e: io::Error| io::Error::new(e.kind(), format!("--state-dir {}: {e}", dir.display()));
        profile::create_root(dir).map_err(named)?;
        let lock = File::options().create(true).truncate(false).write(true).open(dir.join(LOCK)).map_err(named)?;
        if lock.try_lock().is_err() {
            return Err(named(io::Error::other("another server uses this folder")));
        }
        let now = SystemTime::now();
        let mut kept = read(&dir.join(FILE)).unwrap_or_else(|e| {
            eprintln!("ract-server: warning: {}: {e}: no reason of an ended session is taken from it", dir.join(FILE).display());
            Vec::new()
        });
        kept.retain(|kept| kept.expires > now);
        let mut state = Self { dir: dir.to_path_buf(), started: seconds(now), failing: false, lock };
        state.write(&kept);
        Ok((state, kept))
    }

    /// Writes `kept`, the oldest first, in place of what is there. The file is whole at any moment, the old one or the new one.
    /// A failure is said in the log, and the server goes on with what it has in memory.
    pub(crate) fn write(&mut self, kept: &[Kept]) {
        let result = self.replace(kept);
        if let (Err(e), false) = (&result, self.failing) {
            let file = self.dir.join(FILE);
            eprintln!("ract-server: warning: {}: {e}: why sessions ended is not kept for a restart", file.display());
        }
        self.failing = result.is_err();
    }

    fn replace(&self, kept: &[Kept]) -> io::Result<()> {
        let entry = |kept: &Kept| Entry {
            session: kept.session.iter().map(|byte| format!("{byte:02x}")).collect(),
            user: kept.user.clone(),
            reason: kept.reason.clone(),
            expires: seconds(kept.expires),
        };
        let contents = Contents { version: VERSION, started: self.started, ended: kept.iter().map(entry).collect() };
        let unfinished = self.dir.join(UNFINISHED);
        let mut file = File::create(&unfinished)?;
        file.write_all(&serde_json::to_vec_pretty(&contents)?)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&unfinished, self.dir.join(FILE))
    }
}

/// The entries of the file, none if there is no file. An error does not repeat what is in it.
fn read(path: &Path) -> Result<Vec<Kept>, String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.to_string()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_BYTES).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    let damaged = || "it is not a file of this server, or it is damaged".to_string();
    let contents: Contents = serde_json::from_slice(&bytes).map_err(|_| damaged())?;
    if contents.version != VERSION {
        return Err("it is of another version of this server".to_string());
    }
    contents.ended.into_iter().map(|entry| kept(entry).ok_or_else(damaged)).collect()
}

fn kept(entry: Entry) -> Option<Kept> {
    let hex = entry.session.as_bytes();
    let mut session = Hash::default();
    if hex.len() != 2 * session.len() || !hex.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    for (byte, pair) in session.iter_mut().zip(entry.session.as_bytes().chunks(2)) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    if !(entry.user.is_empty() || is_user(&entry.user)) || entry.reason.len() > MAX_REFUSAL_BYTES {
        return None;
    }
    let expires = UNIX_EPOCH.checked_add(Duration::from_secs(entry.expires))?;
    Some(Kept { session, user: entry.user, reason: entry.reason, expires })
}

fn seconds(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ract-state-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn ended(session: u8, lasts: i64) -> Kept {
        let now = seconds(SystemTime::now()) as i64;
        let expires = UNIX_EPOCH + Duration::from_secs((now + lasts) as u64);
        Kept { session: [session; 32], user: "Z\u{e9}".to_string(), reason: "over a \"limit\"".to_string(), expires }
    }

    #[test]
    fn what_is_written_is_read_back_without_what_is_over() {
        let dir = folder("read");
        let (mut state, found) = State::open(&dir).unwrap();
        assert!(found.is_empty());
        assert!(State::open(&dir).is_err(), "two servers use one folder");
        let all = [ended(1, 600), ended(2, -5), ended(3, 60)];
        state.write(&all);
        drop(state);
        let (state, found) = State::open(&dir).unwrap();
        assert_eq!(found, [all[0].clone(), all[2].clone()]);
        let text = fs::read_to_string(dir.join(FILE)).unwrap();
        assert!(text.contains(&format!("\"started\": {}", state.started)), "{text}");
        assert!(!text.contains(&"02".repeat(32)), "one that is over is still in the file");
        drop(state);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_that_cannot_be_used_is_as_none() {
        let dir = folder("damaged");
        fs::create_dir_all(&dir).unwrap();
        let entry = |session: &str, expires: &str| {
            format!(r#"{{"version":1,"started":1,"ended":[{{"session":"{session}","user":"","reason":"r","expires":{expires}}}]}}"#)
        };
        let whole = entry(&"0a".repeat(32), "99999999999");
        for (text, count) in [
            (whole.as_str(), Some(1)),
            (&whole[..whole.len() / 2], None),
            ("", None),
            ("\0\u{1}garbage", None),
            (&whole.replace("\"version\":1", "\"version\":2"), None),
            (&entry("0a", "99999999999"), None),
            (&entry(&"+1".repeat(32), "99999999999"), None),
            (&entry(&"0a".repeat(32), "18446744073709551615"), None),
        ] {
            fs::write(dir.join(FILE), text).unwrap();
            assert_eq!(read(&dir.join(FILE)).ok().map(|kept| kept.len()), count, "{text:?}");
            assert_eq!(State::open(&dir).expect("the server starts").1.len(), count.unwrap_or(0), "{text:?}");
        }
        // What is in the way of the file is in the way of the next one too, and still no reason not to start.
        fs::remove_file(dir.join(FILE)).unwrap();
        fs::create_dir(dir.join(FILE)).unwrap();
        assert!(State::open(&dir).expect("the server starts").1.is_empty());
        fs::remove_dir_all(dir).unwrap();
    }
}
