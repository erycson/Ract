//! Where the client gets the files of the app that the server names (see `ract_remote::AssetPolicy`): the program's own folder,
//! or a URL on a host the developer listed. The client reads only that folder, and fetches only from the listed hosts. A file
//! that cannot be had from either is asked of the server, which sends its bytes.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ract_remote::is_safe_path;
use ureq::http::Uri;

/// Where the client reads and fetches the files the server names by path and digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assets {
    /// The folder that files from `Via::Local` are read from. The folder of the program by default.
    pub dir: Option<PathBuf>,
    /// The hosts that files from a URL may be fetched from, each `host` or `host:port`. None by default.
    pub hosts: Vec<String>,
}

impl Default for Assets {
    fn default() -> Self {
        let dir = std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf));
        Self { dir, hosts: Vec::new() }
    }
}

/// How long one fetch may take, from the request to its last byte.
const FETCH_TIMEOUT: Duration = Duration::from_secs(30);

/// A host that a URL may name: its name in lower case, and the port the list gave, if it gave one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Host {
    name: String,
    port: Option<u16>,
}

/// Parses the host entries of a list. Each entry is `host` or `host:port`, with no scheme, path, query or user part.
pub(crate) fn parse_hosts(entries: &[String]) -> Result<Vec<Host>, String> {
    entries
        .iter()
        .map(|entry| {
            if entry.is_empty() || entry.contains(['/', '?', '#', '@']) || entry.chars().any(char::is_whitespace) {
                return Err(format!("asset host {entry}: expected host or host:port"));
            }
            let uri: Uri = format!("http://{entry}").parse().map_err(|e| format!("asset host {entry}: {e}"))?;
            let name = uri.host().ok_or_else(|| format!("asset host {entry}: no host name"))?;
            Ok(Host { name: name.to_ascii_lowercase(), port: uri.port_u16() })
        })
        .collect()
}

/// Fetches the files that the server names by URL, from the listed hosts only. One agent serves them all.
pub(crate) struct Fetcher {
    hosts: Vec<Host>,
    agent: ureq::Agent,
    /// The largest file taken, in bytes.
    limit: usize,
}

impl Fetcher {
    pub(crate) fn new(hosts: Vec<Host>, limit: usize) -> Self {
        // The ring provider is passed explicitly: ureq would otherwise need aws-lc-rs for its default.
        let tls = ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::Rustls)
            .unversioned_rustls_crypto_provider(Arc::new({ #[allow(deprecated)] let p = rustls::crypto::ring::default_provider(); p }))
            .build();
        let config = ureq::Agent::config_builder()
            .tls_config(tls)
            .timeout_global(Some(FETCH_TIMEOUT))
            // A redirect may name a host that is not listed, so it is not followed: the answer counts as a failed fetch.
            .max_redirects(0)
            .max_redirects_will_error(false)
            .build();
        Self { hosts, agent: ureq::Agent::new_with_config(config), limit }
    }

    /// Whether `url` is an http or https address on a listed host. An entry with no port names the scheme's default port.
    pub(crate) fn allows(&self, url: &str) -> bool {
        let Ok(uri) = url.parse::<Uri>() else {
            return false;
        };
        let https = match uri.scheme_str() {
            Some("http") => false,
            Some("https") => true,
            _ => return false,
        };
        let Some(host) = uri.host() else {
            return false;
        };
        let default_port = if https { 443 } else { 80 };
        let port = uri.port_u16().unwrap_or(default_port);
        self.hosts
            .iter()
            .any(|known| known.name.eq_ignore_ascii_case(host) && known.port.unwrap_or(default_port) == port)
    }

    /// The bytes at `url`, if it answers 200 with no more than the limit. The caller has checked the host.
    pub(crate) fn get(&self, url: &str) -> Result<Vec<u8>, String> {
        let mut response = self.agent.get(url).call().map_err(|e| format!("{url}: {e}"))?;
        let status = response.status().as_u16();
        if status != 200 {
            return Err(format!("{url}: status {status}"));
        }
        response
            .body_mut()
            .with_config()
            .limit(self.limit as u64)
            .read_to_vec()
            .map_err(|e| format!("{url}: {e}"))
    }
}

/// The bytes of the file `path` in `dir`, if it is a file inside that folder. The path must be a plain relative path, and the
/// file, once its links are followed, must still be inside the folder.
pub(crate) fn read_local(dir: &Path, path: &str) -> Option<Vec<u8>> {
    if !is_safe_path(path) {
        return None;
    }
    let root = std::fs::canonicalize(dir).ok()?;
    let file = std::fs::canonicalize(root.join(path)).ok()?;
    if !file.starts_with(&root) {
        return None;
    }
    std::fs::read(file).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hosts(entries: &[&str]) -> Fetcher {
        let entries: Vec<String> = entries.iter().map(|e| e.to_string()).collect();
        Fetcher::new(parse_hosts(&entries).expect("valid entries"), 1024)
    }

    #[test]
    fn a_file_is_read_only_from_inside_its_folder() {
        let dir = std::env::temp_dir().join(format!("ract-assets-read-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("img")).unwrap();
        std::fs::write(dir.join("img/a.png"), b"pixels").unwrap();
        let outside = dir.with_extension("secret");
        std::fs::write(&outside, b"secret").unwrap();

        assert_eq!(read_local(&dir, "img/a.png"), Some(b"pixels".to_vec()));
        assert_eq!(read_local(&dir, "img/missing.png"), None);
        let up = format!("../ract-assets-read-{}.secret", std::process::id());
        assert_eq!(read_local(&dir, &up), None, "a path up the tree is refused");
        assert_eq!(read_local(&dir, outside.to_str().unwrap()), None, "an absolute path is refused");
        assert_eq!(read_local(&dir, "img\\a.png"), None, "a backslash path is refused");

        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_file(&outside).unwrap();
    }

    #[test]
    fn a_host_is_listed_with_its_port_or_the_scheme_default() {
        let fetcher = hosts(&["cdn.example.com", "127.0.0.1:8080"]);
        assert!(fetcher.allows("https://cdn.example.com/x/a.png"));
        assert!(fetcher.allows("https://CDN.example.com/x/a.png"), "a host name is case-blind");
        assert!(!fetcher.allows("https://cdn.example.com:8443/x/a.png"), "a port the list did not give is not that host");
        assert!(!fetcher.allows("https://evil.example.com/a.png"));
        assert!(fetcher.allows("http://127.0.0.1:8080/a.png"));
        assert!(!fetcher.allows("http://127.0.0.1:9/a.png"));
        assert!(!fetcher.allows("ftp://cdn.example.com/a.png"), "only http and https are fetched");
        assert!(!fetcher.allows("not a url"));
    }

    #[test]
    fn an_entry_with_a_path_a_user_or_nothing_is_refused() {
        for bad in ["cdn.example.com/assets", "user@cdn.example.com", "cdn.example.com?x", "", "cdn example.com"] {
            assert!(parse_hosts(&[bad.to_string()]).is_err(), "{bad:?} should be refused");
        }
    }
}
