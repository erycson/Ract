//! Where the bytes of an asset file come from. The developer chooses it per path (`ract-server --assets`): the server sends
//! the bytes, as it always has; or the client reads the file from the program's own folder; or the client fetches it from a
//! URL. For the last two the server sends a reference and the file's SHA-256 digest, and the client checks the digest before
//! it uses the bytes. If the client cannot get a file its own way, it asks the server for the bytes (`ClientMsg::Want`).

use serde::{Deserialize, Serialize};

/// The SHA-256 digest of an asset file's bytes.
pub type Digest = [u8; 32];

/// Where the client takes an asset from, as a reference names it. `Local` is the program's asset folder, with the file's
/// path below it. `Url` is a base URL, with the file's path appended to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Via {
    Local,
    Url(String),
    /// From the server, which the client asks for it (`ClientMsg::Want`). Only images are named this way: the file as it is
    /// stored, which is far smaller than its pixels.
    Server,
}

/// Where the developer says an asset comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Source {
    /// The server sends the bytes.
    Server,
    /// The client's own copy, in the program's asset folder. The server sends a reference only.
    Local,
    /// A base URL the client fetches the file from. The server sends a reference only.
    Url(String),
}

/// Which source each asset uses: the source of its longest matching path prefix, or the default when no prefix matches.
/// The default is `Server`, so a server with no rules sends what it always has.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetPolicy {
    default: Source,
    /// The prefixes, written without slashes at either end, with the source each one names.
    rules: Vec<(String, Source)>,
}

impl Default for AssetPolicy {
    fn default() -> Self {
        Self::new(Source::Server)
    }
}

impl AssetPolicy {
    pub fn new(default: Source) -> Self {
        Self { default, rules: Vec::new() }
    }

    /// Sets the source of the files under `prefix`: a folder of the app, or one file's path. A rule for the same prefix
    /// replaces the earlier one. A prefix that is not a path inside the app's folder is an error.
    pub fn with_rule(mut self, prefix: &str, source: Source) -> Result<Self, String> {
        let prefix = prefix.trim_matches('/');
        if !is_safe_path(prefix) {
            return Err(format!("{prefix:?} is not a path inside the app's folder"));
        }
        self.rules.retain(|(old, _)| old != prefix);
        self.rules.push((prefix.to_string(), source));
        Ok(self)
    }

    /// The source of the file at `path`.
    pub fn source_of(&self, path: &str) -> &Source {
        self.rules
            .iter()
            .filter(|(prefix, _)| names(prefix, path))
            .max_by_key(|(prefix, _)| prefix.len())
            .map_or(&self.default, |(_, source)| source)
    }

    /// Where the client takes the file at `path` from, or None when the server sends its bytes.
    pub fn via(&self, path: &str) -> Option<Via> {
        match self.source_of(path) {
            Source::Server => None,
            Source::Local => Some(Via::Local),
            Source::Url(base) => Some(Via::Url(base.clone())),
        }
    }
}

/// Whether `prefix` is `path` itself or a folder above it.
fn names(prefix: &str, path: &str) -> bool {
    path == prefix || path.strip_prefix(prefix).is_some_and(|rest| rest.starts_with('/'))
}

/// Whether `path` names a file inside the app's folder: relative, with no empty, `.` or `..` part, and no `\` or `:`.
pub fn is_safe_path(path: &str) -> bool {
    !path.is_empty()
        && !path.contains(['\\', ':'])
        && path.split('/').all(|part| !part.is_empty() && part != "." && part != "..")
}

/// The URL of the file at `path` under `base`: each part of the path percent-encoded, joined to `base` with slashes.
pub fn asset_url(base: &str, path: &str) -> String {
    let encoded: Vec<String> = path.split('/').map(percent_encode).collect();
    format!("{}/{}", base.trim_end_matches('/'), encoded.join("/"))
}

fn percent_encode(part: &str) -> String {
    let mut out = String::with_capacity(part.len());
    for byte in part.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Reads a source as the developer writes it: `server`, `local`, or `url:` and an http or https base URL.
pub fn parse_source(text: &str) -> Result<Source, String> {
    match text {
        "server" => Ok(Source::Server),
        "local" => Ok(Source::Local),
        _ => {
            let base = text.strip_prefix("url:").ok_or_else(|| format!("{text:?} is not server, local or url:BASE"))?;
            if !(base.starts_with("http://") || base.starts_with("https://")) || base.contains(['?', '#', ' ']) {
                return Err(format!("{base:?} is not an http or https base URL without a query"));
            }
            Ok(Source::Url(base.trim_end_matches('/').to_string()))
        }
    }
}

/// Reads one rule as the developer writes it: `PREFIX=SOURCE`, where the source is as `parse_source` reads it.
pub fn parse_rule(text: &str) -> Result<(String, Source), String> {
    let (prefix, source) = text.split_once('=').ok_or_else(|| format!("{text:?} is not PREFIX=SOURCE"))?;
    Ok((prefix.to_string(), parse_source(source)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_is_the_server_for_every_path() {
        let policy = AssetPolicy::default();
        assert_eq!(policy.via("img/a.png"), None);
        assert_eq!(policy.source_of("fonts/x.woff2"), &Source::Server);
    }

    #[test]
    fn the_longest_prefix_that_names_a_file_decides_its_source() {
        let policy = AssetPolicy::new(Source::Server)
            .with_rule("img", Source::Local)
            .unwrap()
            .with_rule("img/hero.png", Source::Url("https://cdn.example.com".to_string()))
            .unwrap();
        assert_eq!(policy.via("img/hero.png"), Some(Via::Url("https://cdn.example.com".to_string())));
        assert_eq!(policy.via("img/logo.png"), Some(Via::Local));
        assert_eq!(policy.via("imgs/logo.png"), None, "a prefix names whole parts of a path only");
        assert_eq!(policy.via("img"), Some(Via::Local), "a folder names its own path");
    }

    #[test]
    fn a_rule_for_the_same_prefix_replaces_the_earlier_one() {
        let policy = AssetPolicy::default().with_rule("fonts", Source::Local).unwrap().with_rule("/fonts/", Source::Server).unwrap();
        assert_eq!(policy.via("fonts/a.woff2"), None);
    }

    #[test]
    fn a_prefix_outside_the_app_folder_is_refused() {
        for prefix in ["", "/", "../x", "a/../b", "a\\b", "c:x", "a//b"] {
            assert!(AssetPolicy::default().with_rule(prefix, Source::Local).is_err(), "{prefix:?}");
        }
    }

    #[test]
    fn a_url_keeps_each_part_of_the_path_escaped() {
        assert_eq!(
            asset_url("https://cdn.example.com/app/", "img/a b#1.png"),
            "https://cdn.example.com/app/img/a%20b%231.png"
        );
        assert_eq!(asset_url("http://127.0.0.1:8080", "x.woff2"), "http://127.0.0.1:8080/x.woff2");
    }

    #[test]
    fn sources_and_rules_are_read_as_the_developer_writes_them() {
        assert_eq!(parse_source("server"), Ok(Source::Server));
        assert_eq!(parse_source("local"), Ok(Source::Local));
        assert_eq!(parse_source("url:https://cdn.example.com/app/"), Ok(Source::Url("https://cdn.example.com/app".to_string())));
        for bad in ["url:ftp://x", "url:https://x/?a=b", "cdn", "url:"] {
            assert!(parse_source(bad).is_err(), "{bad}");
        }
        assert_eq!(parse_rule("img=local"), Ok(("img".to_string(), Source::Local)));
        assert!(parse_rule("img").is_err());
    }

    #[test]
    fn only_relative_paths_inside_the_folder_are_safe() {
        assert!(is_safe_path("a/b.png") && is_safe_path("fonts/x.woff2"));
        for bad in ["", "/a", "a//b", "a/../b", "./a", "a\\b", "c:x", "a/"] {
            assert!(!is_safe_path(bad), "{bad:?}");
        }
    }
}
