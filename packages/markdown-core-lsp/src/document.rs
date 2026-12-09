//! One open document: its session, the snapshot every request reads, and
//! the ledger kept from each `EditDiff` (`docs/architecture/language-server.md`
//! §3).

use crate::ledger::Ledger;
use crate::position::{to_byte, Position};
use markdown_core::session::{DialectProfile, Edit, Session, SessionError, Snapshot, Unit};

/// An open document.
#[derive(Debug)]
pub struct Document {
    session: Session,
    snapshot: Snapshot,
    pub ledger: Ledger,
    /// The version the client gave with the last change.
    pub version: i64,
    /// The last semantic tokens sent, with their result id.
    pub tokens: Option<(String, Vec<u32>)>,
}

impl Document {
    /// Open `text` with `profile`.
    ///
    /// # Errors
    ///
    /// The session's error, if it refuses to open.
    pub fn open(text: &str, profile: DialectProfile, version: i64) -> Result<Self, SessionError> {
        Ok(Self::of(Session::open(text, profile)?, version))
    }

    /// The document of an open `session`.
    pub fn of(session: Session, version: i64) -> Self {
        let snapshot = session.snapshot();
        let ledger = Ledger::open(&snapshot);
        Self {
            session,
            snapshot,
            ledger,
            version,
            tokens: None,
        }
    }

    /// The snapshot of the last committed revision.
    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    /// Apply one content change: replace `range` (positions in `unit`), or
    /// the whole text when `range` is none, with `text`.
    ///
    /// # Errors
    ///
    /// The session's error; the document is then as it was.
    pub fn change(
        &mut self,
        range: Option<(Position, Position)>,
        text: &str,
        unit: Unit,
    ) -> Result<(), SessionError> {
        let source = self.snapshot.source_text();
        let edit = match range {
            Some((start, end)) => {
                let start = to_byte(source, start, unit);
                let end = to_byte(source, end, unit).max(start);
                Edit::replace(start, end, text)
            }
            None => narrowed(&self.snapshot.text(), text),
        };
        self.commit(&edit)
    }

    fn commit(&mut self, edit: &Edit) -> Result<(), SessionError> {
        let (snapshot, diff) = self
            .session
            .submit_edits(self.snapshot.revision(), std::slice::from_ref(edit))?;
        self.ledger.apply(&snapshot, &diff);
        self.snapshot = snapshot;
        Ok(())
    }

    /// Read the document with `profile` from now on: a whole-document pass,
    /// the one fallback of the session.
    ///
    /// # Errors
    ///
    /// The session's error; the document is then as it was.
    pub fn set_profile(&mut self, profile: DialectProfile) -> Result<(), SessionError> {
        let (snapshot, diff) = self
            .session
            .set_profile(self.snapshot.revision(), profile)?;
        self.ledger.apply(&snapshot, &diff);
        self.snapshot = snapshot;
        Ok(())
    }
}

/// The one edit that turns `old` into `new`: the middle between their
/// common prefix and suffix.
fn narrowed(old: &str, new: &str) -> Edit {
    let border = |text: &str, mut at: usize, up: bool| {
        while !text.is_char_boundary(at) {
            if up {
                at += 1;
            } else {
                at -= 1;
            }
        }
        at
    };
    let prefix = old
        .bytes()
        .zip(new.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    let prefix = border(old, prefix, false);
    let room = old.len().min(new.len()) - prefix;
    let suffix = old
        .bytes()
        .rev()
        .zip(new.bytes().rev())
        .take(room)
        .take_while(|(a, b)| a == b)
        .count();
    let old_end = border(old, old.len() - suffix, true);
    let new_end = new.len() - (old.len() - old_end);
    Edit::replace(prefix, old_end, &new[prefix..new_end])
}

#[cfg(test)]
mod tests {
    use super::narrowed;

    #[test]
    fn narrowed_keeps_characters_whole() {
        let edit = narrowed("aé b", "aè b");
        assert_eq!((edit.range.start, edit.range.end), (1, 3));
        assert_eq!(edit.text, "è");
        let edit = narrowed("abc", "abc");
        assert_eq!(
            (edit.range.start, edit.range.end, edit.text.as_str()),
            (3, 3, "")
        );
        let edit = narrowed("aaa", "aaaa");
        assert_eq!(
            (edit.range.start, edit.range.end, edit.text.as_str()),
            (3, 3, "a")
        );
    }
}
