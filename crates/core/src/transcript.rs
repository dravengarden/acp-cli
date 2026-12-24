//! The entries of a session, with bounded memory.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::model::{Item, ItemId};

/// Unique in the process, so that a cache cannot mix up entries of two transcripts.
static REVISION: AtomicU64 = AtomicU64::new(1);

/// Bytes of entries kept in memory. Older entries move to a temporary file without a name, readable only by this process.
pub const MEMORY: usize = 32 * 1024 * 1024;
/// Entries at the end that always stay in memory, because they are drawn and changed most.
const RECENT: usize = 64;

#[derive(Debug)]
struct Entry {
    id: ItemId,
    revision: u64,
    body: Body,
}

#[derive(Debug)]
enum Body {
    Memory { item: Item, bytes: usize },
    Disk { at: u64, len: usize },
}

/// Entries in order, each with a revision that changes when it does.
#[derive(Debug)]
pub struct Transcript {
    entries: Vec<Entry>,
    index: HashMap<ItemId, usize>,
    memory: usize,
    limit: usize,
    /// Everything before this has been considered for the file.
    moved: usize,
    file: Option<File>,
}

impl Default for Transcript {
    fn default() -> Self {
        Self::with_limit(MEMORY)
    }
}

impl Transcript {
    #[must_use]
    pub fn with_limit(limit: usize) -> Self {
        Self { entries: Vec::new(), index: HashMap::new(), memory: 0, limit, moved: 0, file: None }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Bytes of entries in memory.
    #[must_use]
    pub fn memory(&self) -> usize {
        self.memory
    }

    #[must_use]
    pub fn position(&self, id: &ItemId) -> Option<usize> {
        self.index.get(id).copied()
    }

    #[must_use]
    pub fn id(&self, at: usize) -> Option<&ItemId> {
        self.entries.get(at).map(|e| &e.id)
    }

    /// Changes whenever the entry does, and is never used twice in this process.
    #[must_use]
    pub fn revision(&self, at: usize) -> Option<u64> {
        self.entries.get(at).map(|e| e.revision)
    }

    /// The entry. Reading an old one may go to the file.
    ///
    /// # Panics
    /// If the temporary file cannot be read back, because then the session can no longer be shown correctly.
    #[must_use]
    pub fn get(&self, at: usize) -> Option<Cow<'_, Item>> {
        Some(match &self.entries.get(at)?.body {
            Body::Memory { item, .. } => Cow::Borrowed(item),
            Body::Disk { at, len } => {
                Cow::Owned(self.load(*at, *len).expect("the temporary transcript file is readable"))
            }
        })
    }

    /// Change the entry with `id`, or add it with `new` first.
    ///
    /// # Panics
    /// Like [`Transcript::get`].
    pub fn upsert(&mut self, id: &ItemId, new: impl FnOnce() -> Item, change: impl FnOnce(&mut Item)) {
        let at = self.position(id).unwrap_or_else(|| {
            let (at, item) = (self.entries.len(), new());
            let bytes = item.bytes();
            self.memory += bytes;
            self.index.insert(id.clone(), at);
            self.entries.push(Entry { id: id.clone(), revision: 0, body: Body::Memory { item, bytes } });
            at
        });
        self.entries[at].revision = REVISION.fetch_add(1, Ordering::Relaxed);
        if let Body::Disk { at: offset, len } = self.entries[at].body {
            let item = self.load(offset, len).expect("the temporary transcript file is readable");
            let bytes = item.bytes();
            self.memory += bytes;
            self.moved = self.moved.min(at);
            self.entries[at].body = Body::Memory { item, bytes };
        }
        if let Body::Memory { item, bytes } = &mut self.entries[at].body {
            change(item);
            let now = item.bytes();
            self.memory = self.memory - *bytes + now;
            *bytes = now;
        }
        if self.memory > self.limit {
            self.move_old();
        }
    }

    /// Remove everything from this entry on.
    pub fn truncate(&mut self, len: usize) {
        for entry in self.entries.drain(len.min(self.entries.len())..) {
            self.index.remove(&entry.id);
            if let Body::Memory { bytes, .. } = entry.body {
                self.memory -= bytes;
            }
        }
        self.moved = self.moved.min(len);
    }

    /// Move old entries to the file until half of the limit is free, so that this happens rarely.
    fn move_old(&mut self) {
        while self.memory > self.limit / 2 && self.moved + RECENT < self.entries.len() {
            let at = self.moved;
            if let Body::Memory { item, bytes } = &self.entries[at].body {
                let bytes = *bytes;
                let Ok(json) = serde_json::to_vec(item) else { return };
                // Without a file everything stays in memory, which is better than losing it.
                let Ok(offset) = self.store(&json) else { return };
                self.memory -= bytes;
                self.entries[at].body = Body::Disk { at: offset, len: json.len() };
            }
            self.moved += 1;
        }
    }

    fn store(&mut self, json: &[u8]) -> io::Result<u64> {
        if self.file.is_none() {
            self.file = Some(tempfile::tempfile()?);
        }
        let Some(file) = &mut self.file else { return Err(io::ErrorKind::NotFound.into()) };
        let at = file.seek(SeekFrom::End(0))?;
        file.write_all(json)?;
        Ok(at)
    }

    fn load(&self, at: u64, len: usize) -> io::Result<Item> {
        let mut file = self.file.as_ref().ok_or(io::ErrorKind::NotFound)?;
        let mut json = vec![0; len];
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut json)?;
        Ok(serde_json::from_slice(&json)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(item: &Item) -> &str {
        match item {
            Item::Assistant { text } => text,
            _ => panic!("not a message"),
        }
    }

    #[test]
    fn old_entries_leave_memory_and_come_back() {
        let mut t = Transcript::with_limit(200_000);
        for n in 0..2_000 {
            let id = ItemId(n.to_string());
            t.upsert(&id, || Item::Assistant { text: format!("{n} {}", "x".repeat(1_000)) }, |_| {});
            assert!(t.memory() <= 200_000, "{}", t.memory());
        }
        for n in [0, 700, 1_999] {
            assert!(text(&t.get(n).unwrap()).starts_with(&format!("{n} ")));
        }
        // A change of an entry that is on disk.
        let revision = t.revision(3).unwrap();
        t.upsert(
            &"3".into(),
            || unreachable!(),
            |item| {
                if let Item::Assistant { text } = item {
                    text.push_str(" more");
                }
            },
        );
        assert!(text(&t.get(3).unwrap()).ends_with(" more"));
        assert!(t.revision(3).unwrap() > revision);
        assert_eq!(t.len(), 2_000);
        // It leaves memory again.
        for n in 2_000..2_400 {
            t.upsert(&ItemId(n.to_string()), || Item::Assistant { text: "x".repeat(1_000) }, |_| {});
        }
        assert!(t.memory() <= 200_000);
        assert!(text(&t.get(3).unwrap()).ends_with(" more"));
    }

    #[test]
    fn the_end_can_be_removed() {
        let mut t = Transcript::with_limit(20_000);
        for n in 0..200 {
            t.upsert(&ItemId(n.to_string()), || Item::Assistant { text: "x".repeat(1_000) }, |_| {});
        }
        t.truncate(3);
        assert_eq!((t.len(), t.position(&"3".into()), t.memory()), (3, None, 0));
        t.upsert(&"3".into(), || Item::Assistant { text: "new".into() }, |_| {});
        assert_eq!(text(&t.get(3).unwrap()), "new");
        t.truncate(9);
        assert_eq!(t.len(), 4);
    }

    #[test]
    fn one_huge_entry_is_kept() {
        let mut t = Transcript::with_limit(1_000);
        t.upsert(&"a".into(), || Item::Assistant { text: "x".repeat(5_000) }, |_| {});
        assert_eq!(text(&t.get(0).unwrap()).len(), 5_000);
    }
}
