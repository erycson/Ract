//! The profile folder of each session: what the app keeps in `localStorage` and IndexedDB. It lasts as long as the session.
//!
//! A server makes one folder under the root, and one inside it for each worker, and deletes it as it stops. One that is
//! killed has no moment to, so a server holds a lock on a file in its folder, and the next one deletes the folders whose
//! lock nobody holds.
//!
//! An app keeps its user's data here, and the default root is in a folder every user of the system writes to. Off Windows,
//! where the temporary folder is not the user's own, the folders are made for their owner only, and a root that another user
//! owns is refused.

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
        create_root(root)?;
        delete_abandoned(root);
        let mut random = [0; 8];
        getrandom::getrandom(&mut random).map_err(|e| io::Error::other(e.to_string()))?;
        let dir = root.join(format!("server-{:016x}", u64::from_le_bytes(random)));
        create_folder(&dir)?;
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
        create_folder(&dir)?;
        Ok(Profile(dir))
    }
}

impl Drop for Profiles {
    fn drop(&mut self) {
        // While a session's folder is there the lock's file stays too: by it the next server knows the folder as one to delete.
        if fs::read_dir(&self.dir).is_ok_and(|entries| entries.count() == 1) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

/// Makes the root and the folders above it that are missing.
#[cfg(not(unix))]
pub(crate) fn create_root(root: &Path) -> io::Result<()> {
    fs::create_dir_all(root)
}

/// The same, each for its owner only. One that is there already keeps its mode, and has to be this user's: another user who
/// made it first would have a say in what is kept in it.
#[cfg(unix)]
pub(crate) fn create_root(root: &Path) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};

    unsafe extern "C" {
        /// `uid_t geteuid(void)`, of the C library. It cannot fail.
        safe fn geteuid() -> u32;
    }

    fs::DirBuilder::new().recursive(true).mode(0o700).create(root)?;
    let user = geteuid();
    // The folder itself, and a link to it that is named as the root: the system's own links are root's.
    let (named, folder) = (fs::symlink_metadata(root)?, fs::metadata(root)?);
    if folder.uid() != user || (named.uid() != user && named.uid() != 0) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "the folder belongs to another user"));
    }
    Ok(())
}

#[cfg(not(unix))]
fn create_folder(dir: &Path) -> io::Result<()> {
    fs::create_dir(dir)
}

#[cfg(unix)]
fn create_folder(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;

    fs::DirBuilder::new().mode(0o700).create(dir)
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
        let own = running.dir.clone();
        drop((running, _next));
        assert!(!own.exists(), "the folder outlived its server");
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_folders_are_for_their_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let base = std::env::temp_dir().join(format!("ract-profile-modes-{}", std::process::id()));
        let root = base.join("root");
        let profiles = Profiles::create(&root).unwrap();
        let session = profiles.session().unwrap();
        for dir in [&base, &root, &profiles.dir, &session.path().to_path_buf()] {
            assert_eq!(fs::metadata(dir).unwrap().permissions().mode() & 0o077, 0, "{}", dir.display());
        }
        drop((session, profiles));
        fs::remove_dir_all(base).unwrap();
    }
}
