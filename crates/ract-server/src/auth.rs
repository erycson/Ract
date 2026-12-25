//! Who may have a session: the credentials the server knows, and whose they are. A credential is held only as its SHA-256, and
//! is in no error, log or `Debug`.

use std::fmt;
use std::path::{Path, PathBuf};

use ring::digest::{digest, SHA256, SHA256_OUTPUT_LEN};
use subtle::{Choice, ConditionallySelectable, ConstantTimeEq};
use zeroize::Zeroizing;

/// How the server decides whose a client is. The client's credential is in the `Authorization: Bearer` header of its
/// handshake, and one that is nobody's gets HTTP 401.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Auth {
    /// Whoever can connect has a session.
    #[default]
    None,
    /// A file with a line `name:secret` for each credential. Empty lines and those that start with `#` are left out. It is read
    /// again when it changes, and a session whose name is gone from it, or has another secret, ends. One with no credential in
    /// it is taken for a mistake and not read.
    Tokens(PathBuf),
    /// The address of a login service, `https://`, or `http://` on this machine. It gets a `POST` with the client's credential in
    /// the same header, and has 5 s to answer 200 with `{"user": "name"}`. Status 401 or 403 refuses the client with 401. After
    /// any other answer, or none, the client gets 503 and tries again later. A credential that it took is not asked about again for 60 s
    /// when its client connects anew. While the client is connected it is, every `Options::auth_recheck`.
    Url(String),
}

pub(crate) type Hash = [u8; SHA256_OUTPUT_LEN];

/// The SHA-256 of a credential, or of a session's token.
pub(crate) fn hash(secret: impl AsRef<[u8]>) -> Hash {
    let mut hash = Hash::default();
    hash.copy_from_slice(digest(&SHA256, secret.as_ref()).as_ref());
    hash
}

/// The longest name of a user, in bytes.
const MAX_USER_BYTES: usize = 256;

/// Whether `name` may be a user's: it is shown to people and put in the log.
pub(crate) fn is_user(name: &str) -> bool {
    !name.is_empty() && name.len() <= MAX_USER_BYTES && !name.chars().any(char::is_control)
}

/// A credential kept to be shown again. It is wiped when it is dropped, and is in no `Debug`.
pub(crate) struct Secret(Zeroizing<String>);

impl Secret {
    pub(crate) fn new(credential: &str) -> Self {
        Self(Zeroizing::new(credential.to_string()))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret")
    }
}

/// The credentials of a file.
pub(crate) struct Tokens(Vec<(Hash, String)>);

impl fmt::Debug for Tokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Tokens({})", self.0.len())
    }
}

impl Tokens {
    pub(crate) fn read(path: &Path) -> Result<Self, String> {
        let text = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let text = String::from_utf8(text).map_err(|_| format!("{}: it is not UTF-8 text", path.display()))?;
        Self::parse(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// An error names the line and never repeats it: it may be a secret with no name before it.
    fn parse(text: &str) -> Result<Self, String> {
        let mut tokens: Vec<(Hash, String)> = Vec::new();
        for (at, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
            let (line, at) = (line.trim(), at + 1);
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (name, secret) = line.split_once(':').ok_or(format!("line {at} is not `name:secret`"))?;
            let (name, secret) = (name.trim_end(), secret.trim_start());
            if !is_user(name) {
                return Err(format!("line {at} has no name, or one that cannot be used"));
            }
            if secret.is_empty() {
                return Err(format!("line {at} has an empty secret"));
            }
            // What a client can send in a header.
            if !secret.bytes().all(|byte| byte.is_ascii_graphic()) {
                return Err(format!("line {at}: a secret is of ASCII letters, digits and signs, with no spaces"));
            }
            let hash = hash(secret);
            if tokens.iter().any(|(_, known)| known == name) {
                return Err(format!("line {at} repeats a name"));
            }
            if tokens.iter().any(|(known, _)| *known == hash) {
                return Err(format!("line {at} repeats the secret of another name"));
            }
            tokens.push((hash, name.to_string()));
        }
        if tokens.is_empty() {
            return Err("there is no credential in it".to_string());
        }
        Ok(Self(tokens))
    }

    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether the credential with this hash is still the one of `user`.
    pub(crate) fn has(&self, hash: &Hash, user: &str) -> bool {
        self.0.iter().any(|(known, name)| known == hash && name == user)
    }

    /// Whose `credential` is. The time it takes tells nothing about the secrets, nor about which one it is: every hash is
    /// compared whole.
    pub(crate) fn user_of(&self, credential: &str) -> Option<String> {
        let given = hash(credential);
        let (mut found, mut at) = (Choice::from(0), 0u32);
        for (index, (known, _)) in (0u32..).zip(&self.0) {
            let same = known[..].ct_eq(&given[..]);
            at.conditional_assign(&index, same);
            found |= same;
        }
        bool::from(found).then(|| self.0[at as usize].1.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_credential_is_its_users_and_nobody_elses() {
        let tokens = Tokens::parse("\u{feff}# who may come in\r\n\r\nana:one:two\r\n  Zé da Silva : three \n").unwrap();
        assert_eq!(tokens.len(), 2);
        assert_eq!(tokens.user_of("one:two").as_deref(), Some("ana"));
        assert_eq!(tokens.user_of("three").as_deref(), Some("Zé da Silva"));
        for wrong in ["", "one", "one:two ", "ana:one:two", "Three"] {
            assert_eq!(tokens.user_of(wrong), None, "{wrong:?}");
        }
    }

    #[test]
    fn a_file_that_cannot_be_meant_is_an_error_that_says_no_secret() {
        for (text, why) in [
            ("ana:hush\nhush", "line 2"),
            ("ana:", "empty secret"),
            (":hush", "no name"),
            ("ana:hush\nana:hush2", "repeats a name"),
            ("ana:hush\nbia:hush", "repeats the secret"),
            ("ana:hush hush", "no spaces"),
            ("ana:hüsh-hush", "ASCII"),
            ("# nobody\n", "no credential"),
        ] {
            let error = Tokens::parse(text).expect_err(text);
            assert!(error.contains(why), "{text:?}: {error}");
            assert!(!error.contains("hush"), "{error}");
        }
        assert!(!format!("{:?}", Tokens::parse("ana:hush").unwrap()).contains("hush"));
        assert!(!format!("{:?}", Secret::new("hush")).contains("hush"));
    }
}
