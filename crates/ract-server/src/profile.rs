//! The profile folder of each session: what the app keeps in `localStorage` and IndexedDB. It lasts as long as the session.
//!
//! A server makes one folder under the root, and one inside it for each worker. The server has no moment of its own to
//! clean up, since it runs until it is killed, so it holds a lock on a file in its folder, and the next server deletes the
//! folders whose lock nobody holds.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

/// The file a server holds locked. A folder without one was not made by a server, and is left alone.
const LOCK: &str = "ract-server.lock";

/// The folder named by `RACT_PROFILE_DIR`, as the runner uses it, or one in the system's temporary folder.
pub fn default_root() -> PathBuf {
    std::env::var_os("RACT_PROFILE_DIR").map_or_else(|| std::env::temp_dir().join("ract-sessions"), PathBuf::from)
}

/// The folder of one server.
pub struct Profiles {
    dir: PathBuf,
    made: AtomicU64,
    /// Locked for as long as the server runs.
    _lock: File,
}

impl Profiles {
    pub fn create(root: &Path) -> io::Result<Self> {
        fs::create_dir_all(root)?;
        delete_abandoned(root);
        let mut random = [0; 8];
        getrandom::getrandom(&mut random).map_err(|e| io::Error::other(e.to_string()))?;
        let dir = root.join(format!("server-{:016x}", u64::from_le_bytes(random)));
        fs::create_dir(&dir)?;
        // Locked before it has the name another server looks for, which would take this folder for an abandoned one.
        let unnamed = dir.join("new.lock");
        let lock = File::create_new(&unnamed)?;
        lock.lock()?;
        fs::rename(&unnamed, dir.join(LOCK))?;
        Ok(Self { dir, made: AtomicU64::new(0), _lock: lock })
    }

    /// A new, empty folder for one session.
    pub fn session(&self) -> io::Result<Profile> {
        let dir = self.dir.join(self.made.fetch_add(1, Ordering::Relaxed).to_string());
        fs::create_dir(&dir)?;
        Ok(Profile(dir))
    }
}

/// The folder of one session, deleted when dropped. The session's process must have ended by then.
pub struct Profile(PathBuf);

impl Profile {
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        // A process the app started may still be ending, and holds its files until it has.
        for _ in 0..20 {
            match fs::remove_dir_all(&self.0) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => thread::sleep(Duration::from_millis(50)),
                _ => return,
            }
        }
        eprintln!("ract-server: the profile folder {} could not be deleted", self.0.display());
    }
}

/// Deletes the folders of servers that no longer run. What cannot be deleted is left for the next server.
fn delete_abandoned(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for dir in entries.flatten().map(|entry| entry.path()) {
        let Ok(lock) = File::options().write(true).open(dir.join(LOCK)) else {
            continue;
        };
        if lock.try_lock().is_ok() {
            drop(lock);
            let _ = fs::remove_dir_all(&dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_folders_of_a_server_that_is_gone_are_deleted_and_no_others() {
        let root = std::env::temp_dir().join(format!("ract-profiles-{}", std::process::id()));
        fs::create_dir_all(root.join("mine")).unwrap();
        let running = Profiles::create(&root).unwrap();
        let gone = Profiles::create(&root).unwrap();
        let (kept, left) = (running.session().unwrap(), gone.session().unwrap());
        let abandoned = left.path().to_path_buf();
        std::mem::forget(left);
        drop(gone);

        let _next = Profiles::create(&root).unwrap();
        assert!(!abandoned.exists(), "the folder of the server that is gone was left");
        assert!(kept.path().exists(), "the folder of a running server was deleted");
        assert!(root.join("mine").exists(), "a folder no server made was deleted");

        let path = kept.path().to_path_buf();
        drop(kept);
        assert!(!path.exists(), "the folder outlived its session");
        drop((running, _next));
        fs::remove_dir_all(root).unwrap();
    }
}
