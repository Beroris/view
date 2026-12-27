//! Saving a text file so that the old one is never lost: the new text goes into a file beside it,
//! which then takes its place. From Slate.

use crate::util::wide_path;
use std::fs::{File, OpenOptions};
use std::io::{Error, ErrorKind, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use windows::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW, REPLACE_FILE_FLAGS, ReplaceFileW};
use view_core::draft::in_words;
use view_core::recovery::Owner;
use windows::Win32::Foundation::{ERROR_INVALID_PARAMETER, WAIT_OBJECT_0};
use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};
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
/// `in_place` is called just before that, to put the new text somewhere safe. If it can't, and
/// there's no copy beside the file either, nothing is written.
pub fn write_replacing(path: &Path, bytes: &[u8], in_place: &mut dyn FnMut() -> std::io::Result<()>) -> std::io::Result<()> {
    let mut target = path.to_path_buf();
    // A link stays a link: the file it leads to is the one replaced.
    if std::fs::symlink_metadata(&target).is_ok_and(|meta| meta.is_symlink()) {
        target = std::fs::canonicalize(&target)?;
    }
    replace(&target, bytes, &Steps { make: &make_beside, write: &|file, bytes| file.write_all(bytes), swap: &swap_in }, in_place)
}

/// What can be told about a process from its number.
#[derive(Debug, PartialEq, Eq)]
enum Process {
    Gone,
    /// When it started, in Windows' own count.
    Started(u64),
    /// It's there, or may be, but Windows won't say more, as with one run as administrator.
    Hidden,
}

fn look_up(process: u32) -> Process {
    unsafe {
        let handle = match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, false, process) {
            Ok(handle) => Owned::new(handle),
            Err(e) if e.code() == ERROR_INVALID_PARAMETER.to_hresult() => return Process::Gone,
            Err(_) => return Process::Hidden,
        };
        // A process that has ended can still be opened while something else holds on to it.
        if WaitForSingleObject(*handle, 0) == WAIT_OBJECT_0 {
            return Process::Gone;
        }
        let (mut created, mut exit, mut kernel, mut user) = Default::default();
        match GetProcessTimes(*handle, &mut created, &mut exit, &mut kernel, &mut user) {
            Ok(()) => Process::Started((created.dwHighDateTime as u64) << 32 | created.dwLowDateTime as u64),
            Err(_) => Process::Hidden,
        }
    }
}

/// This View, as the owner of the recovery copies it makes. It started at 0 if that isn't known.
pub fn this_process() -> Owner {
    let process = std::process::id();
    Owner { process, started: if let Process::Started(when) = look_up(process) { when } else { 0 } }
}

/// Whether the View that made a recovery copy is still running, and may still be editing. When
/// it can't be told, it is: its copy is safe where it is, and mustn't be offered or deleted.
pub fn is_running(owner: Owner) -> bool {
    match look_up(owner.process) {
        Process::Gone => false,
        Process::Started(when) => owner.started == 0 || when == owner.started,
        // Its number may belong to something else by now, such as one of Windows' own services.
        Process::Hidden => named_like_this(owner.process),
    }
}

/// Whether a process runs a program of the same name as this one. Yes if that can't be found out.
fn named_like_this(process: u32) -> bool {
    let Some(ours) = std::env::current_exe().ok().and_then(|p| Some(p.file_name()?.to_string_lossy().to_lowercase())) else { return true };
    unsafe {
        let Ok(all) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return true };
        let all = Owned::new(all);
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut next = Process32FirstW(*all, &mut entry);
        while next.is_ok() {
            if entry.th32ProcessID == process {
                return crate::util::from_wide(&entry.szExeFile).to_lowercase() == ours;
            }
            next = Process32NextW(*all, &mut entry);
        }
    }
    false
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

fn replace(target: &Path, bytes: &[u8], steps: &Steps, in_place: &mut dyn FnMut() -> std::io::Result<()>) -> std::io::Result<()> {
    let Ok((mut file, temp)) = (steps.make)(target) else {
        in_place()?;
        return write_over(target, bytes, steps).map_err(|failure| match failure {
            Failure::Untouched(error) | Failure::Missing(error) | Failure::Kept(error) => error,
            Failure::Damaged(error) => Error::new(error.kind(), format!("{}\n\nThe file on disk is now damaged. Keep this window open and copy your text to another file.", in_words(&error))),
        });
    };
    // A full disk, most often. Writing over the file itself would then lose the old text too.
    if let Err(error) = (steps.write)(&mut file, bytes).and_then(|()| flush(&file)) {
        drop(file);
        let _ = std::fs::remove_file(&temp);
        return Err(error);
    }
    drop(file);
    if (steps.swap)(target, &temp) {
        return Ok(());
    }
    // From here the copy is the only whole one if anything else goes wrong, so it's removed only
    // once the target is known to be whole.
    let kept = |error: Error| Error::new(error.kind(), format!("{}\n\nThe new text is in {}", in_words(&error), plain_path(&temp)));
    if matches!(target.try_exists(), Ok(false)) {
        // The swap took the old file away and stopped there. The new one is whole: it goes in.
        return std::fs::rename(&temp, target).map_err(kept);
    }
    // The copy beside it is whole, but nobody would be told of it if the PC stopped now.
    let _ = in_place();
    match write_over(target, bytes, steps) {
        Ok(()) => {
            let _ = std::fs::remove_file(&temp);
            Ok(())
        }
        // Looked at again: a network drive may have gone, and the file with it.
        Err(Failure::Untouched(error) | Failure::Kept(error)) if matches!(target.try_exists(), Ok(true)) => {
            let _ = std::fs::remove_file(&temp);
            Err(error)
        }
        Err(Failure::Untouched(error) | Failure::Missing(error) | Failure::Kept(error) | Failure::Damaged(error)) => Err(kept(error)),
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
        assert_eq!(look_up(child.id()), Process::Gone);
        assert!(named_like_this(me.process) && !named_like_this(4));
        // One that isn't known to be gone keeps its copy.
        assert!(is_running(Owner { started: 0, ..me }));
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
        assert!(replace(&path, b"a new text", &steps, &mut || Ok(())).is_err());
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
        replace(&path, b"a new text", &steps, &mut || Ok(())).unwrap();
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
        let error = replace(&path, b"a new text", &steps, &mut || Ok(())).unwrap_err().to_string();
        let copy = dir.join(format!(".a.txt.view-{}-0.tmp", std::process::id()));
        assert!(error.contains(&*copy.to_string_lossy()), "{error}");
        assert_eq!(std::fs::read(&copy).unwrap(), b"a new text");
        // Another save that fails doesn't touch it.
        let steps = Steps { make: &make_beside, write: &stopping(&[0]), swap: &swap_in };
        assert!(replace(&path, b"newer", &steps, &mut || Ok(())).is_err());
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
        let error = replace(&path, b"a new text", &steps, &mut || Ok(())).unwrap_err().to_string();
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
            assert!(replace(&path, new.as_bytes(), &steps, &mut || Ok(())).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), old.as_bytes());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn writes_in_place_where_no_copy_can_be_made() {
        let dir = folder("place");
        let path = dir.join("a.txt");
        // Told each time, before the file is written over.
        let mut told = 0;
        for text in ["a first, longer text", "short", "", "longer once more"] {
            replace(&path, text.as_bytes(), &Steps { make: &refused, write: &whole, swap: &swap_in }, &mut || {
                told += 1;
                Ok(())
            }).unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), text.as_bytes());
        }
        assert_eq!(told, 4);
        // With nowhere safe for the new text, the old is left alone.
        assert!(replace(&path, b"new", &Steps { make: &refused, write: &whole, swap: &swap_in }, &mut || Err(Error::other("no room"))).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"longer once more");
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
        assert!(write_replacing(&path, b"new", &mut || Ok(())).is_err());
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
        assert!(write_replacing(&path, b"new", &mut || Ok(())).is_err());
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
        write_replacing(&path, b"one", &mut || Ok(())).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"one");
        write_replacing(&path, b"two", &mut || Ok(())).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two");
        // Nothing is left beside it.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
