//! Saving a text file so that the old one is never lost: the new text goes into a file beside it,
//! which then takes its place. From Slate.

use crate::util::wide_path;
use std::fs::{File, OpenOptions};
use std::io::{Error, ErrorKind, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use windows::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW, REPLACE_FILE_FLAGS, ReplaceFileW};
use view_core::recovery::Owner;
use windows::Win32::Foundation::WAIT_OBJECT_0;
use windows::Win32::System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WaitForSingleObject};
use windows::core::{Owned, PCWSTR};

/// Waits until a file's content is on the disk. Some network and virtual drives have no way to
/// ask for that, which is no reason not to save there.
fn flush(file: &File) -> std::io::Result<()> {
    const INVALID_FUNCTION: i32 = 1;
    const NOT_SUPPORTED: i32 = 50;
    match file.sync_all() {
        Err(error) if matches!(error.raw_os_error(), Some(INVALID_FUNCTION | NOT_SUPPORTED)) => Ok(()),
        result => result,
    }
}

/// A full path as people write it, without the prefix Windows puts in front.
fn plain_path(path: &Path) -> String {
    let path = path.to_string_lossy();
    match path.strip_prefix(r"\\?\UNC\") {
        Some(share) => format!(r"\\{share}"),
        None => path.strip_prefix(r"\\?\").unwrap_or(&path).to_string(),
    }
}

/// Writes `bytes` to a file beside `path` first and swaps it in, so a write that fails, or a PC
/// that stops partway, leaves the old file whole. The swap keeps the old file's attributes and
/// permissions. Only where no file can be made beside it, or the swap is refused, such as in a
/// folder that can't be written to or on some network drives, is the file itself written over.
pub fn write_replacing(path: &Path, bytes: &[u8]) -> Result<(), NotWritten> {
    let mut target = path.to_path_buf();
    // A link stays a link: the file it leads to is the one replaced.
    if std::fs::symlink_metadata(&target).is_ok_and(|meta| meta.is_symlink()) {
        target = std::fs::canonicalize(&target)?;
    }
    replace(&target, bytes, &Steps { make: &make_beside, write: &|file, bytes| file.write_all(bytes), swap: &swap_in })
}

/// Why a file wasn't written.
#[derive(Debug)]
pub struct NotWritten {
    error: Error,
    /// The file itself was written to, so its time changed even if its old text is back.
    pub touched: bool,
}

impl From<Error> for NotWritten {
    fn from(error: Error) -> NotWritten {
        NotWritten { error, touched: false }
    }
}

impl std::fmt::Display for NotWritten {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        self.error.fmt(f)
    }
}

/// When a process started, in Windows' own count. None if it isn't running.
fn started(process: u32) -> Option<u64> {
    unsafe {
        let handle = Owned::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, false, process).ok()?);
        // A process that has ended can still be opened while something else holds on to it.
        if WaitForSingleObject(*handle, 0) == WAIT_OBJECT_0 {
            return None;
        }
        let (mut created, mut exit, mut kernel, mut user) = Default::default();
        GetProcessTimes(*handle, &mut created, &mut exit, &mut kernel, &mut user).ok()?;
        Some((created.dwHighDateTime as u64) << 32 | created.dwLowDateTime as u64)
    }
}

/// This View, as the owner of the recovery copies it makes.
pub fn this_process() -> Owner {
    let process = std::process::id();
    Owner { process, started: started(process).unwrap_or(0) }
}

/// Whether the View that made a recovery copy is still running, and may still be editing.
pub fn is_running(owner: Owner) -> bool {
    started(owner.process) == Some(owner.started)
}

/// The steps that can fail, so tests can make them.
struct Steps<'a> {
    make: &'a dyn Fn(&Path) -> std::io::Result<(File, PathBuf)>,
    write: &'a dyn Fn(&mut File, &[u8]) -> std::io::Result<()>,
    swap: &'a dyn Fn(&Path, &Path) -> bool,
}

/// How writing over a file in place went wrong.
enum Failure {
    /// The file couldn't be opened, so nothing happened to it.
    Untouched(std::io::Error),
    /// The file was written to, and has its old text back.
    Kept(std::io::Error),
    /// The old text couldn't be put back.
    Damaged(std::io::Error),
    /// There was no file, and there still isn't.
    Missing(std::io::Error),
}

fn replace(target: &Path, bytes: &[u8], steps: &Steps) -> Result<(), NotWritten> {
    let Ok((mut file, temp)) = (steps.make)(target) else {
        return write_over(target, bytes, steps).map_err(|failure| match failure {
            Failure::Untouched(error) | Failure::Missing(error) => error.into(),
            Failure::Kept(error) => NotWritten { error, touched: true },
            Failure::Damaged(error) => {
                NotWritten { error: Error::new(error.kind(), format!("{error}\n\nThe file on disk is now damaged. Keep this window open and save a copy somewhere else.")), touched: true }
            }
        });
    };
    // A full disk, most often. Writing over the file itself would then lose the old text too.
    if let Err(error) = (steps.write)(&mut file, bytes).and_then(|()| flush(&file)) {
        drop(file);
        let _ = std::fs::remove_file(&temp);
        return Err(error.into());
    }
    drop(file);
    if (steps.swap)(target, &temp) {
        return Ok(());
    }
    // From here the copy is the only whole one if anything else goes wrong, so it's removed only
    // once the target is known to be whole.
    let kept = |error: Error| Error::new(error.kind(), format!("{error}\n\nThe new text is in {}", plain_path(&temp)));
    if matches!(target.try_exists(), Ok(false)) {
        // The swap took the old file away and stopped there. The new one is whole: it goes in.
        return std::fs::rename(&temp, target).map_err(|error| kept(error).into());
    }
    match write_over(target, bytes, steps) {
        Ok(()) => {
            let _ = std::fs::remove_file(&temp);
            Ok(())
        }
        // Looked at again: a network drive may have gone, and the file with it.
        Err(Failure::Untouched(error)) if matches!(target.try_exists(), Ok(true)) => {
            let _ = std::fs::remove_file(&temp);
            Err(error.into())
        }
        Err(Failure::Kept(error)) if matches!(target.try_exists(), Ok(true)) => {
            let _ = std::fs::remove_file(&temp);
            Err(NotWritten { error, touched: true })
        }
        Err(Failure::Untouched(error) | Failure::Missing(error)) => Err(kept(error).into()),
        Err(Failure::Kept(error) | Failure::Damaged(error)) => Err(NotWritten { error: kept(error), touched: true }),
    }
}

/// Makes a new file beside `target`. It never takes the place of one that's there, which may be
/// what an earlier save left as the only whole copy.
fn make_beside(target: &Path) -> std::io::Result<(File, PathBuf)> {
    let name = target.file_name().unwrap_or_default();
    let mut result = Err(Error::other("no name left"));
    for n in 0..100 {
        let mut beside = std::ffi::OsString::from(".");
        beside.push(name);
        beside.push(format!(".view-{}-{n}.tmp", std::process::id()));
        let temp = target.with_file_name(beside);
        result = OpenOptions::new().write(true).create_new(true).open(&temp).map(|file| (file, temp));
        if !matches!(&result, Err(error) if error.kind() == ErrorKind::AlreadyExists) {
            break;
        }
    }
    result
}

fn swap_in(target: &Path, temp: &Path) -> bool {
    let (to, from) = (wide_path(target), wide_path(temp));
    unsafe {
        if target.exists() {
            ReplaceFileW(PCWSTR(to.as_ptr()), PCWSTR(from.as_ptr()), PCWSTR::null(), REPLACE_FILE_FLAGS(0), None, None).is_ok()
        } else {
            // Without replacing: if something is there after all, it isn't lost.
            MoveFileExW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr()), MOVEFILE_WRITE_THROUGH).is_ok()
        }
    }
}

/// Writes over a file in place. The room is claimed before a byte of it changes, and if the
/// writing fails the old text is put back.
fn write_over(target: &Path, bytes: &[u8], steps: &Steps) -> Result<(), Failure> {
    // Nothing there yet, so there's nothing to lose.
    if let Ok(mut file) = OpenOptions::new().write(true).create_new(true).open(target) {
        return (steps.write)(&mut file, bytes).and_then(|()| flush(&file)).map_err(|error| {
            drop(file);
            let _ = std::fs::remove_file(target);
            Failure::Missing(error)
        });
    }
    let old = std::fs::read(target).map_err(Failure::Untouched)?;
    let mut file = OpenOptions::new().write(true).open(target).map_err(Failure::Untouched)?;
    put(&mut file, old.len(), bytes, steps).map_err(|error| match put(&mut file, bytes.len().max(old.len()), &old, steps) {
        Ok(()) => Failure::Kept(error),
        Err(_) => Failure::Damaged(error),
    })
}

/// Makes `file`, now `length` long, hold just `bytes`. It grows first and shrinks last.
fn put(file: &mut File, length: usize, bytes: &[u8], steps: &Steps) -> std::io::Result<()> {
    if bytes.len() > length {
        file.set_len(bytes.len() as u64)?;
    }
    file.seek(SeekFrom::Start(0))?;
    (steps.write)(file, bytes)?;
    file.set_len(bytes.len() as u64)?;
    flush(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_is_known_from_one_that_had_its_number() {
        let me = this_process();
        assert!(me.started > 0 && is_running(me));
        assert!(!is_running(Owner { started: me.started - 1, ..me }));
        let mut child = std::process::Command::new("cmd").args(["/c", "exit"]).spawn().unwrap();
        child.wait().unwrap();
        // The handle in `child` keeps the number from being used again.
        assert_eq!(started(child.id()), None);
    }

    /// A folder of its own for one test, cleared first.
    fn folder(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("view-saving-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn whole(file: &mut File, bytes: &[u8]) -> std::io::Result<()> {
        file.write_all(bytes)
    }

    /// Writes half of what it's given and stops, on the writes `fails` names, counting from 0.
    fn stopping(fails: &'static [usize]) -> impl Fn(&mut File, &[u8]) -> std::io::Result<()> {
        let count = std::cell::Cell::new(0);
        move |file, bytes| {
            let now = count.replace(count.get() + 1);
            if !fails.contains(&now) {
                return file.write_all(bytes);
            }
            file.write_all(&bytes[..bytes.len() / 2])?;
            Err(Error::other("the disk is full"))
        }
    }

    fn refused(_: &Path) -> std::io::Result<(File, PathBuf)> {
        Err(ErrorKind::PermissionDenied.into())
    }

    fn count(dir: &Path) -> usize {
        std::fs::read_dir(dir).unwrap().count()
    }

    #[test]
    fn a_full_disk_leaves_the_old_file() {
        let dir = folder("full");
        let path = dir.join("a.txt");
        std::fs::write(&path, b"the old text").unwrap();
        let steps = Steps { make: &make_beside, write: &stopping(&[0]), swap: &swap_in };
        assert!(replace(&path, b"a new text", &steps).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"the old text");
        assert_eq!(count(&dir), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_swap_that_takes_the_old_file_away_puts_the_new_one_in() {
        let dir = folder("took");
        let path = dir.join("a.txt");
        std::fs::write(&path, b"the old text").unwrap();
        let steps = Steps { make: &make_beside, write: &whole, swap: &|target, _| std::fs::remove_file(target).is_err() };
        replace(&path, b"a new text", &steps).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"a new text");
        assert_eq!(count(&dir), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_copy_that_is_the_only_whole_one_is_kept() {
        let dir = folder("only");
        let path = dir.join("a.txt");
        std::fs::write(&path, b"the old text").unwrap();
        // The copy is written; writing over the file fails, and so does putting it back.
        let steps = Steps { make: &make_beside, write: &stopping(&[1, 2]), swap: &|_, _| false };
        let error = replace(&path, b"a new text", &steps).unwrap_err().to_string();
        let copy = dir.join(format!(".a.txt.view-{}-0.tmp", std::process::id()));
        assert!(error.contains(&*copy.to_string_lossy()), "{error}");
        assert_eq!(std::fs::read(&copy).unwrap(), b"a new text");
        // Another save that fails doesn't touch it.
        let steps = Steps { make: &make_beside, write: &stopping(&[0]), swap: &swap_in };
        assert!(replace(&path, b"newer", &steps).is_err());
        assert_eq!(std::fs::read(&copy).unwrap(), b"a new text");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_copy_is_kept_when_the_file_goes_while_its_written() {
        let dir = folder("gone");
        let path = dir.join("a.txt");
        std::fs::write(&path, b"the old text").unwrap();
        // As if the drive went away: the write fails, and the file isn't there afterwards.
        let count_writes = std::cell::Cell::new(0);
        let write = |file: &mut File, bytes: &[u8]| {
            if count_writes.replace(count_writes.get() + 1) != 1 {
                return file.write_all(bytes);
            }
            std::fs::remove_file(&path).unwrap();
            Err(Error::other("the drive has gone"))
        };
        let steps = Steps { make: &make_beside, write: &write, swap: &|_, _| false };
        let error = replace(&path, b"a new text", &steps).unwrap_err().to_string();
        let copy = dir.join(format!(".a.txt.view-{}-0.tmp", std::process::id()));
        assert!(error.contains(&*copy.to_string_lossy()), "{error}");
        assert_eq!(std::fs::read(&copy).unwrap(), b"a new text");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn writing_in_place_that_fails_puts_the_old_text_back() {
        let dir = folder("halfway");
        let path = dir.join("a.txt");
        for (old, new) in [("the old text", "a new text that is longer"), ("the old text, longer", "new")] {
            std::fs::write(&path, old).unwrap();
            let steps = Steps { make: &refused, write: &stopping(&[0]), swap: &swap_in };
            assert!(replace(&path, new.as_bytes(), &steps).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), old.as_bytes());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn writes_in_place_where_no_copy_can_be_made() {
        let dir = folder("place");
        let path = dir.join("a.txt");
        for text in ["a first, longer text", "short", "", "longer once more"] {
            replace(&path, text.as_bytes(), &Steps { make: &refused, write: &whole, swap: &swap_in }).unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), text.as_bytes());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_someone_else_holds_keeps_its_text() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = folder("held");
        let path = dir.join("a.txt");
        std::fs::write(&path, b"the old text").unwrap();
        // Shared for reading only: neither the swap nor writing over it can work.
        let held = OpenOptions::new().read(true).share_mode(1).open(&path).unwrap();
        assert!(write_replacing(&path, b"new").is_err());
        drop(held);
        assert_eq!(std::fs::read(&path).unwrap(), b"the old text");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_read_only_file_keeps_its_text() {
        let dir = folder("readonly");
        let path = dir.join("a.txt");
        std::fs::write(&path, b"the old text").unwrap();
        let mut rights = std::fs::metadata(&path).unwrap().permissions();
        rights.set_readonly(true);
        std::fs::set_permissions(&path, rights.clone()).unwrap();
        let error = write_replacing(&path, b"new").unwrap_err();
        assert!(!error.touched);
        assert_eq!(std::fs::read(&path).unwrap(), b"the old text");
        assert_eq!(count(&dir), 1);
        #[allow(clippy::permissions_set_readonly_false)]
        rights.set_readonly(false);
        std::fs::set_permissions(&path, rights).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn replaces_and_creates_files() {
        let dir = std::env::temp_dir().join(format!("view-saving-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.txt");
        write_replacing(&path, b"one").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"one");
        write_replacing(&path, b"two").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two");
        // Nothing is left beside it.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
