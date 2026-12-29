//! View's own copying, many files at once, where Windows' own does one after another and takes
//! about ten times as long over small ones.
//!
//! It keeps to one rule: it only ever makes new files. It never writes over anything, and never
//! deletes, so there's nothing it can lose. Whatever would need either, or a question answered,
//! is left to Windows, which asks as it always has: a name that's taken, a link, a file that's
//! only in the cloud, a drive that isn't one of this PC's own, a file that's in use or that
//! needs an administrator.
//!
//! Everything is looked through before the first file is written, so what can't be done here is
//! known at the start, and so is how much there is to do. Then each thread takes a few files
//! from one folder at a time. Threads making files in the same folder wait for each other, and
//! handed out like this they're mostly in different ones.
//!
//! The idea that a file manager should copy side by side came from rustyfiles
//! (https://github.com/gelenmedya/rustyfiles). How it's done here is View's own.

use crate::fileops;
use std::collections::HashSet;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::*;
use windows::core::PCWSTR;

/// How a copy is getting on, for the window to show, and how the window stops it.
pub struct Progress {
    pub files: AtomicU64,
    pub all_files: AtomicU64,
    pub bytes: AtomicU64,
    pub all_bytes: AtomicU64,
    /// How much there is to do is known, and the copying has begun.
    pub counted: AtomicBool,
    /// Windows has what's left of it, and shows how that goes itself.
    pub handed_over: AtomicBool,
    /// Not nought once it's to stop. Windows reads this itself, in the middle of a file.
    stop: AtomicI32,
    pub since: Instant,
}

impl Progress {
    pub fn new() -> Progress {
        Progress {
            files: AtomicU64::new(0),
            all_files: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            all_bytes: AtomicU64::new(0),
            counted: AtomicBool::new(false),
            handed_over: AtomicBool::new(false),
            stop: AtomicI32::new(0),
            since: Instant::now(),
        }
    }

    pub fn stop(&self) {
        self.stop.store(1, Ordering::Relaxed);
    }

    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed) != 0
    }

    /// How much is done and how much there is, counting each file as some bytes more than it
    /// has: making one takes time however little is in it.
    pub fn work(&self) -> (u64, u64) {
        const EACH: u64 = 256 << 10;
        let get = |n: &AtomicU64| n.load(Ordering::Relaxed);
        (get(&self.bytes) + get(&self.files) * EACH, get(&self.all_bytes) + get(&self.all_files) * EACH)
    }
}

/// Why a copy ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum End {
    Done,
    Stopped,
    /// The disk filled up part of the way through.
    Full,
}

pub struct Outcome {
    /// The files and folders made in the folder copied into; what's inside a folder isn't listed.
    pub made: Vec<PathBuf>,
    /// What was sent that Windows should copy instead, none of it touched.
    pub left: Vec<PathBuf>,
    /// Single files and folders inside the ones made that couldn't be copied here, and where
    /// each was to go: Windows is to have another try, and say what's wrong.
    pub failed: Vec<(PathBuf, PathBuf)>,
    pub end: End,
}

struct Job {
    from: PathBuf,
    to: PathBuf,
    size: u64,
    /// Which of the things sent it is, if it's one of them and not inside one.
    top: bool,
}

/// What's to be made, worked out before anything is.
#[derive(Default)]
struct Plan {
    /// Folders, each after the one it's in, with whether it's one of the things sent.
    dirs: Vec<(PathBuf, PathBuf, bool)>,
    files: Vec<Job>,
}

/// From this size on, a file is a big one: few are copied at once, since one alone keeps a disk
/// busy.
const BIG: u64 = 16 << 20;
const BIG_AT_ONCE: usize = 3;
/// How many files a thread takes from a folder at a go.
const HANDFUL: usize = 24;

/// A path as Windows takes it whatever its length.
fn long(path: &Path) -> Vec<u16> {
    let plain = path.as_os_str().encode_wide();
    "\\\\?\\".encode_utf16().chain(plain).chain(Some(0)).collect()
}

/// Whether this is a plain path on a disk that stays in this PC.
fn own_disk(path: &Path) -> bool {
    let text = path.to_string_lossy();
    if !matches!(text.as_bytes(), [letter, b':', b'\\', ..] if letter.is_ascii_alphabetic()) {
        return false;
    }
    // Written plainly: what's handed to Windows here is taken to the letter.
    if text.contains('/') || path.components().any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::CurDir)) {
        return false;
    }
    let root = crate::util::Wide::new(&text[..3]);
    unsafe { GetDriveTypeW(root.pcwstr()) == 3 }
}

/// Whether something is a link, or has its contents somewhere other than on the disk.
fn elsewhere(attributes: u32) -> bool {
    let away = FILE_ATTRIBUTE_REPARSE_POINT.0 | FILE_ATTRIBUTE_OFFLINE.0 | FILE_ATTRIBUTE_RECALL_ON_OPEN.0 | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0;
    attributes & away != 0
}

/// Whether nothing has this name. Not being able to tell is a no.
fn free(path: &Path) -> bool {
    matches!(std::fs::symlink_metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

/// A plain path spelled to the letter, as `long` spells it. Written plainly, "a." is taken
/// for "a" and "nul" for a device.
fn literal(path: &Path) -> PathBuf {
    let mut name = std::ffi::OsString::from("\\\\?\\");
    name.push(path);
    name.into()
}

/// Whether nothing has this very name, just before it's written.
fn still_free(path: &Path) -> bool {
    free(&literal(path))
}

/// What Windows calls a copy put beside the thing it's of: "a - Copy.txt", "a - Copy (2).txt".
fn beside(from: &Path, folder: bool, taken: &HashSet<PathBuf>) -> Option<PathBuf> {
    let name = from.file_name()?.to_str()?;
    let (stem, ext) = match name.rfind('.').filter(|&dot| dot > 0 && !folder) {
        Some(dot) => name.split_at(dot),
        None => (name, ""),
    };
    (1..1000).map(|n| from.with_file_name(if n == 1 { format!("{stem} - Copy{ext}") } else { format!("{stem} - Copy ({n}){ext}") })).find(|p| !taken.contains(p) && free(p))
}

impl Plan {
    /// Add one of the things sent. False, and nothing added, if any of it is for Windows to do.
    fn add(&mut self, from: &Path, to: &Path, progress: &Progress) -> bool {
        let Ok(m) = std::fs::symlink_metadata(literal(from)) else { return false };
        if elsewhere(m.file_attributes()) {
            return false;
        }
        if !m.is_dir() {
            self.files.push(Job { from: from.to_path_buf(), to: to.to_path_buf(), size: m.len(), top: true });
            return true;
        }
        // A folder can't be copied into itself.
        if to.starts_with(from) {
            return false;
        }
        let (dirs, files) = (self.dirs.len(), self.files.len());
        self.dirs.push((from.to_path_buf(), to.to_path_buf(), true));
        let mut at = dirs;
        while at < self.dirs.len() {
            let (from, to) = (self.dirs[at].0.clone(), self.dirs[at].1.clone());
            at += 1;
            let mut look = || -> std::io::Result<bool> {
                for entry in std::fs::read_dir(literal(&from))? {
                    let entry = entry?;
                    // What the folder says of it, without the file itself being opened.
                    let m = entry.metadata()?;
                    if elsewhere(m.file_attributes()) {
                        return Ok(false);
                    }
                    let (from, to) = (from.join(entry.file_name()), to.join(entry.file_name()));
                    if m.is_dir() {
                        self.dirs.push((from, to, false));
                    } else {
                        self.files.push(Job { from, to, size: m.len(), top: false });
                    }
                }
                Ok(true)
            };
            if progress.stopped() || !matches!(look(), Ok(true)) {
                self.dirs.truncate(dirs);
                self.files.truncate(files);
                return false;
            }
        }
        true
    }
}

/// What one file's copying is measured by, for Windows to call as it goes.
struct Meter<'a> {
    progress: &'a Progress,
    /// How much of this file has been counted.
    counted: AtomicU64,
}

unsafe extern "system" fn metered(_all: i64, done: i64, _stream: i64, _of_stream: i64, _number: u32, _why: LPPROGRESS_ROUTINE_CALLBACK_REASON, _from: HANDLE, _to: HANDLE, data: *const core::ffi::c_void) -> COPYPROGRESSROUTINE_PROGRESS {
    // Safe: it's the meter `copy_file` made, which outlives the call it's passed to.
    let meter = unsafe { &*(data as *const Meter) };
    let done = done.max(0) as u64;
    let before = meter.counted.swap(done, Ordering::Relaxed);
    meter.progress.bytes.fetch_add(done.saturating_sub(before), Ordering::Relaxed);
    COPYPROGRESSROUTINE_PROGRESS(0)
}

/// Copy one file, with its dates, attributes and whatever else is kept with it, to a name
/// that must be free. A link that has taken the name since counts as taking it, even one that
/// leads nowhere. Windows refuses a file or a link to one by itself, but some versions of it
/// write through a link to nothing, whatever the flags, so the name is looked at first. If it
/// can't be finished, Windows takes away what there is of it.
fn copy_file(job: &Job, progress: &Progress) -> Result<(), u32> {
    if !still_free(&job.to) {
        return Err(FILE_EXISTS);
    }
    let (from, to) = (long(&job.from), long(&job.to));
    let meter = Meter { progress, counted: AtomicU64::new(0) };
    let copied = unsafe {
        CopyFileExW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr()), Some(metered), Some(&meter as *const Meter as *const _), Some(progress.stop.as_ptr() as *mut _), COPY_FILE_FAIL_IF_EXISTS | COPY_FILE_COPY_SYMLINK)
    };
    let counted = meter.counted.load(Ordering::Relaxed);
    match copied {
        Ok(()) => {
            // To exactly what it was put down as: what's kept beside a file is counted too as
            // it goes, and a file can have grown since.
            progress.bytes.fetch_add(job.size, Ordering::Relaxed);
            progress.bytes.fetch_sub(counted, Ordering::Relaxed);
            progress.files.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
        Err(e) => {
            progress.bytes.fetch_sub(counted, Ordering::Relaxed);
            Err(e.code().0 as u32 & 0xFFFF)
        }
    }
}

const FILE_EXISTS: u32 = 80;
const DISK_FULL: u32 = 112;
const HANDLE_DISK_FULL: u32 = 39;

/// Make a folder like another: its attributes, and what goes with them, such as its own icon.
/// Its name must be free, as a file's must in `copy_file`.
fn make_dir(like: &Path, to: &Path) -> Result<(), u32> {
    if !still_free(to) {
        return Err(FILE_EXISTS);
    }
    let (like, to) = (long(like), long(to));
    unsafe { CreateDirectoryExW(PCWSTR(like.as_ptr()), PCWSTR(to.as_ptr()), None) }.map_err(|e| e.code().0 as u32 & 0xFFFF)
}

/// How much room there is for this user in a folder.
fn room(dir: &Path) -> Option<u64> {
    let dir = long(dir);
    let mut free = 0u64;
    unsafe { GetDiskFreeSpaceExW(PCWSTR(dir.as_ptr()), Some(&mut free), None, None) }.ok().map(|_| free)
}

/// Copy files and folders into a folder. Blocks until it's done, so not for the window's thread.
pub fn copy(sources: &[PathBuf], into: &Path, progress: &Progress) -> Outcome {
    // On solid-state disks, up to eight: measured, twice that is hardly quicker, and it leaves
    // the PC something to do everything else with. On a hard disk, one file after another: two
    // at once and the disk goes back and forth between them.
    let quick = fileops::quick_disk(into) && sources.iter().all(|s| fileops::quick_disk(s));
    let threads = if quick { std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(4, 8) } else { 1 };
    copy_with(sources, into, progress, threads)
}

fn copy_with(sources: &[PathBuf], into: &Path, progress: &Progress, threads: usize) -> Outcome {
    let mut out = Outcome { made: Vec::new(), left: Vec::new(), failed: Vec::new(), end: End::Done };
    if !own_disk(into) {
        out.left = sources.to_vec();
        return out;
    }
    let mut plan = Plan::default();
    let mut taken: HashSet<PathBuf> = HashSet::new();
    for from in sources {
        let to = if from.parent() == Some(into) { beside(from, from.is_dir(), &taken) } else { from.file_name().map(|name| into.join(name)).filter(|to| !taken.contains(to) && free(to)) };
        match to {
            Some(to) if own_disk(from) && plan.add(from, &to, progress) => _ = taken.insert(to),
            _ => out.left.push(from.clone()),
        }
        if progress.stopped() {
            return Outcome { made: Vec::new(), left: Vec::new(), failed: Vec::new(), end: End::Stopped };
        }
    }
    let Plan { dirs, files } = plan;
    let bytes: u64 = files.iter().map(|j| j.size).sum();
    // Without the room for it, Windows says so, and waits while some is made.
    if room(into).is_some_and(|room| bytes > room) {
        out.left = sources.to_vec();
        return out;
    }
    progress.all_files.store(files.len() as u64, Ordering::Relaxed);
    progress.all_bytes.store(bytes, Ordering::Relaxed);
    progress.counted.store(true, Ordering::Relaxed);

    // The folders first. Under one that can't be made nothing else is tried.
    let mut unmade: Vec<PathBuf> = Vec::new();
    for (from, to, top) in dirs {
        if progress.stopped() {
            out.end = End::Stopped;
            return out;
        }
        if unmade.iter().any(|u| to.starts_with(u)) {
            continue;
        }
        match make_dir(&from, &to) {
            Ok(()) if top => out.made.push(to),
            Ok(()) => {}
            Err(DISK_FULL | HANDLE_DISK_FULL) => {
                out.end = End::Full;
                return out;
            }
            Err(_) => {
                unmade.push(to.clone());
                if top { out.left.push(from) } else { out.failed.push((from, to)) }
            }
        }
    }
    let files: Vec<Job> = if unmade.is_empty() { files } else { files.into_iter().filter(|j| !unmade.iter().any(|u| j.to.starts_with(u))).collect() };

    // Files are listed a folder at a time, so a handful in a row is from the one folder, near
    // enough. On a hard disk they're all in the one list, in the order they were found.
    let (big, small): (Vec<&Job>, Vec<&Job>) = files.iter().partition(|j| threads > 1 && j.size >= BIG);
    let handfuls: Vec<&[&Job]> = small.chunks(HANDFUL).collect();
    // Handed out from places far apart in the list, for the same reason.
    let stride = handfuls.len().div_ceil(threads).max(1);
    let order: Vec<usize> = (0..stride).flat_map(|start| (start..handfuls.len()).step_by(stride)).collect();
    let (next_big, next_small) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let full = AtomicBool::new(false);
    let (made, failed) = (Mutex::new(Vec::new()), Mutex::new(Vec::new()));
    let over = || progress.stopped() || full.load(Ordering::Relaxed);
    let run = |job: &Job| match copy_file(job, progress) {
        Ok(()) if job.top => made.lock().unwrap().push(job.to.clone()),
        Ok(()) => {}
        Err(DISK_FULL | HANDLE_DISK_FULL) => full.store(true, Ordering::Relaxed),
        Err(_) if progress.stopped() => {}
        Err(_) => failed.lock().unwrap().push((job.from.clone(), job.to.clone(), job.top)),
    };
    let work = |bigs: bool| {
        while bigs && !over() {
            let Some(job) = big.get(next_big.fetch_add(1, Ordering::Relaxed)) else { break };
            run(job);
        }
        while !over() {
            let Some(&at) = order.get(next_small.fetch_add(1, Ordering::Relaxed)) else { break };
            for job in handfuls[at] {
                if over() {
                    break;
                }
                run(job);
            }
        }
    };
    // No more threads than there's work for: one photo doesn't need sixteen.
    let threads = threads.min(big.len() + handfuls.len()).max(1);
    std::thread::scope(|s| {
        for n in 1..threads {
            let work = &work;
            let _ = std::thread::Builder::new().name("copy".into()).spawn_scoped(s, move || work(n < BIG_AT_ONCE));
        }
        // This thread is one of them, so it gets done even if no others could be started.
        work(true);
    });
    out.made.extend(made.into_inner().unwrap());
    if full.into_inner() {
        out.end = End::Full;
    } else if progress.stopped() {
        out.end = End::Stopped;
    }
    for (from, to, top) in failed.into_inner().unwrap() {
        if top { out.left.push(from) } else { out.failed.push((from, to)) }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("view-copying-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Its full name: the short one Windows sometimes gives has a ~ in it, which is fine too.
        dir
    }

    /// Every file and folder under one, with what's in it, when it was changed and how it's marked.
    fn all(dir: &Path) -> Vec<(String, Option<Vec<u8>>, Option<std::time::SystemTime>, u32)> {
        let (mut found, mut todo) = (Vec::new(), vec![dir.to_path_buf()]);
        while let Some(d) = todo.pop() {
            for e in std::fs::read_dir(&d).unwrap() {
                let e = e.unwrap();
                let (m, name) = (e.metadata().unwrap(), e.path().strip_prefix(dir).unwrap().to_string_lossy().into_owned());
                if m.is_dir() {
                    todo.push(e.path());
                }
                found.push((name, m.is_file().then(|| std::fs::read(e.path()).unwrap()), m.is_file().then(|| m.modified().unwrap()), m.file_attributes()));
            }
        }
        found.sort();
        found
    }

    fn tree(at: &Path) {
        for d in 0..12 {
            let dir = at.join(format!("d{d}")).join("inner");
            std::fs::create_dir_all(&dir).unwrap();
            for f in 0..40 {
                std::fs::write(dir.join(format!("f{f}.txt")), format!("{d}/{f}").repeat(f * 7)).unwrap();
            }
        }
        std::fs::create_dir_all(at.join("empty")).unwrap();
        std::fs::write(at.join("Ünïcode ✓.bin"), vec![9u8; 17 << 20]).unwrap();
        // What a download is marked with, kept beside the file and not in it.
        std::fs::write(at.join("d1").join("inner").join("f3.txt:Zone.Identifier"), "[ZoneTransfer]\r\nZoneId=3").unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(86400 * 400);
        std::fs::File::options().write(true).open(at.join("d2").join("inner").join("f4.txt")).unwrap().set_modified(old).unwrap();
        let ro = at.join("d3").join("inner").join("f5.txt");
        let mut p = std::fs::metadata(&ro).unwrap().permissions();
        p.set_readonly(true);
        std::fs::set_permissions(&ro, p).unwrap();
    }

    fn clear(dir: &Path) {
        for (name, contents, ..) in all(dir) {
            if contents.is_some() {
                let path = dir.join(name);
                let mut p = std::fs::metadata(&path).unwrap().permissions();
                #[allow(clippy::permissions_set_readonly_false)]
                p.set_readonly(false);
                std::fs::set_permissions(&path, p).unwrap();
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_folder_comes_out_the_same_however_many_threads() {
        let dir = scratch("same");
        let source = dir.join("source");
        tree(&source);
        for threads in [1, 8] {
            let into = dir.join(format!("into{threads}"));
            std::fs::create_dir_all(&into).unwrap();
            let p = Progress::new();
            let out = copy_with(&[source.clone()], &into, &p, threads);
            assert_eq!((out.end, out.left.len(), out.failed.len()), (End::Done, 0, 0));
            assert_eq!(out.made, [into.join("source")]);
            assert!(all(&source) == all(&into.join("source")));
            assert!(std::fs::read_to_string(into.join("source").join("d1").join("inner").join("f3.txt:Zone.Identifier")).unwrap().contains("ZoneId=3"));
            let (done, whole) = p.work();
            assert_eq!(done, whole);
            assert_eq!(p.files.load(Ordering::Relaxed), 12 * 40 + 1);
        }
        clear(&dir);
    }

    #[test]
    fn nothing_that_is_there_is_ever_touched() {
        let dir = scratch("there");
        let (from, into) = (dir.join("from"), dir.join("into"));
        std::fs::create_dir_all(from.join("album")).unwrap();
        std::fs::create_dir_all(into.join("ALBUM")).unwrap();
        std::fs::write(from.join("album").join("a.txt"), "new").unwrap();
        std::fs::write(into.join("ALBUM").join("a.txt"), "old").unwrap();
        std::fs::write(from.join("b.txt"), "new").unwrap();
        std::fs::write(into.join("B.TXT"), "old").unwrap();
        std::fs::write(from.join("c.txt"), "new").unwrap();
        let before = all(&from);
        let out = copy_with(&[from.join("album"), from.join("b.txt"), from.join("c.txt")], &into, &Progress::new(), 4);
        // Those whose names are taken are for Windows to ask about.
        assert_eq!(out.left, [from.join("album"), from.join("b.txt")]);
        assert_eq!(out.made, [into.join("c.txt")]);
        assert_eq!(std::fs::read_to_string(into.join("ALBUM").join("a.txt")).unwrap(), "old");
        assert_eq!(std::fs::read_to_string(into.join("b.txt")).unwrap(), "old");
        assert!(before == all(&from));
        // Taken between the look and the copy: refused all the same, and not half written.
        let late = Job { from: from.join("c.txt"), to: into.join("b.txt"), size: 3, top: true };
        assert_eq!(copy_file(&late, &Progress::new()), Err(80));
        assert_eq!(std::fs::read_to_string(into.join("b.txt")).unwrap(), "old");
        clear(&dir);
    }

    #[test]
    fn a_copy_beside_the_original_is_named_as_windows_names_it() {
        let dir = scratch("beside");
        std::fs::write(dir.join("a.b.txt"), "x").unwrap();
        std::fs::create_dir(dir.join("v1.2")).unwrap();
        std::fs::write(dir.join("v1.2").join("in"), "y").unwrap();
        for _ in 0..2 {
            assert_eq!(copy_with(&[dir.join("a.b.txt"), dir.join("v1.2")], &dir, &Progress::new(), 4).made.len(), 2);
        }
        for name in ["a.b - Copy.txt", "a.b - Copy (2).txt", "v1.2 - Copy\\in", "v1.2 - Copy (2)\\in"] {
            assert!(dir.join(name).is_file(), "{name}");
        }
        clear(&dir);
    }

    #[test]
    fn links_busy_files_and_impossible_copies_are_left_to_windows() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = scratch("left");
        let (from, into) = (dir.join("from"), dir.join("into"));
        std::fs::create_dir_all(from.join("linked")).unwrap();
        std::fs::create_dir_all(from.join("busy")).unwrap();
        std::fs::create_dir_all(&into).unwrap();
        // A junction, which needs no administrator to make.
        let link = from.join("linked").join("away");
        assert!(std::process::Command::new("cmd").args(["/c", "mklink", "/j"]).arg(&link).arg(&into).output().unwrap().status.success());
        std::fs::write(from.join("busy").join("held.txt"), "held").unwrap();
        std::fs::write(from.join("busy").join("free.txt"), "free").unwrap();
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(from.join("busy").join("held.txt")).unwrap();
        let out = copy_with(&[from.join("linked"), from.join("busy"), from.clone(), dir.join("missing")], &into, &Progress::new(), 4);
        // `from` has the link somewhere inside it, so all of it goes to Windows.
        assert_eq!(out.left, [from.join("linked"), from.clone(), dir.join("missing")]);
        assert_eq!(out.failed, [(from.join("busy").join("held.txt"), into.join("busy").join("held.txt"))]);
        assert!(into.join("busy").join("free.txt").is_file() && !into.join("busy").join("held.txt").exists());
        assert!(!into.join("linked").exists());
        drop(held);
        // Into itself, and to another computer.
        let deep = from.join("busy").join("deep");
        std::fs::create_dir(&deep).unwrap();
        assert_eq!(copy_with(&[from.join("busy")], &deep, &Progress::new(), 4).left, [from.join("busy")]);
        assert_eq!(copy_with(&[from.join("busy")], Path::new(r"\\nas\share"), &Progress::new(), 4).left, [from.join("busy")]);
        std::fs::remove_dir(&link).unwrap();
        clear(&dir);
    }

    #[test]
    fn a_long_path_is_no_trouble_and_stopping_leaves_no_half_files() {
        let dir = scratch("stop");
        let mut deep = PathBuf::from(format!("\\\\?\\{}", dir.join("from").display()));
        for _ in 0..6 {
            deep.push("a folder with rather a long name to it, fifty letters");
        }
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("end.txt"), "there").unwrap();
        let into = dir.join("into");
        std::fs::create_dir(&into).unwrap();
        let out = copy_with(&[dir.join("from")], &into, &Progress::new(), 4);
        assert_eq!((out.end, out.failed.len(), out.left.len()), (End::Done, 0, 0));
        let there = PathBuf::from(format!("\\\\?\\{}", into.display())).join(deep.strip_prefix(format!("\\\\?\\{}", dir.display())).unwrap());
        assert_eq!(std::fs::read_to_string(there.join("end.txt")).unwrap(), "there");

        let big = dir.join("big.bin");
        std::fs::write(&big, vec![5u8; 400 << 20]).unwrap();
        let p = Progress::new();
        let out = std::thread::scope(|s| {
            let copying = s.spawn(|| copy_with(&[big.clone()], &into, &p, 4));
            while p.bytes.load(Ordering::Relaxed) == 0 && !copying.is_finished() {
                std::hint::spin_loop();
            }
            p.stop();
            copying.join().unwrap()
        });
        assert_eq!(out.end, End::Stopped);
        assert!(out.made.is_empty() && !into.join("big.bin").exists());
        std::fs::remove_dir_all(format!("\\\\?\\{}", dir.display())).unwrap();
    }

    /// Timing, against Windows' own: `cargo test --release -- --ignored --nocapture copy_speed`.
    #[test]
    #[ignore]
    fn copy_speed() {
        let dir = scratch("speed");
        let source = dir.join("source");
        for d in 0..20 {
            let p = source.join(format!("d{d}"));
            std::fs::create_dir_all(&p).unwrap();
            for f in 0..150 {
                std::fs::write(p.join(format!("f{f}.txt")), vec![f as u8; 4096]).unwrap();
            }
        }
        for round in 0..3 {
            for threads in [1, 4, 8, 12, 16] {
                let into = dir.join(format!("{round}-{threads}"));
                std::fs::create_dir(&into).unwrap();
                let t = Instant::now();
                assert_eq!(copy_with(&[source.clone()], &into, &Progress::new(), threads).end, End::Done);
                println!("round {round}, {threads:2} threads: {} ms", t.elapsed().as_millis());
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Timing on a folder of one's own: `VIEW_TREE=... VIEW_THREADS=8`.
    #[test]
    #[ignore]
    fn copy_one() {
        let from = PathBuf::from(std::env::var("VIEW_TREE").unwrap());
        let into = from.with_file_name("copied");
        std::fs::create_dir(&into).unwrap();
        let t = Instant::now();
        let out = copy_with(&[from], &into, &Progress::new(), std::env::var("VIEW_THREADS").unwrap().parse().unwrap());
        println!("{:?} in {} ms", out.end, t.elapsed().as_millis());
    }

    /// A link that leads nowhere has a name all the same, and isn't written through.
    #[test]
    fn a_link_that_leads_nowhere_is_not_written_through() {
        let dir = scratch("link");
        let (from, link, target) = (dir.join("a.txt"), dir.join("link.txt"), dir.join("elsewhere.txt"));
        std::fs::write(&from, "a").unwrap();
        // Making one takes a permission not every account has: then there's nothing to try.
        if std::os::windows::fs::symlink_file(&target, &link).is_ok() {
            assert!(copy_file(&Job { from, to: link, size: 1, top: true }, &Progress::new()).is_err());
            assert!(!target.exists());
        } else {
            eprintln!("no permission to make links: not tried");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The same for a folder.
    #[test]
    fn a_folder_is_not_made_through_a_link_that_leads_nowhere() {
        let dir = scratch("folder-link");
        let (from, link, target) = (dir.join("from"), dir.join("link"), dir.join("elsewhere"));
        std::fs::create_dir(&from).unwrap();
        if std::os::windows::fs::symlink_dir(&target, &link).is_ok() {
            assert!(make_dir(&from, &link).is_err());
            assert!(!target.exists());
        } else {
            eprintln!("no permission to make links: not tried");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Names that Windows reads as something else when they're written plainly.
    #[test]
    fn odd_names_in_a_folder_are_copied_to_the_letter() {
        let dir = scratch("odd-names");
        let (from, into) = (dir.join("from"), dir.join("into"));
        std::fs::create_dir(&from).unwrap();
        std::fs::create_dir(&into).unwrap();
        let exact = |folder: &Path, name: &str| PathBuf::from(format!("\\\\?\\{}\\{name}", folder.display()));
        let names = ["a", "a.", "nul"];
        for name in names {
            std::fs::write(exact(&from, name), name).unwrap();
        }
        // Two folders, each with a file the other hasn't.
        let folders = [("b", "one"), ("b.", "two")];
        for (folder, file) in folders {
            std::fs::create_dir(exact(&from, folder)).unwrap();
            std::fs::write(exact(&from, folder).join(file), file).unwrap();
        }
        let out = copy_with(&[from], &into, &Progress::new(), 1);
        assert!(out.left.is_empty() && out.failed.is_empty());
        for name in names {
            assert_eq!(std::fs::read(exact(&into.join("from"), name)).unwrap(), name.as_bytes());
        }
        for (folder, file) in folders {
            let copied: Vec<_> = std::fs::read_dir(exact(&into.join("from"), folder)).unwrap().map(|e| e.unwrap().file_name()).collect();
            assert_eq!(copied, [file]);
        }
        std::fs::remove_dir_all(format!("\\\\?\\{}", dir.display())).unwrap();
    }
}
