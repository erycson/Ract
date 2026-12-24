//! An edit of a text input in `PointerMode::Tree`: what it changes, and not the text it leaves. The app may have changed the
//! text since the user saw it, so each end makes the edit on the text it has.

use serde::{Deserialize, Serialize};

use crate::tree::{text, MAX_CHANGE_BYTES};

/// `removed` bytes of a text give way to `inserted`.
///
/// Places and lengths are bytes of UTF-8 in the text the user edited. That may not be the text the edit is made on, so
/// `apply` holds them inside it, and moves one that falls inside a character to the character's start.
///
/// An edit at the end of its text is one at the end of any other, as the keys would make it: what follows "12" goes behind
/// the slash of "12/" when the app put one there, and a Backspace takes the app's last character. Any other edit keeps its
/// distance from the start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextEdit {
    /// The bytes in front of the edit. None is an edit up to the end of the text: `removed` counts its last bytes.
    pub at: Option<u32>,
    pub removed: u32,
    #[serde(deserialize_with = "text::<_, MAX_CHANGE_BYTES>")]
    pub inserted: String,
}

impl TextEdit {
    /// The smallest edit that makes `new` of `old`. None when they are the same.
    pub fn between(old: &str, new: &str) -> Option<Self> {
        if old == new {
            return None;
        }
        let same = |(a, b): &(char, char)| a == b;
        let front: usize = old.chars().zip(new.chars()).take_while(same).map(|(c, _)| c.len_utf8()).sum();
        let (old, new) = (&old[front..], &new[front..]);
        let back: usize = old.chars().rev().zip(new.chars().rev()).take_while(same).map(|(c, _)| c.len_utf8()).sum();
        Some(Self {
            at: (back > 0).then_some(front as u32),
            removed: (old.len() - back) as u32,
            inserted: new[..new.len() - back].to_string(),
        })
    }

    /// `text` with the edit made on it.
    pub fn apply(&self, text: &str) -> String {
        let removed = self.removed as usize;
        let (start, end) = match self.at {
            None => (text.len().saturating_sub(removed), text.len()),
            Some(at) => (at as usize, (at as usize).saturating_add(removed)),
        };
        let (start, end) = (floor(text, start), floor(text, end));
        [&text[..start], &self.inserted, &text[end..]].concat()
    }

    /// Makes one edit of this and `next`, which was made on the text this one left. Returns `next` back when they are not
    /// both at the end of the text, or when one edit would insert too much.
    pub fn join(&mut self, next: Self) -> Result<(), Self> {
        let kept = self.inserted.len().saturating_sub(next.removed as usize);
        if self.at.is_some() || next.at.is_some() || kept + next.inserted.len() > MAX_CHANGE_BYTES {
            return Err(next);
        }
        self.removed += next.removed - (self.inserted.len() - kept) as u32;
        self.inserted.truncate(floor(&self.inserted, kept));
        self.inserted.push_str(&next.inserted);
        Ok(())
    }

    /// The edits to make in order for this one, each of which inserts at most `max` bytes. `max` is at least a character.
    pub fn split(mut self, max: usize) -> Vec<Self> {
        let mut out = Vec::new();
        while self.inserted.len() > max {
            let rest = self.inserted.split_off(floor(&self.inserted, max));
            let next = Self { at: self.at.map(|at| at + self.inserted.len() as u32), removed: 0, inserted: rest };
            out.push(std::mem::replace(&mut self, next));
        }
        out.push(self);
        out
    }
}

/// The start of the character of `text` that byte `at` is in, or the end of `text` if `at` is past it.
fn floor(text: &str, at: usize) -> usize {
    (0..=at.min(text.len())).rev().find(|&at| text.is_char_boundary(at)).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(at: Option<u32>, removed: u32, inserted: &str) -> TextEdit {
        TextEdit { at, removed, inserted: inserted.into() }
    }

    #[test]
    fn an_edit_is_the_smallest_change_and_gives_the_new_text() {
        let cases = [
            ("", "a", edit(None, 0, "a")),
            ("ab", "abc", edit(None, 0, "c")),
            ("ab", "a", edit(None, 1, "")),
            ("aé", "a", edit(None, 2, "")),
            ("a😀", "aé", edit(None, 4, "é")),
            // The caret in the middle, and one paste over the whole text.
            ("abcd", "abXcd", edit(Some(2), 0, "X")),
            ("ação", "aço", edit(Some(3), 2, "")),
            ("aaa", "aaaa", edit(None, 0, "a")),
            ("old", "new text", edit(None, 3, "new text")),
        ];
        for (old, new, want) in cases {
            assert_eq!(TextEdit::between(old, new), Some(want.clone()), "{old:?} -> {new:?}");
            assert_eq!(want.apply(old), new);
        }
        assert_eq!(TextEdit::between("same", "same"), None);
    }

    #[test]
    fn an_edit_on_another_text_stays_inside_it_and_on_its_characters() {
        let cases = [
            // The app emptied the field.
            (edit(Some(3), 0, "d"), "", "d"),
            (edit(None, 0, "d"), "", "d"),
            (edit(None, 3, "d"), "", "d"),
            (edit(Some(3), 2, ""), "abcd", "abc"),
            // The app made the text longer, or put other characters in it.
            (edit(None, 0, "3"), "12/", "12/3"),
            (edit(Some(1), 0, "x"), "é", "xé"),
            (edit(Some(1), 1, "x"), "é1", "x1"),
            (edit(None, 1, ""), "aé", "a"),
            (edit(Some(u32::MAX), u32::MAX, "x"), "ab", "abx"),
        ];
        for (edit, text, want) in cases {
            assert_eq!(edit.apply(text), want, "{edit:?} on {text:?}");
        }
    }

    #[test]
    fn joined_edits_are_the_edits_one_after_the_other() {
        let texts = ["ab", "abc", "abcé", "abc", "ab", "a", "", "x", "😀", "😀y"];
        let mut joined = TextEdit::between("ab", "abc").unwrap();
        for pair in texts.windows(2).skip(1) {
            joined.join(TextEdit::between(pair[0], pair[1]).unwrap()).unwrap();
            assert_eq!(joined.apply("ab"), pair[1]);
        }
        let middle = edit(Some(1), 0, "x");
        assert_eq!(joined.join(middle.clone()), Err(middle));
        let mut full = edit(None, 0, &"x".repeat(MAX_CHANGE_BYTES));
        assert!(full.join(edit(None, 0, "y")).is_err());
        full.join(edit(None, 1, "y")).unwrap();
    }

    #[test]
    fn a_long_edit_is_split_between_characters() {
        for at in [Some(2), None] {
            let long = edit(at, 1, &"aé".repeat(10));
            let parts = long.clone().split(4);
            assert!(parts.len() > 7 && parts.iter().all(|part| part.inserted.len() <= 4));
            for text in ["abcdef", "é"] {
                assert_eq!(parts.iter().fold(text.to_string(), |text, part| part.apply(&text)), long.apply(text), "{at:?} {text:?}");
            }
        }
        assert_eq!(edit(None, 0, "a").split(4).len(), 1);
    }
}
