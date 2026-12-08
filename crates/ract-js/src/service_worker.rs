//! Cache API storage for the Ract JS engines, and the native half of service workers.
//!
//! The store is process-wide, so the page and every service worker thread see the same caches. When
//! `RACT_PROFILE_DIR` is set, each cache is also written to `<profile>/cache-storage/<hash>.rcache`
//! through a temporary file and a rename, and the caches are loaded again on the first use.
//! The JS half is `service_worker.js`, which the web APIs install after their own natives.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

use rquickjs::{Array, Ctx, Object, Result as QjsResult, TypedArray, Value};

use crate::qjs::{format_error, throw_err, throw_type};

const CACHE_DIR: &str = "cache-storage";
const FILE_MAGIC: &[u8; 4] = b"RCS1";

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CacheEntry {
    pub(crate) url: String,
    pub(crate) status: u16,
    pub(crate) status_text: String,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
}

#[derive(Debug, PartialEq)]
pub(crate) struct CacheBucket {
    pub(crate) name: String,
    pub(crate) entries: Vec<CacheEntry>,
}

/// Every cache by creation order. Entries keep insertion order, and a PUT for a known URL replaces it.
#[derive(Default)]
pub(crate) struct CacheStore {
    buckets: Vec<CacheBucket>,
    dir: Option<PathBuf>,
}

static STORE: OnceLock<Mutex<CacheStore>> = OnceLock::new();

fn store() -> MutexGuard<'static, CacheStore> {
    STORE
        .get_or_init(|| Mutex::new(CacheStore::open(profile_cache_dir())))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn profile_cache_dir() -> Option<PathBuf> {
    std::env::var_os("RACT_PROFILE_DIR").map(|root| PathBuf::from(root).join(CACHE_DIR))
}

/// Cache keys are absolute URLs without fragments. `ignore_search` drops the query from both sides.
fn same_url(stored: &str, key: &str, ignore_search: bool) -> bool {
    if ignore_search {
        stored.split('?').next() == key.split('?').next()
    } else {
        stored == key
    }
}

// shortcut: cache names map to files by a 64-bit FNV hash with no collision check, so a collision overwrites the other cache file; upgrade by keying the index on the stored name
fn file_name(name: &str) -> String {
    format!("{:016x}.rcache", ract_css::fnv1a64(name.as_bytes()))
}

impl CacheStore {
    /// Loads every cache file under `dir`. A file that does not decode is skipped with a warning and left on disk.
    // shortcut: caches reloaded from disk come back in file-name order, not creation order; upgrade when caches.keys() order matters to an app
    pub(crate) fn open(dir: Option<PathBuf>) -> Self {
        let mut store = CacheStore { buckets: Vec::new(), dir: dir.clone() };
        let Some(dir) = dir else { return store };
        let Ok(listing) = std::fs::read_dir(&dir) else { return store };
        let mut paths: Vec<PathBuf> = listing
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path.extension().is_some_and(|extension| extension == "rcache"))
            .collect();
        paths.sort();
        for path in paths {
            match std::fs::read(&path).ok().and_then(|bytes| decode_bucket(&bytes)) {
                Some(bucket) => store.buckets.push(bucket),
                None => eprintln!("[ract] cache file {} could not be read and was skipped", path.display()),
            }
        }
        store
    }

    fn position(&self, name: &str) -> Option<usize> {
        self.buckets.iter().position(|bucket| bucket.name == name)
    }

    /// Creates the cache when it is missing, as `caches.open` does.
    pub(crate) fn ensure(&mut self, name: &str) -> std::io::Result<()> {
        if self.position(name).is_none() {
            self.buckets.push(CacheBucket { name: name.to_string(), entries: Vec::new() });
            self.persist(self.buckets.len() - 1)?;
        }
        Ok(())
    }

    pub(crate) fn has(&self, name: &str) -> bool {
        self.position(name).is_some()
    }

    pub(crate) fn names(&self) -> Vec<String> {
        self.buckets.iter().map(|bucket| bucket.name.clone()).collect()
    }

    pub(crate) fn drop_bucket(&mut self, name: &str) -> std::io::Result<bool> {
        let Some(index) = self.position(name) else { return Ok(false) };
        self.buckets.remove(index);
        if let Some(dir) = &self.dir {
            match std::fs::remove_file(dir.join(file_name(name))) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        Ok(true)
    }

    // shortcut: a Cache object used after caches.delete() recreates its cache on put, upgrade when Cache handles need their own identity
    pub(crate) fn put(&mut self, name: &str, entry: CacheEntry) -> std::io::Result<()> {
        self.ensure(name)?;
        let index = self.position(name).unwrap_or_default();
        let entries = &mut self.buckets[index].entries;
        match entries.iter().position(|existing| existing.url == entry.url) {
            Some(slot) => entries[slot] = entry,
            None => entries.push(entry),
        }
        self.persist(index)
    }

    /// Entries matching `key` (every entry when `key` is None), in cache order. `name` None searches every cache.
    pub(crate) fn find(&self, name: Option<&str>, key: Option<&str>, ignore_search: bool, all: bool) -> Vec<CacheEntry> {
        let mut found = Vec::new();
        for bucket in &self.buckets {
            if name.is_some_and(|wanted| wanted != bucket.name) {
                continue;
            }
            for entry in &bucket.entries {
                if key.map_or(true, |key| same_url(&entry.url, key, ignore_search)) {
                    found.push(entry.clone());
                    if !all {
                        return found;
                    }
                }
            }
        }
        found
    }

    pub(crate) fn keys(&self, name: &str, key: Option<&str>, ignore_search: bool) -> Vec<String> {
        let Some(index) = self.position(name) else { return Vec::new() };
        self.buckets[index]
            .entries
            .iter()
            .filter(|entry| key.map_or(true, |key| same_url(&entry.url, key, ignore_search)))
            .map(|entry| entry.url.clone())
            .collect()
    }

    /// Removes every entry matching `key`. Returns whether anything was removed.
    pub(crate) fn remove(&mut self, name: &str, key: &str, ignore_search: bool) -> std::io::Result<bool> {
        let Some(index) = self.position(name) else { return Ok(false) };
        let entries = &mut self.buckets[index].entries;
        let before = entries.len();
        entries.retain(|entry| !same_url(&entry.url, key, ignore_search));
        if entries.len() == before {
            return Ok(false);
        }
        self.persist(index)?;
        Ok(true)
    }

    // shortcut: each mutation rewrites the whole bucket file, so a large cache costs a full write per put; upgrade with an append log
    fn persist(&self, index: usize) -> std::io::Result<()> {
        let Some(dir) = &self.dir else { return Ok(()) };
        let bucket = &self.buckets[index];
        write_atomically(&dir.join(file_name(&bucket.name)), &encode_bucket(bucket))
    }
}

fn write_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static SEQUENCE: AtomicUsize = AtomicUsize::new(0);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension(format!("{}.{}.tmp", std::process::id(), SEQUENCE.fetch_add(1, Ordering::Relaxed)));
    let result = (|| -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new().create_new(true).write(true).open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    out.extend_from_slice(bytes);
}

/// One cache file: magic, name, then each entry as URL, status, status text, headers and body, all length-prefixed.
pub(crate) fn encode_bucket(bucket: &CacheBucket) -> Vec<u8> {
    let mut out = FILE_MAGIC.to_vec();
    put_bytes(&mut out, bucket.name.as_bytes());
    out.extend_from_slice(&(bucket.entries.len() as u64).to_le_bytes());
    for entry in &bucket.entries {
        put_bytes(&mut out, entry.url.as_bytes());
        out.extend_from_slice(&entry.status.to_le_bytes());
        put_bytes(&mut out, entry.status_text.as_bytes());
        out.extend_from_slice(&(entry.headers.len() as u64).to_le_bytes());
        for (name, value) in &entry.headers {
            put_bytes(&mut out, name.as_bytes());
            put_bytes(&mut out, value.as_bytes());
        }
        put_bytes(&mut out, &entry.body);
    }
    out
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(len)?;
        let slice = self.data.get(self.pos..end)?;
        self.pos = end;
        Some(slice)
    }

    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }

    fn count(&mut self) -> Option<usize> {
        usize::try_from(u64::from_le_bytes(self.take(8)?.try_into().ok()?)).ok()
    }

    fn bytes(&mut self) -> Option<Vec<u8>> {
        let len = self.count()?;
        Some(self.take(len)?.to_vec())
    }

    fn text(&mut self) -> Option<String> {
        String::from_utf8(self.bytes()?).ok()
    }
}

/// Decodes a file written by `encode_bucket`. Anything truncated, mistyped or with trailing bytes is None.
pub(crate) fn decode_bucket(data: &[u8]) -> Option<CacheBucket> {
    let mut reader = Reader { data, pos: 0 };
    if reader.take(FILE_MAGIC.len())? != FILE_MAGIC {
        return None;
    }
    let name = reader.text()?;
    let count = reader.count()?;
    let mut entries = Vec::new();
    for _ in 0..count {
        let url = reader.text()?;
        let status = reader.u16()?;
        let status_text = reader.text()?;
        let header_count = reader.count()?;
        let mut headers = Vec::new();
        for _ in 0..header_count {
            headers.push((reader.text()?, reader.text()?));
        }
        let body = reader.bytes()?;
        entries.push(CacheEntry { url, status, status_text, headers, body });
    }
    (reader.pos == data.len()).then_some(CacheBucket { name, entries })
}

fn body_bytes<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> QjsResult<Vec<u8>> {
    let array = TypedArray::<u8>::from_value(value.clone()).map_err(|_| throw_type(ctx, "Cache body must be bytes"))?;
    Ok(unsafe { array.as_bytes() }
        .ok_or_else(|| throw_err(ctx, "Detached Uint8Array"))?
        .to_vec())
}

pub(crate) fn cache_open<'js>(ctx: Ctx<'js>, name: String) -> QjsResult<()> {
    store().ensure(&name).map_err(|error| throw_err(&ctx, error.to_string()))
}

pub(crate) fn cache_has(name: String) -> bool {
    store().has(&name)
}

pub(crate) fn cache_drop<'js>(ctx: Ctx<'js>, name: String) -> QjsResult<bool> {
    store().drop_bucket(&name).map_err(|error| throw_err(&ctx, error.to_string()))
}

pub(crate) fn cache_names() -> Vec<String> {
    store().names()
}

/// `__ract_cache_put(name, url, status, statusText, flatHeaders, body)`.
pub(crate) fn cache_put<'js>(
    ctx: Ctx<'js>,
    name: String,
    url: String,
    status: i32,
    status_text: String,
    headers: Vec<String>,
    body: Value<'js>,
) -> QjsResult<()> {
    let entry = CacheEntry {
        url,
        status: u16::try_from(status).map_err(|_| throw_err(&ctx, "Cache status is out of range"))?,
        status_text,
        headers: headers.chunks_exact(2).map(|pair| (pair[0].clone(), pair[1].clone())).collect(),
        body: body_bytes(&ctx, &body)?,
    };
    store().put(&name, entry).map_err(|error| throw_err(&ctx, error.to_string()))
}

/// `__ract_cache_find(name | undefined, url | undefined, ignoreSearch, all)`: an array of
/// `{ url, status, statusText, headers, body }`, empty when nothing matches.
pub(crate) fn cache_find<'js>(
    ctx: Ctx<'js>,
    name: Option<String>,
    url: Option<String>,
    ignore_search: bool,
    all: bool,
) -> QjsResult<Array<'js>> {
    let found = store().find(name.as_deref(), url.as_deref(), ignore_search, all);
    let array = Array::new(ctx.clone())?;
    for (index, entry) in found.iter().enumerate() {
        let object = Object::new(ctx.clone())?;
        object.set("url", entry.url.as_str())?;
        object.set("status", i32::from(entry.status))?;
        object.set("statusText", entry.status_text.as_str())?;
        let flat: Vec<&str> = entry.headers.iter().flat_map(|(name, value)| [name.as_str(), value.as_str()]).collect();
        object.set("headers", flat)?;
        object.set("body", TypedArray::<u8>::new_copy(ctx.clone(), &entry.body)?.into_value())?;
        array.set(index, object)?;
    }
    Ok(array)
}

pub(crate) fn cache_keys(name: String, url: Option<String>, ignore_search: bool) -> Vec<String> {
    store().keys(&name, url.as_deref(), ignore_search)
}

pub(crate) fn cache_remove<'js>(ctx: Ctx<'js>, name: String, url: String, ignore_search: bool) -> QjsResult<bool> {
    store().remove(&name, &url, ignore_search).map_err(|error| throw_err(&ctx, error.to_string()))
}

/// Evaluates service_worker.js in this engine. It needs Request, Response and fetch from web_apis.js,
/// so the web APIs call it after they have defined those.
pub(crate) fn install(ctx: &Ctx<'_>) -> Result<(), String> {
    ctx.eval::<(), _>(include_str!("service_worker.js"))
        .map_err(|error| format!("Failed to load service_worker.js: {}", format_error(ctx, error)))
}
