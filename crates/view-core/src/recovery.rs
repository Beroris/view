//! Copies of text that's being edited and hasn't been saved, for when View or Windows stops
//! before it is. One file for each document, in a folder of View's own. It's deleted once the
//! text is saved or its owner says not to keep it.

use crate::text_form::Form;
use serde::{Deserialize, Serialize};
use std::io::{Error, Write};
use std::path::{Path, PathBuf};

/// The process that's editing: its number, and when it started, since numbers are used again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Owner {
    pub process: u32,
    pub started: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Copy {
    /// The file the text is for.
    pub path: String,
    pub text: String,
    pub form: Form,
    pub owner: Owner,
    /// Which bytes of the file the text was made from: `Draft::mark`.
    pub was: u64,
}

/// FNV-1a: only has to be the same from one version of View to the next.
pub(crate) fn hash(bytes: impl IntoIterator<Item = u8>) -> u64 {
    bytes.into_iter().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3))
}

/// Where the copy for `path` goes. Paths that differ only in capitals are one file on Windows.
fn place(folder: &Path, path: &str, owner: Owner) -> PathBuf {
    let hash = hash(path.to_lowercase().bytes());
    folder.join(format!("{hash:016x}-{}-{:x}.json", owner.process, owner.started))
}

impl Copy {
    /// Write the copy, in place of the last one. That one stays whole if this can't be written.
    pub fn keep(&self, folder: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(folder)?;
        let target = place(folder, &self.path, self.owner);
        let half = target.with_extension("part");
        let bytes = serde_json::to_vec(self).map_err(Error::other)?;
        let written = std::fs::File::create(&half).and_then(|mut f| {
            f.write_all(&bytes)?;
            f.sync_all()
        });
        written.and_then(|()| std::fs::rename(&half, &target)).inspect_err(|_| {
            let _ = std::fs::remove_file(&half);
        })
    }
}

/// Delete the copy for `path`. One that can't be deleted is emptied, so its text goes either way.
pub fn forget(folder: &Path, path: &str, owner: Owner) -> std::io::Result<()> {
    let target = place(folder, path, owner);
    let _ = std::fs::remove_file(target.with_extension("part"));
    match std::fs::remove_file(&target) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => std::fs::write(&target, b""),
        _ => Ok(()),
    }
}

/// The newest copy for `path` that was left behind: by a process that isn't running any more.
/// One that was whole but hadn't taken the last one's place yet counts too.
pub fn left_behind(folder: &Path, path: &str, running: impl Fn(Owner) -> bool) -> Option<Copy> {
    let start = place(folder, path, Owner { process: 0, started: 0 }).file_name()?.to_str()?.split('-').next()?.to_string();
    let mut found: Vec<(std::time::SystemTime, Copy)> = std::fs::read_dir(folder)
        .ok()?
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(|n| n.starts_with(&start) && (n.ends_with(".json") || n.ends_with(".part"))))
        .filter_map(|e| {
            let copy: Copy = serde_json::from_slice(&std::fs::read(e.path()).ok()?).ok()?;
            Some((e.metadata().ok()?.modified().ok()?, copy))
        })
        .filter(|(_, c)| c.path.to_lowercase() == path.to_lowercase() && !running(c.owner))
        .collect();
    found.sort_by_key(|(when, _)| *when);
    found.pop().map(|(_, copy)| copy)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text_form::decode;

    const ME: Owner = Owner { process: 7, started: 70 };
    const OTHER: Owner = Owner { process: 8, started: 80 };

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("view-recovery-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn copy(text: &str, owner: Owner) -> Copy {
        Copy { path: r"C:\Notes\a.txt".into(), text: text.into(), form: decode(b"caf\xe9\r\n").form, owner, was: 5 }
    }

    #[test]
    fn a_copy_comes_back_once_its_process_has_gone() {
        let dir = folder("back");
        copy("first", ME).keep(&dir).unwrap();
        copy("caf\u{e9}\nlater \u{1F4DA}", ME).keep(&dir).unwrap();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        assert_eq!(left_behind(&dir, r"C:\Notes\a.txt", |_| true), None);
        assert_eq!(left_behind(&dir, r"c:\notes\A.TXT", |_| false), Some(copy("caf\u{e9}\nlater \u{1F4DA}", ME)));
        assert_eq!(left_behind(&dir, r"C:\Notes\b.txt", |_| false), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_window_still_editing_keeps_its_own() {
        let dir = folder("two");
        copy("mine", ME).keep(&dir).unwrap();
        copy("theirs", OTHER).keep(&dir).unwrap();
        assert_eq!(left_behind(&dir, r"C:\Notes\a.txt", |o| o == ME).unwrap().text, "theirs");
        forget(&dir, r"C:\Notes\a.txt", OTHER).unwrap();
        assert_eq!(left_behind(&dir, r"C:\Notes\a.txt", |_| false).unwrap().text, "mine");
        forget(&dir, r"C:\Notes\a.txt", ME).unwrap();
        // Nothing of the text is left, and forgetting twice is fine.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        forget(&dir, r"C:\Notes\a.txt", ME).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn half_a_copy_is_passed_over() {
        let dir = folder("half");
        copy("whole", ME).keep(&dir).unwrap();
        std::fs::write(place(&dir, r"C:\Notes\a.txt", OTHER), b"{\"path\":\"C:").unwrap();
        assert_eq!(left_behind(&dir, r"C:\Notes\a.txt", |_| false).unwrap().text, "whole");
        assert_eq!(left_behind(&dir.join("none"), r"C:\Notes\a.txt", |_| false), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_copy_that_hadnt_taken_its_place_is_found() {
        let dir = folder("part");
        let one = copy("whole", ME);
        one.keep(&dir).unwrap();
        let target = place(&dir, &one.path, ME);
        std::fs::rename(&target, target.with_extension("part")).unwrap();
        assert_eq!(left_behind(&dir, &one.path, |_| false).unwrap().text, "whole");
        forget(&dir, &one.path, ME).unwrap();
        assert!(left_behind(&dir, &one.path, |_| false).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
