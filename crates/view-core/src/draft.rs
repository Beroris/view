//! A text file that's open for editing: what it held when it was read, whether another program
//! has changed it since, and the bytes a save should write.

use crate::recovery::hash;
use crate::text_form::{Decoded, Unencodable, decode};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Why a file can be looked at but not edited.
#[derive(Debug)]
pub enum ReadOnly {
    /// It's over the size it was asked to stay under.
    TooBig,
    /// Reading it as text loses something, so saving it would too.
    NotPlainText,
    Unreadable(std::io::Error),
}

/// The file on the disk, next to what was last read from it or saved to it.
#[derive(Debug)]
pub enum OnDisk {
    Same,
    Changed,
    Gone,
    Unreadable(std::io::Error),
}

/// A file's size and time, which say cheaply that nothing has written to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    length: u64,
    modified: SystemTime,
}

impl Stamp {
    fn of(meta: &std::fs::Metadata) -> Option<Stamp> {
        Some(Stamp { length: meta.len(), modified: meta.modified().ok()? })
    }
}

#[derive(Debug)]
pub struct Draft {
    path: PathBuf,
    saved: Decoded,
    /// The file as it was opened, if it mixed line endings: undo can bring back a line that was
    /// saved without.
    first: Option<Decoded>,
    /// None when it isn't known, and then the file is read again to compare.
    stamp: Option<Stamp>,
    /// Which bytes of the file the text was made from. A recovered text keeps the mark it had.
    mark: u64,
    /// The text being edited was made from other bytes than the file held.
    outdated: bool,
}

/// A file's bytes, and its stamp if nothing wrote to it while it was being read.
fn read(path: &Path, most: u64) -> std::io::Result<Option<(Vec<u8>, Option<Stamp>)>> {
    let mut file = std::fs::File::open(path)?;
    let before = file.metadata()?;
    if before.len() > most {
        return Ok(None);
    }
    let mut bytes = Vec::with_capacity(before.len() as usize);
    // One more than allowed, to notice a file that's still growing.
    (&mut file).take(most.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > most {
        return Ok(None);
    }
    let stamp = Stamp::of(&before).filter(|s| s.length == bytes.len() as u64 && file.metadata().ok().and_then(|m| Stamp::of(&m)) == Some(*s));
    Ok(Some((bytes, stamp)))
}

impl Draft {
    /// Read `path` to edit it, if it's `most` bytes or less and can be written back exactly.
    pub fn open(path: &Path, most: u64) -> Result<Draft, ReadOnly> {
        let (bytes, stamp) = read(path, most).map_err(ReadOnly::Unreadable)?.ok_or(ReadOnly::TooBig)?;
        let saved = decode(&bytes);
        // Tried, not trusted: what comes back out has to be what went in.
        if !saved.can_edit() || saved.save(&saved.text).ok().as_deref() != Some(&bytes[..]) {
            return Err(ReadOnly::NotPlainText);
        }
        let first = saved.endings.is_some().then(|| saved.clone());
        Ok(Draft { path: path.to_path_buf(), saved, first, stamp, mark: hash(bytes), outdated: false })
    }

    /// For recovered text whose file can't be edited as it is now, such as one that was only
    /// half written when the PC stopped. Saving over it asks first.
    pub fn recovered(copy: &crate::recovery::Copy) -> Draft {
        let saved = Decoded { text: String::new(), form: copy.form, endings: None, looks_binary: false, lossy: false };
        Draft { path: PathBuf::from(&copy.path), saved, first: None, stamp: None, mark: copy.was, outdated: true }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The text as last read or saved, and how it's written.
    pub fn saved(&self) -> &Decoded {
        &self.saved
    }

    /// Which bytes of the file the text was made from, for a recovery copy to say.
    pub fn mark(&self) -> u64 {
        self.mark
    }

    /// The text comes from a recovery copy made when the file had this mark. If the file has
    /// been written to since, it counts as changed until it's saved from here.
    pub fn based_on(&mut self, mark: u64) {
        self.outdated = mark != self.mark;
        self.mark = mark;
    }

    pub fn is_changed(&self, now: &str) -> bool {
        self.saved.text != now
    }

    /// The bytes to write once the text has become `now`.
    pub fn bytes(&self, now: &str) -> Result<Vec<u8>, Unencodable> {
        self.saved.save_after(self.first.as_ref(), now)
    }

    /// Whether the file is still, byte for byte, what this was made from or last saved. `fresh`
    /// is the same file, read just now. Then what could be undone here still can be.
    pub fn goes_on_from(&self, fresh: &Draft) -> bool {
        // Its size and time could be the same with other words in it, so not by those alone.
        self.path == fresh.path && self.mark == fresh.mark && matches!(self.on_disk(), OnDisk::Same)
    }

    /// Whether another program has written to the file or deleted it. To ask before every save.
    pub fn on_disk(&self) -> OnDisk {
        let meta = match std::fs::metadata(&self.path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == ErrorKind::NotFound => return OnDisk::Gone,
            Err(e) => return OnDisk::Unreadable(e),
        };
        if self.outdated {
            return OnDisk::Changed;
        }
        if self.stamp.is_some() && Stamp::of(&meta) == self.stamp {
            return OnDisk::Same;
        }
        // A new time alone isn't a change: copying and syncing programs set it.
        let Ok(ours) = self.saved.save(&self.saved.text) else { return OnDisk::Changed };
        match read(&self.path, ours.len() as u64) {
            Ok(Some((theirs, _))) if theirs == ours => OnDisk::Same,
            Ok(_) => OnDisk::Changed,
            Err(e) if e.kind() == ErrorKind::NotFound => OnDisk::Gone,
            Err(e) => OnDisk::Unreadable(e),
        }
    }

    /// Take `bytes`, which were just written, as what the file holds. It's read back, so false
    /// means the disk doesn't have them and the text still counts as unsaved.
    pub fn written(&mut self, bytes: &[u8]) -> bool {
        match read(&self.path, bytes.len() as u64) {
            Ok(Some((there, stamp))) if there == bytes => {
                self.saved = self.saved.again(bytes);
                self.stamp = stamp;
                self.mark = hash(there);
                self.outdated = false;
                true
            }
            _ => false,
        }
    }
}

/// What went wrong with a file, in words that say what to do about it. Windows' own words are kept
/// for anything rarer.
pub fn in_words(error: &std::io::Error) -> String {
    // Already said by View itself.
    if let Some(said) = error.get_ref() {
        return said.to_string();
    }
    #[cfg(windows)]
    match error.raw_os_error() {
        // Held open by a program that shares it with nobody, or locked in part.
        Some(32 | 33) => return "Another program is using the file. Close it there, then try again.".into(),
        // The network path, name or connection, or the whole drive.
        Some(3 | 21 | 53 | 55 | 59 | 64 | 67 | 121 | 1167 | 1231) => return "The drive or folder it's in can't be reached.".into(),
        _ => {}
    }
    match error.kind() {
        ErrorKind::PermissionDenied => "Windows doesn't allow it. The file may be read-only or protected.".into(),
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded => "The disk is full. Free some space, then try again.".into(),
        ErrorKind::ReadOnlyFilesystem => "The disk is write-protected.".into(),
        _ => error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, bytes: &[u8]) -> PathBuf {
        let path = std::env::temp_dir().join(format!("view-draft-{name}-{}.txt", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn set_time(path: &Path, seconds: u64) {
        let time = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds);
        std::fs::File::options().write(true).open(path).unwrap().set_modified(time).unwrap();
    }

    #[test]
    fn saving_twice_keeps_the_files_own_form() {
        // Windows-1252 with mixed endings. Without its one accent the file would pass for UTF-8.
        let path = file("twice", b"caf\xe9\r\none\ntwo\r\n");
        let mut draft = Draft::open(&path, 100).unwrap();
        for (now, expected) in [("cafe\none\ntwo\n", &b"cafe\r\none\ntwo\r\n"[..]), ("caf\u{e9}\none\ntwo\n", b"caf\xe9\r\none\ntwo\r\n")] {
            assert!(draft.is_changed(now));
            let bytes = draft.bytes(now).unwrap();
            assert_eq!(bytes, expected);
            std::fs::write(&path, &bytes).unwrap();
            assert!(draft.written(&bytes));
            assert!(!draft.is_changed(now));
            assert!(matches!(draft.on_disk(), OnDisk::Same));
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn undoing_past_a_save_brings_back_each_lines_own_ending() {
        let bytes = b"a\r\nb\nc\r\nd\r\ne";
        // A line taken out, all but one, all of them, and one made two and then one again.
        for less in [&["a\nc\nd\ne"][..], &["b"], &[""], &["a\nB\nx\nc\nd\ne", "a\nB\nc\nd\ne"]] {
            let path = file("undone", bytes);
            let mut draft = Draft::open(&path, 100).unwrap();
            for &now in less.iter().chain(&["a\nb\nc\nd\ne"]) {
                let new = draft.bytes(now).unwrap();
                std::fs::write(&path, &new).unwrap();
                assert!(draft.written(&new));
            }
            assert_eq!(std::fs::read(&path).unwrap(), bytes, "{less:?}");
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn undo_goes_on_only_from_the_same_file() {
        let path = file("goes-on", b"caf\xe9\r\n");
        let mut draft = Draft::open(&path, 100).unwrap();
        assert!(draft.goes_on_from(&Draft::open(&path, 100).unwrap()));
        // Saved without its accent, the file passes for UTF-8. It's still the same one, and what
        // undo brings back is written as it was.
        let bytes = draft.bytes("cafe\n").unwrap();
        std::fs::write(&path, &bytes).unwrap();
        assert!(draft.written(&bytes));
        assert!(draft.goes_on_from(&Draft::open(&path, 100).unwrap()));
        assert_eq!(draft.bytes("caf\u{e9}\n").unwrap(), b"caf\xe9\r\n");
        // Other words at the same length and the same time.
        let time = std::fs::metadata(&path).unwrap().modified().unwrap();
        std::fs::write(&path, b"CAFE\r\n").unwrap();
        std::fs::File::options().write(true).open(&path).unwrap().set_modified(time).unwrap();
        assert!(!draft.goes_on_from(&Draft::open(&path, 100).unwrap()));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn another_programs_change_is_noticed() {
        let path = file("changed", b"mine");
        let draft = Draft::open(&path, 100).unwrap();
        assert!(matches!(draft.on_disk(), OnDisk::Same));
        // The same words with a new time are no change. Other words are, at the same length.
        set_time(&path, 1_000_000);
        assert!(matches!(draft.on_disk(), OnDisk::Same));
        std::fs::write(&path, b"ours").unwrap();
        set_time(&path, 2_000_000);
        assert!(matches!(draft.on_disk(), OnDisk::Changed));
        std::fs::write(&path, b"mine and more").unwrap();
        assert!(matches!(draft.on_disk(), OnDisk::Changed));
        std::fs::remove_file(&path).unwrap();
        assert!(matches!(draft.on_disk(), OnDisk::Gone));
    }

    #[test]
    fn a_save_that_didnt_arrive_isnt_believed() {
        let path = file("lost", b"old");
        let mut draft = Draft::open(&path, 100).unwrap();
        assert!(!draft.written(b"new"));
        assert!(draft.is_changed("new"));
        std::fs::remove_file(&path).unwrap();
        assert!(!draft.written(b"new"));
    }

    #[test]
    fn what_cant_be_written_back_stays_read_only() {
        let path = file("readonly", b"PK\x03\x04\0\0text");
        assert!(matches!(Draft::open(&path, 100), Err(ReadOnly::NotPlainText)));
        assert!(matches!(Draft::open(&path, 5), Err(ReadOnly::TooBig)));
        // Half a character at the end of UTF-16.
        std::fs::write(&path, b"\xff\xfea\0b").unwrap();
        assert!(matches!(Draft::open(&path, 100), Err(ReadOnly::NotPlainText)));
        std::fs::remove_file(&path).unwrap();
        assert!(matches!(Draft::open(&path, 100), Err(ReadOnly::Unreadable(_))));
    }

    #[test]
    fn an_empty_file_can_be_written_in() {
        let path = file("empty", b"");
        let draft = Draft::open(&path, 100).unwrap();
        assert_eq!(draft.bytes("a\nb").unwrap(), b"a\r\nb");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn text_is_recovered_when_its_file_was_left_half_written() {
        let path = file("half", b"caf\xe9\r\nmo\0\0\0\0");
        assert!(matches!(Draft::open(&path, 100), Err(ReadOnly::NotPlainText)));
        let copy = crate::recovery::Copy { path: path.to_string_lossy().into(), text: "caf\u{e9}\nmore".into(), form: crate::text_form::decode(b"caf\xe9\r\n").form, owner: crate::recovery::Owner { process: 1, started: 1 }, was: 7 };
        let mut draft = Draft::recovered(&copy);
        assert_eq!(draft.mark(), 7);
        assert!(matches!(draft.on_disk(), OnDisk::Changed));
        let bytes = draft.bytes(&copy.text).unwrap();
        assert_eq!(bytes, b"caf\xe9\r\nmore");
        std::fs::write(&path, &bytes).unwrap();
        assert!(draft.written(&bytes) && matches!(draft.on_disk(), OnDisk::Same));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn recovered_text_doesnt_silently_replace_a_newer_file() {
        let path = file("recovered", b"old");
        let mark = Draft::open(&path, 100).unwrap().mark();
        let mut same = Draft::open(&path, 100).unwrap();
        same.based_on(mark);
        assert!(matches!(same.on_disk(), OnDisk::Same));
        // Written to between the crash and now.
        std::fs::write(&path, b"new").unwrap();
        let mut newer = Draft::open(&path, 100).unwrap();
        newer.based_on(mark);
        assert!(matches!(newer.on_disk(), OnDisk::Changed));
        // A second crash: the copy made meanwhile still says what the text was made from.
        let mut again = Draft::open(&path, 100).unwrap();
        again.based_on(newer.mark());
        assert!(matches!(again.on_disk(), OnDisk::Changed));
        // Saved from here, after asking, it's this text's file again.
        std::fs::write(&path, b"both").unwrap();
        assert!(newer.written(b"both"));
        assert!(matches!(newer.on_disk(), OnDisk::Same));
        assert_ne!(newer.mark(), mark);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn trouble_is_told_in_plain_words() {
        assert!(in_words(&ErrorKind::PermissionDenied.into()).contains("read-only"));
        assert!(in_words(&ErrorKind::StorageFull.into()).contains("disk is full"));
        // Words of View's own come through as they are.
        assert_eq!(in_words(&std::io::Error::other("View left it as it was.")), "View left it as it was.");
        // The kind stays when more is said about it, and what's said is what counts.
        let more = std::io::Error::new(ErrorKind::PermissionDenied, "The new text is in b.txt");
        assert_eq!(in_words(&more), "The new text is in b.txt");
        #[cfg(windows)]
        for (code, words) in [(5, "read-only"), (19, "write-protected"), (32, "Another program"), (39, "disk is full"), (112, "disk is full"), (53, "can't be reached")] {
            let said = in_words(&std::io::Error::from_raw_os_error(code));
            assert!(said.contains(words), "{code}: {said}");
        }
    }
}
