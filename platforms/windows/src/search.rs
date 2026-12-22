//! Finding files in the folders below the one that's open.
//!
//! View's own engine reads the whole tree once, a folder to a thread on every core, into a
//! compact list of names kept in memory. Everything typed after that is answered from the list
//! in a few milliseconds, and matches turn up while the tree is still being read. Each new search
//! brings the list up to date behind the old one's answers, so a file made a minute ago is found.
//!
//! Bringing it up to date seldom means reading the tree again. Windows keeps a list of what's
//! changed on an NTFS drive (see `journal`), and only the folders in it are read. That's how a
//! list kept on disk from last time is good for the first search after a restart too, with
//! nothing left running in between to watch for changes. Where Windows has no such list, or it
//! doesn't go back far enough, the whole tree is read as it was the first time.
//!
//! Keeping names on disk and catching up from the drive's own list of changes are ideas from
//! rustyfiles (https://github.com/gelenmedya/rustyfiles); how it's done here is View's own.
//!
//! If Everything (voidtools) is running, it's asked instead: it already has every name on the
//! disk in memory, so there's nothing to read. An empty answer from it falls back to View's own
//! engine, for the drives and folders it's been told not to index.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::journal::{self, Moment};
use crate::util;

/// The most matches handed over: past this, the search wants narrowing, not scrolling.
pub const CAP: usize = 5000;

/// A file or folder that matched.
pub struct Found {
    pub path: PathBuf,
    pub name: String,
    pub dir: bool,
    pub size: u64,
    /// As Windows counts it: tenths of a microsecond since 1601.
    pub modified: u64,
    /// It, or a folder it's in, is hidden.
    pub hidden: bool,
}

/// Some of a search's matches, as they're found.
pub struct Batch {
    pub generation: u64,
    pub found: Vec<Found>,
    /// These are from the tree as it is now, not from a list read earlier.
    pub fresh: bool,
    /// The search is over: what's fresh is all there is.
    pub done: bool,
    /// How many matched, counting those past the cap.
    pub total: usize,
    pub everything: bool,
    /// Everything has nothing at all from the folder searched: it doesn't keep track of it.
    pub unknown: bool,
}

// ---- What's being looked for ----

/// What was typed, as words that must all be in a name. A word with `*` or `?` in it has to
/// match the whole name instead.
pub struct Needle {
    terms: Vec<Term>,
}

enum Term {
    Plain { lower: String, ascii: bool, rare: usize },
    Wild(Vec<char>),
    /// `kind:image` and the like: any of these extensions.
    Kind(&'static [&'static str]),
}

/// The kinds of file `kind:` knows: what each can be called, and the extensions it means.
const KINDS: &[(&[&str], &[&str])] = &[
    (&["image", "picture", "photo", "pic"], &["jpg", "jpeg", "jpe", "jfif", "png", "gif", "webp", "bmp", "heic", "heif", "hif", "avif", "tif", "tiff", "svg", "ico", "psd", "raw", "dng", "cr2", "cr3", "nef", "arw", "orf", "rw2"]),
    (&["video", "film", "movie"], &["mp4", "mov", "mkv", "avi", "webm", "m4v", "wmv", "mpg", "mpeg", "mts", "m2ts", "flv", "3gp"]),
    (&["audio", "music", "sound", "song"], &["mp3", "flac", "wav", "m4a", "aac", "ogg", "opus", "wma", "aiff", "aif"]),
    (&["document", "doc", "text"], &["pdf", "doc", "docx", "odt", "rtf", "txt", "md", "xls", "xlsx", "ods", "csv", "ppt", "pptx", "odp", "epub"]),
    (&["archive", "zip"], &["zip", "7z", "rar", "tar", "gz", "tgz", "bz2", "xz", "zst", "cab", "iso"]),
    (&["code", "source"], &["rs", "c", "h", "cpp", "hpp", "cs", "py", "js", "ts", "tsx", "jsx", "go", "java", "kt", "swift", "rb", "php", "lua", "sh", "ps1", "bat", "cmd", "html", "css", "scss", "json", "toml", "yaml", "yml", "xml", "sql"]),
    (&["model", "3d"], &["stl", "step", "stp", "3mf", "obj", "gltf", "glb", "fbx", "ply", "iges", "igs", "dae"]),
    (&["app", "program", "exe"], &["exe", "msi", "lnk", "appx", "msix"]),
];

/// The extensions a kind's name stands for: "image", "videos", "Music".
pub fn kind(name: &str) -> Option<&'static [&'static str]> {
    let name = name.to_lowercase();
    let single = name.strip_suffix('s').unwrap_or(&name);
    KINDS.iter().find(|(names, _)| names.contains(&name.as_str()) || names.contains(&single)).map(|(_, exts)| *exts)
}

/// Whether an extension (in lower case) is one of a kind's.
pub fn is_kind(ext: &str, name: &str) -> bool {
    kind(name).is_some_and(|exts| exts.contains(&ext))
}

/// What was typed, in Everything's words: `kind:image` as the extensions it means.
fn for_everything(text: &str) -> String {
    let words: Vec<String> = text
        .split_whitespace()
        .map(|word| match word.to_lowercase().strip_prefix("kind:").and_then(kind) {
            Some(exts) => format!("ext:{}", exts.join(";")),
            None => word.to_string(),
        })
        .collect();
    words.join(" ")
}

/// The byte of a word that turns up least in file names, to look for first.
fn rarest(word: &[u8]) -> usize {
    const COMMON: &[u8] = b"etaoinsrhldcumfpgwybvkxjqz";
    let score = |b: u8| match b {
        b'a'..=b'z' => COMMON.iter().position(|&c| c == b).unwrap_or(0),
        b'0'..=b'9' => 14,
        b'.' | b'_' | b'-' | b' ' => 8,
        _ => 30,
    };
    (0..word.len()).max_by_key(|&i| score(word[i])).unwrap_or(0)
}

fn wild(pattern: &[char], name: &[char]) -> bool {
    let (mut p, mut n, mut star, mut mark) = (0, 0, None, 0);
    while n < name.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == name[n]) {
            p += 1;
            n += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            mark = n;
            p += 1;
        } else if let Some(s) = star {
            p = s + 1;
            mark += 1;
            n = mark;
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

impl Needle {
    pub fn new(text: &str) -> Needle {
        let terms = text
            .split_whitespace()
            .map(|word| {
                let lower = word.to_lowercase();
                if let Some(exts) = lower.strip_prefix("kind:").and_then(kind) {
                    Term::Kind(exts)
                } else if lower.contains(['*', '?']) {
                    Term::Wild(lower.chars().collect())
                } else {
                    Term::Plain { ascii: lower.is_ascii(), rare: rarest(lower.as_bytes()), lower }
                }
            })
            .collect();
        Needle { terms }
    }

    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    pub fn matches(&self, name: &str) -> bool {
        self.matches_but(name, usize::MAX)
    }

    /// Whether every word but one, already known to be there, is in the name.
    fn matches_but(&self, name: &str, known: usize) -> bool {
        let mut lowered: Option<String> = None;
        for (i, term) in self.terms.iter().enumerate() {
            if i == known {
                continue;
            }
            let ok = match term {
                Term::Plain { lower, ascii: true, .. } => name.len() >= lower.len() && name.as_bytes().windows(lower.len()).any(|w| w.eq_ignore_ascii_case(lower.as_bytes())),
                Term::Plain { lower, .. } => lowered.get_or_insert_with(|| name.to_lowercase()).contains(lower.as_str()),
                Term::Wild(pattern) => wild(pattern, &lowered.get_or_insert_with(|| name.to_lowercase()).chars().collect::<Vec<_>>()),
                Term::Kind(exts) => name.rsplit_once('.').is_some_and(|(stem, ext)| !stem.is_empty() && exts.iter().any(|e| e.eq_ignore_ascii_case(ext))),
            };
            if !ok {
                return false;
            }
        }
        true
    }
}

// ---- View's own engine: the tree, read into memory ----

const IS_DIR: u32 = 1 << 31;
const IS_HIDDEN: u32 = 1 << 30;
/// A size too big to keep in what's left of the number: looked up when the file is found.
const BIG: u32 = IS_HIDDEN - 1;

/// A few thousand files from folders read one after another, kept as tightly as they go, since
/// a whole drive has a million of them: the names end to end, each closed with a zero, and
/// eight bytes more a file.
#[derive(Default)]
struct Chunk {
    names: Vec<u8>,
    /// Where each name starts, and where the last one ends.
    starts: Vec<u32>,
    /// Size with the two flags in its top bits, and when it was last changed, in seconds
    /// since 1970.
    meta: Vec<(u32, u32)>,
    /// The folders' paths end to end, without backslashes on their ends.
    paths: String,
    dirs: Vec<Dir>,
}

/// One folder in a chunk.
#[derive(Clone, Copy)]
struct Dir {
    /// Its first file, and where its path starts.
    first: u32,
    path: u32,
    /// Windows' own number for it; nought where there's none.
    id: u64,
    /// Which of the folders read again it was come upon by way of; that folder itself, if it's
    /// one of them. Means nothing once the list is whole.
    by: u32,
    /// It, or a folder it's in, is hidden.
    hidden: bool,
}

impl Chunk {
    fn name(&self, i: usize) -> &str {
        std::str::from_utf8(&self.names[self.starts[i] as usize..self.starts[i + 1] as usize - 1]).unwrap_or_default()
    }

    fn path(&self, dir: usize) -> &str {
        &self.paths[self.dirs[dir].path as usize..self.dirs.get(dir + 1).map_or(self.paths.len(), |next| next.path as usize)]
    }

    /// The folder a file is in.
    fn dir_of(&self, i: usize) -> usize {
        self.dirs.partition_point(|d| d.first as usize <= i) - 1
    }

    fn found(&self, i: usize, dir: usize) -> Found {
        let (name, (bits, seconds)) = (self.name(i), self.meta[i]);
        let path = format!("{}\\{name}", self.path(dir));
        let mut size = (bits & BIG) as u64;
        if bits & BIG == BIG {
            use windows::Win32::Storage::FileSystem::{GetFileAttributesExW, GetFileExInfoStandard, WIN32_FILE_ATTRIBUTE_DATA};
            let mut data = WIN32_FILE_ATTRIBUTE_DATA::default();
            if unsafe { GetFileAttributesExW(PCWSTR(util::wide(&path).as_ptr()), GetFileExInfoStandard, &mut data as *mut _ as *mut _) }.is_ok() {
                size = ((data.nFileSizeHigh as u64) << 32) | data.nFileSizeLow as u64;
            }
        }
        let modified = if seconds == 0 { 0 } else { seconds as u64 * 10_000_000 + SINCE_1601 };
        Found { path: PathBuf::from(path), name: name.to_string(), dir: bits & IS_DIR != 0, size, modified, hidden: self.dirs[dir].hidden || bits & IS_HIDDEN != 0 }
    }

    /// The chunk with some of its folders taken out; nothing if that's all of them.
    fn without(&self, gone: &dyn Fn(usize) -> bool) -> Option<Chunk> {
        let mut kept = Chunk::default();
        for d in (0..self.dirs.len()).filter(|&d| !gone(d)) {
            let (first, end) = (self.dirs[d].first as usize, self.dirs.get(d + 1).map_or(self.meta.len(), |next| next.first as usize));
            kept.dirs.push(Dir { first: kept.meta.len() as u32, path: kept.paths.len() as u32, ..self.dirs[d] });
            kept.paths.push_str(self.path(d));
            let (from, base) = (self.starts[first], kept.names.len() as u32);
            kept.names.extend_from_slice(&self.names[from as usize..self.starts[end] as usize]);
            kept.starts.extend(self.starts[first..end].iter().map(|s| s - from + base));
            kept.meta.extend_from_slice(&self.meta[first..end]);
        }
        kept.tighten();
        (!kept.dirs.is_empty()).then_some(kept)
    }

    fn tighten(&mut self) {
        self.starts.push(self.names.len() as u32);
        self.names.shrink_to_fit();
        self.starts.shrink_to_fit();
        self.meta.shrink_to_fit();
        self.paths.shrink_to_fit();
        self.dirs.shrink_to_fit();
    }
}

/// 1970 as Windows counts time: in tenths of a microsecond since 1601.
const SINCE_1601: u64 = 116_444_736_000_000_000;

/// A folder to be read: where it is, whether it's hidden or in one that is, Windows' number for
/// it, whether it's only to be read again, not what was below it before as well, and by way of
/// which of those it was come upon.
struct Folder {
    path: String,
    hidden: bool,
    id: u64,
    again: bool,
    by: u32,
}

/// Folders waiting to be read, and how many are waiting or being read.
type Queue = (Vec<Folder>, usize);

/// A list being brought up to date by reading only the folders something has changed in.
struct Patch {
    /// Let go of once it's been used, or each list would hold on to every one before it.
    old: Mutex<Option<Arc<Index>>>,
    /// The folders read again, and the same in the order they were put down.
    redo: HashSet<String>,
    order: Vec<String>,
    /// The folders that were in those, by number: where, whether hidden, and whether it's still
    /// there. One that isn't has gone or has another name now, and all below it with it; one
    /// that's there and isn't among these is new, and is read all the way down.
    known: Mutex<HashMap<u64, (String, bool, bool)>>,
    parts: Mutex<Vec<Arc<Chunk>>>,
}

/// Where a new list starts from.
enum From {
    Nothing,
    Held(Arc<Index>),
    /// One kept on disk.
    Saved(PathBuf),
}

pub struct Index {
    /// The folder it was asked for, and the one it turned out to be of, if that's further up.
    root: String,
    wide: OnceLock<String>,
    /// Whether hidden files and folders were read too.
    hidden: AtomicBool,
    /// The older list there was to start from, once that's known, to answer from meanwhile.
    earlier: Mutex<Option<Option<Arc<Index>>>>,
    patch: OnceLock<Patch>,
    /// The moment in the drive's list of changes that this is true of, or a little after.
    moment: OnceLock<Moment>,
    /// Where lists are kept on disk, if they're to be, and when this one last was, in seconds
    /// since 1970.
    store: Option<PathBuf>,
    kept: AtomicU64,
    /// What's been read so far, and whether that's all of it.
    chunks: Mutex<(Vec<Arc<Chunk>>, bool)>,
    grew: Condvar,
    queue: Mutex<Queue>,
    work: Condvar,
    stop: AtomicBool,
    /// Threads still reading: when the last one's done, so is the list.
    reading: AtomicUsize,
    files: AtomicUsize,
    started: Instant,
    finished: Mutex<Option<Instant>>,
}

// Folders are read through Windows' native calls rather than FindFirstFile: no path to convert
// and no buffer to set up and tear down for each of a hundred thousand folders.
#[repr(C)]
struct NtName {
    len: u16,
    room: u16,
    text: *const u16,
}

#[repr(C)]
struct NtObject {
    size: u32,
    root: isize,
    name: *const NtName,
    attributes: u32,
    security: usize,
    quality: usize,
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtOpenFile(handle: *mut isize, access: u32, object: *const NtObject, status: *mut [usize; 2], share: u32, options: u32) -> i32;
    fn NtQueryDirectoryFile(handle: isize, event: isize, apc: usize, context: usize, status: *mut [usize; 2], buffer: *mut u8, len: u32, class: u32, single: u8, name: usize, restart: u8) -> i32;
    fn NtClose(handle: isize) -> i32;
}

/// Open a folder to list it.
fn open(dir: &str) -> Option<isize> {
    let path: Vec<u16> = if let Some(rest) = dir.strip_prefix("\\\\") { format!("\\??\\UNC\\{rest}\\") } else { format!("\\??\\{dir}\\") }.encode_utf16().collect();
    let bytes = u16::try_from(path.len() * 2).ok()?;
    let name = NtName { len: bytes, room: bytes, text: path.as_ptr() };
    // Names any case, and the folder opened as one, to list, waiting for each answer.
    let object = NtObject { size: std::mem::size_of::<NtObject>() as u32, root: 0, name: &name, attributes: 0x40, security: 0, quality: 0 };
    let (mut handle, mut status) = (0isize, [0usize; 2]);
    (unsafe { NtOpenFile(&mut handle, 0x0010_0001, &object, &mut status, 7, 0x4021) } >= 0).then_some(handle)
}

/// Past this many folders to read again, the whole tree may as well be.
const MANY: usize = 20_000;

impl Index {
    /// Start a list of everything below a folder: from an older one if there is one and the
    /// drive can say what's changed since, and otherwise by reading the lot.
    fn start(root: &str, hidden: bool, from: From, store: Option<PathBuf>) -> Arc<Index> {
        let index = Arc::new(Index {
            root: root.to_string(),
            wide: OnceLock::new(),
            hidden: AtomicBool::new(hidden),
            earlier: Mutex::new(None),
            patch: OnceLock::new(),
            moment: OnceLock::new(),
            store,
            kept: AtomicU64::new(0),
            chunks: Mutex::default(),
            grew: Condvar::new(),
            queue: Mutex::default(),
            work: Condvar::new(),
            stop: AtomicBool::new(false),
            reading: AtomicUsize::new(0),
            files: AtomicUsize::new(0),
            started: Instant::now(),
            finished: Mutex::new(None),
        });
        let filling = index.clone();
        let _ = std::thread::Builder::new().name("search".into()).spawn(move || filling.fill(from));
        index
    }

    /// Put the first folders to be read in the queue, and threads to reading them. This thread
    /// is one of them.
    fn fill(self: Arc<Index>, from: From) {
        let old = match from {
            From::Nothing => None,
            From::Held(old) => Some(old),
            From::Saved(file) => {
                let old = load(&file);
                if old.is_none() {
                    // Not whole, or from another version of View.
                    let _ = std::fs::remove_file(&file);
                }
                old.map(Arc::new)
            }
        };
        let folders = old.as_ref().and_then(|old| self.catch_up(old)).unwrap_or_else(|| {
            if let Some(moment) = Some(&self.root).filter(|r| !r.starts_with("\\\\")).and_then(|r| journal::now(r)) {
                let _ = self.moment.set(moment);
            }
            vec![Folder { path: self.root.clone(), hidden: false, id: number(&self.root), again: false, by: 0 }]
        });
        *self.earlier.lock().unwrap() = Some(old);
        // A thread to a core: measured, more than that reads no faster, since what takes the
        // time is Windows opening each folder. A share over the network is asked more gently.
        let threads = if self.root.starts_with("\\\\") { 4 } else { std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 16) };
        let threads = if self.patch.get().is_some() { threads.min(folders.len() / 4 + 1) } else { threads };
        self.reading.store(threads, Ordering::Relaxed);
        *self.queue.lock().unwrap() = { let n = folders.len(); (folders, n) };
        // Whoever is waiting to answer can start on the older list. (Through the lock, so that
        // it's told either before it looks or after it has begun to wait.)
        drop(self.chunks.lock().unwrap());
        self.grew.notify_all();
        for _ in 1..threads {
            let index = self.clone();
            if std::thread::Builder::new().name("search".into()).spawn(move || index.work()).is_err() {
                self.reading.fetch_sub(1, Ordering::Relaxed);
            }
        }
        self.work();
    }

    /// Work out what of an older list has to be read again, from what the drive says has changed
    /// since. Nothing if it can't say, or if it's so much that reading everything is as quick.
    fn catch_up(&self, old: &Arc<Index>) -> Option<Vec<Folder>> {
        let root = old.top().to_string();
        // Another folder may have its name by now, or another drive its letter.
        let id = number(&root);
        let chunks = old.chunks.lock().unwrap().0.clone();
        let every = || chunks.iter().flat_map(|c| (0..c.dirs.len()).map(move |d| (c.path(d), c.dirs[d])));
        if id == 0 || !every().any(|(path, d)| d.id == id && path == root) {
            return None;
        }
        let (ids, moment) = journal::changed(&root, *old.moment.get()?)?;
        let mut redo = HashSet::new();
        for (path, _) in every().filter(|(_, d)| ids.contains(&d.id)) {
            redo.insert(path.to_string());
            // A folder's date changes with what's in it, and the date is on the list of the
            // folder above. That's also where it shows if it's gone altogether.
            if let Some(cut) = path.rfind('\\').filter(|_| path.len() > root.len()) {
                redo.insert(path[..cut].to_string());
            }
        }
        if redo.len() > MANY {
            return None;
        }
        let (mut known, mut folders) = (HashMap::new(), Vec::new());
        for (path, d) in every().filter(|_| !redo.is_empty()) {
            if redo.contains(path) {
                folders.push(Folder { path: path.to_string(), hidden: d.hidden, id: d.id, again: true, by: folders.len() as u32 });
            }
            if path.len() > root.len() && path.rfind('\\').is_some_and(|cut| redo.contains(&path[..cut])) {
                known.insert(d.id, (path.to_string(), d.hidden, false));
            }
        }
        self.hidden.store(old.hidden.load(Ordering::Relaxed), Ordering::Relaxed);
        self.kept.store(old.kept.load(Ordering::Relaxed), Ordering::Relaxed);
        let _ = self.moment.set(moment);
        let _ = self.patch.set(Patch { old: Mutex::new(Some(old.clone())), redo, order: folders.iter().map(|f: &Folder| f.path.clone()).collect(), known: Mutex::new(known), parts: Mutex::default() });
        let _ = self.wide.set(root);
        Some(folders)
    }

    /// The older list with the folders read again in place of what it had for them.
    fn patched(&self, patch: &Patch) -> Vec<Arc<Chunk>> {
        let gone: HashSet<String> = std::mem::take(&mut *patch.known.lock().unwrap()).into_values().filter(|(_, _, there)| !there).map(|(path, ..)| path).collect();
        let in_gone = |path: &str| !gone.is_empty() && (gone.contains(path) || path.match_indices('\\').any(|(cut, _)| gone.contains(&path[..cut])));
        let trim = |chunk: &Arc<Chunk>, out: &dyn Fn(usize) -> bool| if (0..chunk.dirs.len()).any(out) { chunk.without(out).map(Arc::new) } else { Some(chunk.clone()) };
        let old = patch.old.lock().unwrap().take().map(|old| old.chunks.lock().unwrap().0.clone()).unwrap_or_default();
        let mut chunks: Vec<Arc<Chunk>> = Vec::with_capacity(old.len());
        for c in &old {
            chunks.extend(trim(c, &|d| patch.redo.contains(c.path(d)) || in_gone(c.path(d))));
        }
        // One read again where it used to be may be in a folder that's since gone, with another
        // in its place. That one was come upon from above and read all the way down, so whatever
        // was found by way of the one that's gone is there twice.
        let astray: Vec<bool> = patch.order.iter().map(|path| in_gone(path)).collect();
        for c in std::mem::take(&mut *patch.parts.lock().unwrap()) {
            chunks.extend(trim(&c, &|d| astray[c.dirs[d].by as usize]));
        }
        chunks
    }

    /// The folder everything in the list is below.
    fn top(&self) -> &str {
        self.wide.get().unwrap_or(&self.root)
    }

    /// Put what a thread has read on the list.
    fn hand_over(&self, chunk: &mut Chunk) {
        if chunk.dirs.is_empty() {
            return;
        }
        let mut chunk = std::mem::take(chunk);
        chunk.tighten();
        // What's read to bring an older list up to date is put with it all at once, at the end.
        if let Some(patch) = self.patch.get() {
            return patch.parts.lock().unwrap().push(Arc::new(chunk));
        }
        self.files.fetch_add(chunk.meta.len(), Ordering::Relaxed);
        self.chunks.lock().unwrap().0.push(Arc::new(chunk));
        self.grew.notify_all();
    }

    fn work(&self) {
        // Room for a few hundred files at a go, used for every folder this thread reads.
        let mut buffer = vec![0u64; 8192];
        let mut chunk = Chunk::default();
        let mut since = Instant::now();
        loop {
            let job = {
                let mut q = self.queue.lock().unwrap();
                loop {
                    if self.stop.load(Ordering::Relaxed) {
                        break None;
                    }
                    if let Some(job) = q.0.pop() {
                        break Some(job);
                    }
                    if q.1 == 0 {
                        break None;
                    }
                    // Nothing to read just now: what's in hand needn't wait with it.
                    drop(q);
                    self.hand_over(&mut chunk);
                    q = self.queue.lock().unwrap();
                    if q.0.is_empty() && q.1 != 0 && !self.stop.load(Ordering::Relaxed) {
                        q = self.work.wait(q).unwrap();
                    }
                }
            };
            let Some(folder) = job else { break };
            let below = self.read_dir(&folder, &mut buffer, &mut chunk);
            // Handed over a few thousand files at a time, or sooner when the disk is slow, so
            // matches show while the rest is read.
            if chunk.names.len() > 96 * 1024 || since.elapsed() > Duration::from_millis(40) {
                self.hand_over(&mut chunk);
                since = Instant::now();
            }
            let mut q = self.queue.lock().unwrap();
            q.1 = q.1 + below.len() - 1;
            q.0.extend(below);
            drop(q);
            self.work.notify_all();
        }
        self.hand_over(&mut chunk);
        self.work.notify_all();
        if self.reading.fetch_sub(1, Ordering::AcqRel) != 1 {
            return;
        }
        // The last one done.
        let whole = !self.stop.load(Ordering::Relaxed);
        let patched = self.patch.get().filter(|_| whole).map(|patch| self.patched(patch));
        let mut chunks = self.chunks.lock().unwrap();
        if let Some(patched) = patched {
            self.files.store(patched.iter().map(|c| c.meta.len()).sum(), Ordering::Relaxed);
            chunks.0 = patched;
        }
        chunks.1 = true;
        *self.earlier.lock().unwrap() = Some(None);
        // One that was stopped isn't all there, and is no good to start another from.
        if whole {
            *self.finished.lock().unwrap() = Some(Instant::now());
        }
        drop(chunks);
        self.grew.notify_all();
        if util::tracing() {
            let how = self.patch.get().map_or("read".to_string(), |p| format!("read {} changed folders of", p.redo.len()));
            util::trace(&format!("search: {how} {} files in {:.0} ms", self.files.load(Ordering::Relaxed), self.started.elapsed().as_secs_f64() * 1000.0));
        }
        if whole {
            self.keep();
        }
    }

    /// Add a folder's files to a chunk, and say which folders are in it.
    fn read_dir(&self, folder: &Folder, buffer: &mut [u64], chunk: &mut Chunk) -> Vec<Folder> {
        let (path, hidden, with_hidden) = (folder.path.as_str(), folder.hidden, self.hidden.load(Ordering::Relaxed));
        let mut below = Vec::new();
        let Some(handle) = open(path) else { return below };
        let files = chunk.meta.len();
        let (base, room) = (buffer.as_mut_ptr() as *mut u8, buffer.len() * 8);
        let mut utf8 = [0u8; 4];
        let mut status = [0usize; 2];
        // With Windows' number for each file, where there are such numbers.
        let (mut class, mut name_at) = (38, 80);
        // Each call fills the buffer with as many files as fit: name, size, date and attributes.
        loop {
            let answer = unsafe { NtQueryDirectoryFile(handle, 0, 0, 0, &mut status, base, room as u32, class, 0, 0, 0) };
            // There aren't on every drive: then without. (That is, "not a kind of question I
            // know", "not supported" or "not one I can answer", and not "no more files".)
            if class == 38 && matches!(answer as u32, 0xC000_0003 | 0xC000_00BB | 0xC000_000D | 0xC000_0010) {
                (class, name_at) = (2, 68);
                continue;
            }
            if answer < 0 || status[1] == 0 {
                break;
            }
            let mut at = 0usize;
            loop {
                // Safe to read: Windows wrote whole entries, each starting on an 8-byte boundary.
                let entry = unsafe { base.add(at) };
                let u32_at = |offset: usize| unsafe { (entry.add(offset) as *const u32).read() };
                let u64_at = |offset: usize| unsafe { (entry.add(offset) as *const u64).read() };
                let (next, attrs, name_bytes) = (u32_at(0) as usize, u32_at(56), u32_at(60) as usize);
                if at + name_at + name_bytes > room {
                    break;
                }
                let wide = unsafe { std::slice::from_raw_parts(entry.add(name_at) as *const u16, name_bytes / 2) };
                let is_hidden = attrs & 0x2 != 0;
                if wide != [b'.' as u16] && wide != [b'.' as u16, b'.' as u16] && (with_hidden || !is_hidden) {
                    let is_dir = attrs & 0x10 != 0;
                    let start = chunk.names.len();
                    chunk.starts.push(start as u32);
                    if wide.iter().all(|&u| u < 0x80) {
                        chunk.names.extend(wide.iter().map(|&u| u as u8));
                    } else {
                        for c in char::decode_utf16(wide.iter().copied()) {
                            chunk.names.extend_from_slice(c.unwrap_or('\u{FFFD}').encode_utf8(&mut utf8).as_bytes());
                        }
                    }
                    // A junction or a link to somewhere else isn't followed: what's there is
                    // found where it really is, and a loop can't be walked round for ever. For
                    // those, Windows puts what kind of link it is where the entry's last number
                    // goes.
                    let link = attrs & 0x400 != 0 && u32_at(64) & 0x2000_0000 != 0;
                    if is_dir && !link {
                        let name = std::str::from_utf8(&chunk.names[start..]).unwrap_or_default();
                        let inside = Folder { path: format!("{path}\\{name}"), hidden: hidden || is_hidden, id: if class == 38 { u64_at(72) } else { 0 }, again: false, by: folder.by };
                        if !(folder.again && self.still_there(&inside)) {
                            below.push(inside);
                        }
                    }
                    chunk.names.push(0);
                    let size = if is_dir { 0 } else { u64_at(40).min(BIG as u64) as u32 };
                    let seconds = u64_at(24).saturating_sub(SINCE_1601) / 10_000_000;
                    chunk.meta.push((size | if is_dir { IS_DIR } else { 0 } | if is_hidden { IS_HIDDEN } else { 0 }, seconds.min(u32::MAX as u64) as u32));
                }
                if next == 0 {
                    break;
                }
                at += next;
            }
        }
        unsafe {
            NtClose(handle);
        }
        // Even one with nothing in it: something may be put there.
        chunk.dirs.push(Dir { first: files as u32, path: chunk.paths.len() as u32, id: folder.id, by: folder.by, hidden });
        chunk.paths.push_str(path);
        below
    }

    /// Whether a folder found in one that's read again was there before, just as it is: then
    /// what's below it needn't be read, since anything changed there is down to be read itself.
    fn still_there(&self, folder: &Folder) -> bool {
        let Some(patch) = self.patch.get() else { return false };
        let mut known = patch.known.lock().unwrap();
        let Some((path, hidden, there)) = known.get_mut(&folder.id) else { return false };
        let same = *path == folder.path && *hidden == folder.hidden;
        *there |= same;
        same
    }

    fn covers(&self, scope: &str, hidden: bool) -> bool {
        covers(self.top(), self.hidden.load(Ordering::Relaxed), scope, hidden)
    }

    /// Whether it's whole, and can be brought up to date from what the drive says has changed.
    fn followable(&self) -> bool {
        self.moment.get().is_some() && self.age().is_some()
    }

    fn age(&self) -> Option<Duration> {
        self.finished.lock().unwrap().map(|at| at.elapsed())
    }
}

/// Windows' own number for a folder; nought if there's none to be had.
fn number(dir: &str) -> u64 {
    crate::fileops::identity(std::path::Path::new(&format!("{dir}\\"))).map_or(0, |(_, id)| id)
}

/// Whether a list of what's below one folder has all there is below another.
fn covers(root: &str, with_hidden: bool, scope: &str, hidden: bool) -> bool {
    (with_hidden || !hidden) && (scope.eq_ignore_ascii_case(root) || below(scope, root))
}

/// Whether one folder is somewhere inside another.
fn below(dir: &str, scope: &str) -> bool {
    dir.len() > scope.len() && dir.as_bytes()[scope.len()] == b'\\' && dir.as_bytes()[..scope.len()].eq_ignore_ascii_case(scope.as_bytes())
}

/// The matches in a chunk that are in the folders below one.
fn scan(chunk: &Chunk, scope: &str, needle: &Needle, hidden: bool, found: &mut Vec<Found>, total: &mut usize, room: usize) {
    // Whether each folder is one to look in, worked out only once something in it matches.
    let mut wanted: Vec<Option<bool>> = vec![None; chunk.dirs.len()];
    let mut take = |i: usize, dir: usize| {
        let ok = *wanted[dir].get_or_insert_with(|| (hidden || !chunk.dirs[dir].hidden) && below(chunk.path(dir), scope));
        if ok && (hidden || chunk.meta[i].0 & IS_HIDDEN == 0) {
            *total += 1;
            if found.len() < room {
                found.push(chunk.found(i, dir));
            }
        }
    };
    // A plain word is looked for through all the names at once, by its rarest letter: far
    // quicker than going name by name, and most of the names have no match at all.
    let fast = needle.terms.iter().enumerate().find_map(|(i, t)| match t {
        Term::Plain { lower, ascii: true, rare } => Some((i, lower.as_bytes(), *rare)),
        _ => None,
    });
    let Some((which, word, rare)) = fast else {
        for dir in 0..chunk.dirs.len() {
            let end = chunk.dirs.get(dir + 1).map_or(chunk.meta.len(), |next| next.first as usize);
            for i in chunk.dirs[dir].first as usize..end {
                if needle.matches(chunk.name(i)) {
                    take(i, dir);
                }
            }
        }
        return;
    };
    let mut skip = 0;
    for at in memchr::memchr2_iter(word[rare], word[rare].to_ascii_uppercase(), &chunk.names) {
        if at < skip + rare {
            continue;
        }
        let start = at - rare;
        if start + word.len() > chunk.names.len() || !chunk.names[start..start + word.len()].eq_ignore_ascii_case(word) {
            continue;
        }
        let i = chunk.starts.partition_point(|&s| s as usize <= start) - 1;
        if needle.terms.len() == 1 || needle.matches_but(chunk.name(i), which) {
            take(i, chunk.dir_of(i));
        }
        // One match is enough for a name: on to the next.
        skip = chunk.starts[i + 1] as usize;
    }
}

/// Where matches are handed to the window.
#[derive(Clone)]
struct Out {
    slot: Arc<Mutex<Vec<Batch>>>,
    hwnd: isize,
    message: u32,
    latest: Arc<AtomicU64>,
}

impl Out {
    fn send(&self, batch: Batch) {
        self.slot.lock().unwrap().push(batch);
        unsafe {
            let _ = PostMessageW(Some(HWND(self.hwnd as *mut _)), self.message, WPARAM(0), LPARAM(0));
        }
    }

    fn current(&self, generation: u64) -> bool {
        self.latest.load(Ordering::Relaxed) == generation
    }
}

/// Answer one search: at once from an older list if there is one, then from the tree as it's
/// read now.
fn answer(index: Arc<Index>, older: bool, scope: String, needle: Needle, hidden: bool, generation: u64, out: Out) {
    let begun = Instant::now();
    // What there is to start from may have to be fetched off the disk first. Then, if there
    // are only a few folders to read again, that's done in no time: worth the wait, not to show
    // files that have just been moved or deleted and take them away again.
    let old = if older {
        let mut chunks = index.chunks.lock().unwrap();
        while index.earlier.lock().unwrap().is_none() && !chunks.1 && out.current(generation) {
            chunks = index.grew.wait_timeout(chunks, Duration::from_millis(100)).unwrap().0;
        }
        if index.patch.get().is_some() {
            chunks = index.grew.wait_timeout_while(chunks, Duration::from_millis(150), |c| !c.1).unwrap().0;
        }
        let done = chunks.1;
        drop(chunks);
        index.earlier.lock().unwrap().clone().flatten().filter(|_| !done)
    } else {
        None
    };
    if let Some(old) = old {
        let (mut found, mut total) = (Vec::new(), 0);
        let chunks = old.chunks.lock().unwrap().0.clone();
        for chunk in chunks.iter() {
            scan(chunk, &scope, &needle, hidden, &mut found, &mut total, CAP);
        }
        if !out.current(generation) {
            return;
        }
        if !found.is_empty() {
            out.send(Batch { generation, found, fresh: false, done: false, total, everything: false, unknown: false });
        }
    }
    let (mut at, mut found, mut total, mut sent) = (0, Vec::new(), 0, 0);
    let mut flushed = Instant::now();
    loop {
        let (part, done) = {
            let mut chunks = index.chunks.lock().unwrap();
            if chunks.0.len() == at && !chunks.1 {
                chunks = index.grew.wait_timeout(chunks, Duration::from_millis(40)).unwrap().0;
            }
            (chunks.0[at..].to_vec(), chunks.1)
        };
        at += part.len();
        for chunk in part.iter() {
            scan(chunk, &scope, &needle, hidden, &mut found, &mut total, CAP - sent);
        }
        if !out.current(generation) {
            return;
        }
        let over = done && part.is_empty();
        if over || (!found.is_empty() && flushed.elapsed() > Duration::from_millis(40)) || (done && !found.is_empty()) {
            sent += found.len();
            out.send(Batch { generation, found: std::mem::take(&mut found), fresh: true, done: over, total, everything: false, unknown: false });
            flushed = Instant::now();
        }
        if over {
            break;
        }
    }
    if util::tracing() {
        util::trace(&format!("search: {total} found in {:.1} ms", begun.elapsed().as_secs_f64() * 1000.0));
    }
}

// ---- Lists kept on disk ----

/// A folder with fewer files than this is read quickly enough not to need keeping.
const WORTH_KEEPING: usize = 20_000;
/// How many lists are kept.
const MOST_KEPT: usize = 3;
const MARK: &[u8; 16] = b"View file names1";

/// Where they're kept: with what can be made again, not with the settings, which may be copied
/// from one PC to another.
fn store_dir() -> PathBuf {
    if util::is_portable() {
        return util::settings_dir().join("search");
    }
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("View").join("search")
}

/// Writes or reads a list, adding up what goes by, so a file that isn't as it was written is
/// known for one.
struct Tally<T> {
    file: T,
    sum: u64,
}

impl<T> Tally<T> {
    fn add(&mut self, bytes: &[u8]) {
        let mut words = bytes.chunks_exact(8);
        let mut mix = |word: u64| self.sum = (self.sum ^ word).wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(29);
        for w in &mut words {
            mix(u64::from_le_bytes(w.try_into().unwrap()));
        }
        let mut last = [0u8; 8];
        last[..words.remainder().len()].copy_from_slice(words.remainder());
        mix(u64::from_le_bytes(last) ^ ((bytes.len() as u64) << 56));
    }
}

impl<T: std::io::Write> Tally<T> {
    fn put(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.add(bytes);
        self.file.write_all(bytes)
    }

    fn numbers(&mut self, numbers: &[u64]) -> std::io::Result<()> {
        self.put(&numbers.iter().flat_map(|n| n.to_le_bytes()).collect::<Vec<u8>>())
    }
}

impl<T: std::io::Read> Tally<T> {
    fn get(&mut self, len: usize) -> Option<Vec<u8>> {
        // Never more room than there's something to put in, whatever the file says.
        let mut bytes = Vec::with_capacity(len.min(1 << 20));
        std::io::Read::read_to_end(&mut std::io::Read::take(&mut self.file, len as u64), &mut bytes).ok()?;
        (bytes.len() == len).then(|| self.add(&bytes))?;
        Some(bytes)
    }

    fn read_numbers<const N: usize>(&mut self) -> Option<[u64; N]> {
        let bytes = self.get(N * 8)?;
        Some(std::array::from_fn(|i| u64::from_le_bytes(bytes[i * 8..i * 8 + 8].try_into().unwrap())))
    }
}

/// What a list on disk is of.
struct Saved {
    file: PathBuf,
    root: String,
    hidden: bool,
    moment: Moment,
    kept: u64,
    chunks: usize,
}

fn heading(file: PathBuf, from: &mut Tally<std::io::BufReader<std::fs::File>>) -> Option<Saved> {
    if from.get(16)? != MARK {
        return None;
    }
    let [volume, journal, next, kept, hidden, chunks, len] = from.read_numbers()?;
    let root = String::from_utf8(from.get(len.min(1 << 16) as usize)?).ok()?;
    Some(Saved { file, root, hidden: hidden != 0, moment: Moment { volume: volume as u32, journal, next: next as i64 }, kept, chunks: chunks as usize })
}

fn reader(file: &std::path::Path) -> Option<Tally<std::io::BufReader<std::fs::File>>> {
    Some(Tally { file: std::io::BufReader::with_capacity(1 << 18, std::fs::File::open(file).ok()?), sum: 0 })
}

/// The lists on disk.
fn saved(store: &std::path::Path) -> Vec<Saved> {
    let Ok(files) = std::fs::read_dir(store) else { return Vec::new() };
    files.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "names")).filter_map(|p| heading(p.clone(), &mut reader(&p)?)).collect()
}

/// Read a list off the disk; nothing if it isn't just as it was written.
fn load(file: &std::path::Path) -> Option<Index> {
    let begun = Instant::now();
    let mut from = reader(file)?;
    let about = heading(file.to_path_buf(), &mut from)?;
    let mut chunks = Vec::new();
    for _ in 0..about.chunks {
        let [names, files, paths, dirs] = from.read_numbers()?.map(|n: u64| n as usize);
        let u32s = |bytes: Vec<u8>| bytes.chunks_exact(4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).collect::<Vec<u32>>();
        let names = from.get(names)?;
        let starts = u32s(from.get(files.checked_add(1)?.checked_mul(4)?)?);
        let meta = u32s(from.get(files.checked_mul(8)?)?).chunks_exact(2).map(|m| (m[0], m[1])).collect();
        let paths = String::from_utf8(from.get(paths)?).ok()?;
        let dirs = from.get(dirs.checked_mul(20)?)?.chunks_exact(20).map(|d| {
            let at = |i: usize| u32::from_le_bytes(d[i..i + 4].try_into().unwrap());
            Dir { first: at(0), path: at(4), id: u64::from_le_bytes(d[8..16].try_into().unwrap()), by: 0, hidden: at(16) != 0 }
        }).collect();
        chunks.push(Arc::new(Chunk { names, starts, meta, paths, dirs }));
    }
    let sum = from.sum;
    if from.read_numbers()? != [sum] {
        return None;
    }
    let files = chunks.iter().map(|c| c.meta.len()).sum();
    if util::tracing() {
        util::trace(&format!("search: {files} names off the disk in {:.0} ms", begun.elapsed().as_secs_f64() * 1000.0));
    }
    Some(Index {
        root: about.root,
        wide: OnceLock::new(),
        hidden: AtomicBool::new(about.hidden),
        earlier: Mutex::new(Some(None)),
        patch: OnceLock::new(),
        moment: OnceLock::from(about.moment),
        store: None,
        kept: AtomicU64::new(about.kept),
        chunks: Mutex::new((chunks, true)),
        grew: Condvar::new(),
        queue: Mutex::default(),
        work: Condvar::new(),
        stop: AtomicBool::new(false),
        reading: AtomicUsize::new(0),
        files: AtomicUsize::new(files),
        started: begun,
        finished: Mutex::new(Some(Instant::now())),
    })
}

/// Whether lists are to be kept on disk. A tree that's still being read when that's turned off
/// would otherwise put its list back once it's done.
static KEEPING: AtomicBool = AtomicBool::new(true);

impl Index {
    /// Keep the list on disk, if it's a long one and the one there is getting old.
    fn keep(&self) {
        let (Some(store), Some(moment)) = (&self.store, self.moment.get()) else { return };
        if !KEEPING.load(Ordering::SeqCst) {
            return;
        }
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let recent = now.saturating_sub(self.kept.load(Ordering::Relaxed)) < 6 * 3600;
        if self.files.load(Ordering::Relaxed) < WORTH_KEEPING || (recent && self.patch.get().is_some_and(|p| p.redo.len() < 2000)) {
            return;
        }
        if self.write(store, *moment, now).is_ok() {
            self.kept.store(now, Ordering::Relaxed);
            tidy_store(store, self.top(), self.hidden.load(Ordering::Relaxed), now);
        }
        // Turned off while it was being written, after what there was had been taken away.
        if !KEEPING.load(Ordering::SeqCst) {
            Search::forget_kept();
        }
    }

    fn write(&self, store: &std::path::Path, moment: Moment, now: u64) -> std::io::Result<()> {
        use std::hash::{Hash, Hasher};
        std::fs::create_dir_all(store)?;
        let (root, hidden) = (self.top(), self.hidden.load(Ordering::Relaxed));
        let mut name = std::hash::DefaultHasher::new();
        (root.to_lowercase(), hidden).hash(&mut name);
        // Under a name of its own until it's whole: another window may be reading the last one.
        let (file, part) = (store.join(format!("{:016x}.names", name.finish())), store.join(format!("{:x}-{:x}.part", std::process::id(), name.finish())));
        let chunks = self.chunks.lock().unwrap().0.clone();
        let written = (|| {
            let mut to = Tally { file: std::io::BufWriter::with_capacity(1 << 18, std::fs::File::create(&part)?), sum: 0 };
            to.put(MARK)?;
            to.numbers(&[moment.volume as u64, moment.journal, moment.next as u64, now, hidden as u64, chunks.len() as u64, root.len() as u64])?;
            to.put(root.as_bytes())?;
            for c in &chunks {
                to.numbers(&[c.names.len() as u64, c.meta.len() as u64, c.paths.len() as u64, c.dirs.len() as u64])?;
                to.put(&c.names)?;
                to.put(&c.starts.iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<u8>>())?;
                to.put(&c.meta.iter().flat_map(|(a, b)| [a.to_le_bytes(), b.to_le_bytes()]).flatten().collect::<Vec<u8>>())?;
                to.put(c.paths.as_bytes())?;
                to.put(&c.dirs.iter().flat_map(|d| [d.first, d.path, d.id as u32, (d.id >> 32) as u32, d.hidden as u32]).flat_map(|n| n.to_le_bytes()).collect::<Vec<u8>>())?;
            }
            let sum = to.sum;
            to.numbers(&[sum])?;
            to.file.into_inner().map_err(|e| e.into_error())?;
            std::fs::rename(&part, &file)
        })();
        if written.is_err() {
            let _ = std::fs::remove_file(&part);
        }
        written
    }
}

/// Take away the lists a newer one has everything of, the oldest past a few, and anything left
/// half written by a View that was ended.
fn tidy_store(store: &std::path::Path, root: &str, hidden: bool, now: u64) {
    let mut lists = saved(store);
    lists.sort_by_key(|s| std::cmp::Reverse(s.kept));
    let mut left = 0;
    for s in lists {
        let newer_has_it = below(&s.root, root) && (hidden || !s.hidden);
        if newer_has_it || left == MOST_KEPT { _ = std::fs::remove_file(&s.file) } else { left += 1 }
    }
    for e in std::fs::read_dir(store).into_iter().flatten().flatten() {
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).is_some_and(|t| t.as_secs() + 3600 < now);
        if old && e.path().extension().is_some_and(|x| x == "part") {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

// ---- Everything ----

mod everything {
    use super::*;
    use windows::core::w;
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, SendMessageTimeoutW, SMTO_ABORTIFHUNG, WM_COPYDATA, WM_USER};

    #[repr(C)]
    struct CopyData {
        data: usize,
        len: u32,
        bytes: *const std::ffi::c_void,
    }

    const QUERY2: usize = 18;
    const FULL_PATH: u32 = 0x4;
    const SIZE: u32 = 0x10;
    const MODIFIED: u32 = 0x40;
    const ATTRIBUTES: u32 = 0x100;
    const WANTED: u32 = FULL_PATH | SIZE | MODIFIED | ATTRIBUTES;

    fn ask_it(window: HWND, what: usize, about: isize) -> usize {
        let mut answer = 0usize;
        unsafe { SendMessageTimeoutW(window, WM_USER, WPARAM(what), LPARAM(about), SMTO_ABORTIFHUNG, 200, Some(&mut answer)) };
        answer
    }

    /// What to have sent of each file: its path, and whichever of size, date and attributes
    /// Everything keeps. One it doesn't keep it would go to the disk for, file by file, before
    /// answering at all; View looks those up itself, after showing the first matches.
    pub fn kept(window: HWND) -> u32 {
        [(1, SIZE), (4, MODIFIED), (6, ATTRIBUTES)].into_iter().filter(|&(info, _)| ask_it(window, 411, info) != 0).fold(FULL_PATH, |all, (_, flag)| all | flag)
    }

    /// Everything's window for questions, if it's running with its list of files loaded.
    pub fn window() -> Option<HWND> {
        [w!("EVERYTHING_TASKBAR_NOTIFICATION"), w!("EVERYTHING_TASKBAR_NOTIFICATION_(1.5a)")].into_iter().filter_map(|class| unsafe { FindWindowW(class, PCWSTR::null()) }.ok()).find(|&window| ask_it(window, 401, 0) != 0)
    }

    /// Ask for what matches. The answer comes to `reply_to` as a WM_COPYDATA marked with `id`.
    pub fn ask(window: HWND, reply_to: HWND, id: u32, search: &str, most: u32, send: u32) -> bool {
        let mut query = Vec::new();
        // The window to answer, the mark, flags, how many to skip, how many to send, what to
        // send of each, and the order: by name, which costs Everything nothing.
        for n in [reply_to.0 as usize as u32, id, 0, 0, most, send, 1] {
            query.extend_from_slice(&n.to_le_bytes());
        }
        for unit in search.encode_utf16().chain(Some(0)) {
            query.extend_from_slice(&unit.to_le_bytes());
        }
        let data = CopyData { data: QUERY2, len: query.len() as u32, bytes: query.as_ptr() as *const _ };
        let mut taken = 0usize;
        let sent = unsafe { SendMessageTimeoutW(window, WM_COPYDATA, WPARAM(reply_to.0 as usize), LPARAM(&data as *const _ as isize), SMTO_ABORTIFHUNG, 300, Some(&mut taken)) };
        sent.0 != 0 && taken != 0
    }

    /// The bytes of a WM_COPYDATA, and what it's marked with.
    pub fn copied(lparam: LPARAM) -> Option<(usize, Vec<u8>)> {
        let data = unsafe { (lparam.0 as *const CopyData).as_ref() }?;
        if data.bytes.is_null() {
            return None;
        }
        Some((data.data, unsafe { std::slice::from_raw_parts(data.bytes as *const u8, data.len as usize) }.to_vec()))
    }

    /// Everything's answer: how many matched in all, and those it sent. A size, date or
    /// attributes it doesn't keep come back as all ones.
    pub fn parse(bytes: &[u8]) -> Option<(usize, Vec<(String, bool, u64, u64, u32)>)> {
        let u32_at = |at: usize| Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
        let u64_at = |at: usize| Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?));
        let (total, count, flags) = (u32_at(0)? as usize, u32_at(4)? as usize, u32_at(12)?);
        if flags & FULL_PATH == 0 || flags & !WANTED != 0 {
            return None;
        }
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let item = 20 + i * 8;
            let (kind, mut at) = (u32_at(item)?, u32_at(item + 4)? as usize);
            let len = u32_at(at)? as usize;
            at += 4;
            let units: Vec<u16> = bytes.get(at..at + len * 2)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            at += (len + 1) * 2;
            // In this order, each only if it was sent.
            let mut u64_if = |flag: u32| {
                if flags & flag == 0 {
                    return Some(u64::MAX);
                }
                at += 8;
                u64_at(at - 8)
            };
            let (size, modified) = (u64_if(SIZE)?, u64_if(MODIFIED)?);
            let attrs = if flags & ATTRIBUTES == 0 { u32::MAX } else { u32_at(at)? };
            out.push((String::from_utf16_lossy(&units), kind & 1 != 0, size, modified, attrs));
        }
        Some((total, out))
    }
}

/// Turn Everything's answer into matches: without the open folder's own files, which the window
/// lists itself, and with hidden ones marked, which Everything may not know.
fn settle(bytes: Vec<u8>, scope: String, show_hidden: bool, generation: u64, out: Out) {
    use windows::Win32::Storage::FileSystem::{GetFileAttributesExW, GetFileExInfoStandard, WIN32_FILE_ATTRIBUTE_DATA};
    let Some((total, items)) = everything::parse(&bytes) else {
        // Not an answer View can read: its own engine takes over.
        return out.send(Batch { generation, found: Vec::new(), fresh: true, done: true, total: 0, everything: true, unknown: true });
    };
    let stat = |path: &str| {
        let mut data = WIN32_FILE_ATTRIBUTE_DATA::default();
        unsafe { GetFileAttributesExW(PCWSTR(util::wide(path).as_ptr()), GetFileExInfoStandard, &mut data as *mut _ as *mut _) }.ok().map(|_| data)
    };
    // Whether a folder is hidden, or is inside one that is, up to the folder searched.
    fn hidden_dir(dir: &str, scope: &str, known: &mut HashMap<String, bool>, stat: &dyn Fn(&str) -> Option<windows::Win32::Storage::FileSystem::WIN32_FILE_ATTRIBUTE_DATA>) -> bool {
        if !below(dir, scope) {
            return false;
        }
        if let Some(&h) = known.get(dir) {
            return h;
        }
        let up = dir.rfind('\\').map_or("", |cut| &dir[..cut]);
        let h = hidden_dir(up, scope, known, stat) || stat(dir).is_some_and(|d| d.dwFileAttributes & 0x2 != 0);
        known.insert(dir.to_string(), h);
        h
    }
    let mut known = HashMap::new();
    let (mut found, mut skipped, mut sent) = (Vec::new(), 0, 0);
    for (path, dir, mut size, mut modified, mut attrs) in items {
        let Some(cut) = path.rfind('\\') else { continue };
        let (parent, name) = (&path[..cut], &path[cut + 1..]);
        if !below(parent, &scope) {
            skipped += 1;
            continue;
        }
        if sent + found.len() >= CAP {
            continue;
        }
        if (size == u64::MAX && !dir) || modified == u64::MAX || (attrs == u32::MAX && !show_hidden) {
            if let Some(d) = stat(&path) {
                size = ((d.nFileSizeHigh as u64) << 32) | d.nFileSizeLow as u64;
                modified = ((d.ftLastWriteTime.dwHighDateTime as u64) << 32) | d.ftLastWriteTime.dwLowDateTime as u64;
                attrs = d.dwFileAttributes;
            }
        }
        // With hidden files showing there's no call to work out which they are.
        let hidden = !show_hidden && ((attrs != u32::MAX && attrs & 0x2 != 0) || hidden_dir(parent, &scope, &mut known, &stat));
        found.push(Found { name: name.to_string(), dir, size: if dir || size == u64::MAX { 0 } else { size }, modified: if modified == u64::MAX { 0 } else { modified }, hidden, path: PathBuf::from(path) });
        if !out.current(generation) {
            return;
        }
        // Looking each file up for what Everything didn't say takes a moment over thousands of
        // them: the first screenful goes on ahead.
        if found.len() >= if sent == 0 { 200 } else { 1000 } {
            sent += found.len();
            out.send(Batch { generation, found: std::mem::take(&mut found), fresh: true, done: false, total: total.saturating_sub(skipped), everything: true, unknown: false });
        }
    }
    out.send(Batch { generation, found, fresh: true, done: true, total: total.saturating_sub(skipped), everything: true, unknown: false });
}

// ---- The window's side ----

pub struct Search {
    out: Out,
    index: Option<Arc<Index>>,
    /// The question Everything has been asked: its mark, the search it's for, where, and
    /// whether it's the second question, of whether it knows the folder at all.
    asked: Option<(u32, u64, String, bool)>,
    /// When the list was last put to use, to let go of it when it's been a while.
    used: Instant,
    /// Whether the search on is for hidden files too.
    hidden: bool,
    /// Everything's second question, waiting to be put.
    due: Option<(u32, u64, String)>,
    /// Something in the folders is known to have changed since the list was read.
    outdated: bool,
    /// Where lists are kept between searches, unless they're not to be.
    store: Option<PathBuf>,
}

/// A folder's path without a backslash on the end, as the lists of folders have them.
fn tidy(dir: &std::path::Path) -> String {
    dir.to_string_lossy().trim_end_matches('\\').to_string()
}

impl Search {
    pub fn new(hwnd: HWND, message: u32) -> Search {
        Search { out: Out { slot: Arc::default(), hwnd: hwnd.0 as isize, message, latest: Arc::default() }, index: None, asked: None, used: Instant::now(), hidden: false, due: None, outdated: false, store: None }
    }

    /// Whether to keep lists on disk, for the first search next time.
    pub fn remember(&mut self, on: bool) {
        KEEPING.store(on, Ordering::SeqCst);
        self.store = on.then(store_dir);
    }

    /// Take away the lists that are on disk.
    pub fn forget_kept() {
        let _ = std::fs::remove_dir_all(store_dir());
    }

    /// Look for what's typed in the folders below one. `again` is a search started afresh, not
    /// another letter of the last: the tree is read again for it. Returns the search's number,
    /// which its batches carry.
    pub fn start(&mut self, scope: &std::path::Path, text: &str, hidden: bool, again: bool, ask_everything: bool) -> u64 {
        let generation = self.out.latest.fetch_add(1, Ordering::Relaxed) + 1;
        let scope = tidy(scope);
        self.asked = None;
        self.due = None;
        self.used = Instant::now();
        self.hidden = hidden;
        if ask_everything && !scope.starts_with("\\\\") {
            if let Some(window) = everything::window() {
                // In Everything's own words: a path in quotes for where, then what was typed.
                let id = 0x5600_0000 | (generation as u32 & 0xFF_FFFF);
                if everything::ask(window, HWND(self.out.hwnd as *mut _), id, &format!("\"{scope}\\\" {}", for_everything(text)), CAP as u32 + 1000, everything::kept(window)) {
                    self.asked = Some((id, generation, scope, false));
                    return generation;
                }
            }
        }
        let had = self.index.clone().filter(|i| i.covers(&scope, hidden));
        let outdated = std::mem::take(&mut self.outdated);
        // A list read moments ago is as good as new; an older one answers at once while it's
        // brought up to date.
        let (index, older) = match had {
            Some(index) if !outdated && (!again || index.age().is_none_or(|age| age < Duration::from_secs(3))) => (index, false),
            had => {
                if let Some(index) = &self.index {
                    index.stop.store(true, Ordering::Relaxed);
                    index.work.notify_all();
                }
                let store = self.store.clone().filter(|_| !scope.starts_with("\\\\"));
                let from = match (had.filter(|i| i.age().is_some()), &store) {
                    (Some(held), _) => From::Held(held),
                    (None, Some(store)) => saved(store).into_iter().filter(|s| covers(&s.root, s.hidden, &scope, hidden)).max_by_key(|s| s.root.len()).map_or(From::Nothing, |s| From::Saved(s.file)),
                    _ => From::Nothing,
                };
                (Index::start(&scope, hidden, from, store), true)
            }
        };
        self.index = Some(index.clone());
        let (needle, out) = (Needle::new(text), self.out.clone());
        let _ = std::thread::Builder::new().name("find".into()).spawn(move || answer(index, older, scope, needle, hidden, generation, out));
        generation
    }

    /// Stop looking; what's been read is kept for the next search.
    pub fn cancel(&mut self) {
        self.out.latest.fetch_add(1, Ordering::Relaxed);
        self.asked = None;
        self.due = None;
        self.out.slot.lock().unwrap().clear();
    }

    /// Let go of what's been read: the window has gone somewhere else, or hasn't searched in a
    /// while.
    pub fn forget(&mut self) {
        if let Some(index) = self.index.take() {
            index.stop.store(true, Ordering::Relaxed);
            index.work.notify_all();
        }
    }

    /// Files are known to have been moved, renamed or deleted: the next search goes by the
    /// folders as they are now.
    pub fn outdate(&mut self) {
        if self.index.as_ref().is_some_and(|i| i.followable()) { self.outdated = true } else { self.forget() }
    }

    /// Whether a list is being held that hasn't been used for this long.
    pub fn idle(&self, long: Duration) -> bool {
        self.index.is_some() && self.used.elapsed() > long
    }

    pub fn holding(&self) -> bool {
        self.index.is_some()
    }

    /// A WM_COPYDATA came in: take it if it's Everything's answer to the search that's on.
    pub fn copied(&mut self, lparam: LPARAM) -> bool {
        let Some((mark, bytes)) = everything::copied(lparam) else { return false };
        let Some((id, generation, scope, second)) = self.asked.take_if(|(id, ..)| *id as usize == mark) else { return mark & 0xFE00_0000 == 0x5600_0000 };
        let none = bytes.get(..4).is_none_or(|n| n == [0; 4]);
        let nothing = |unknown: bool| Batch { generation, found: Vec::new(), fresh: true, done: true, total: 0, everything: true, unknown };
        if second {
            self.out.send(nothing(none));
        } else if none {
            // Nothing matched. Either there's nothing to find, or Everything doesn't keep track
            // of this folder: asking for anything at all in it tells which.
            // Not from in here, though: Everything is still waiting on this answer being taken.
            self.due = Some((id | 0x0100_0000, generation, scope));
            unsafe {
                let _ = PostMessageW(Some(HWND(self.out.hwnd as *mut _)), self.out.message, WPARAM(0), LPARAM(0));
            }
        } else {
            let (out, show_hidden) = (self.out.clone(), self.hidden);
            let _ = std::thread::Builder::new().name("find".into()).spawn(move || settle(bytes, scope, show_hidden, generation, out));
        }
        true
    }

    /// What's been found since last asked. Also where Everything's second question is put.
    pub fn take(&mut self) -> Vec<Batch> {
        if let Some((probe, generation, scope)) = self.due.take().filter(|due| self.out.current(due.1)) {
            match everything::window() {
                Some(window) if everything::ask(window, HWND(self.out.hwnd as *mut _), probe, &format!("\"{scope}\\\""), 1, 0x4) => self.asked = Some((probe, generation, scope, true)),
                _ => self.out.send(Batch { generation, found: Vec::new(), fresh: true, done: true, total: 0, everything: true, unknown: true }),
            }
        }
        std::mem::take(&mut *self.out.slot.lock().unwrap())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_must_all_be_in_the_name() {
        let n = Needle::new("Hol 2024");
        assert!(n.matches("holiday-2024.jpg"));
        assert!(n.matches("2024 HOLIDAY.JPG"));
        assert!(!n.matches("holiday-2023.jpg"));
        assert!(Needle::new("  ").is_empty());
        assert!(Needle::new("é").matches("CAFÉ.txt"));
    }

    #[test]
    fn stars_match_the_whole_name() {
        assert!(Needle::new("*.PNG").matches("shot.png"));
        assert!(!Needle::new("*.png").matches("shot.png.bak"));
        assert!(Needle::new("sh?t*").matches("Shot.png"));
        assert!(Needle::new("*").matches(""));
        assert!(Needle::new("kind:image").matches("Shot.PNG"));
        assert!(Needle::new("kind:videos hol").matches("holiday.mp4"));
        assert!(!Needle::new("kind:image").matches("notes.txt"));
        assert!(!Needle::new("kind:image").matches(".png"));
        assert!(Needle::new("kind:nothing").matches("a kind:nothing b"));
        assert_eq!(for_everything("kind:model bracket"), "ext:stl;step;stp;3mf;obj;gltf;glb;fbx;ply;iges;igs;dae bracket");
    }

    #[test]
    fn a_tree_is_read_and_searched() {
        let root = std::env::temp_dir().join(format!("view-search-{}", std::process::id()));
        let deep = root.join("one").join("two");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(root.join("top-needle.txt"), b"x").unwrap();
        std::fs::write(root.join("one").join("A Needle here.txt"), b"xyz").unwrap();
        std::fs::write(deep.join("needless.md"), b"").unwrap();
        std::fs::write(deep.join("other.md"), b"").unwrap();
        std::fs::write(deep.join("needle-sized.bin"), vec![7u8; 4321]).unwrap();
        let scope = tidy(&root);
        let index = Index::start(&scope, false, From::Nothing, None);
        let chunks = loop {
            let chunks = index.chunks.lock().unwrap();
            if chunks.1 {
                break chunks.0.clone();
            }
            drop(index.grew.wait_timeout(chunks, Duration::from_millis(20)).unwrap());
        };
        let search = |text: &str, scope: &str| {
            let (mut found, mut total) = (Vec::new(), 0);
            for chunk in chunks.iter() {
                scan(chunk, scope, &Needle::new(text), false, &mut found, &mut total, CAP);
            }
            let mut names: Vec<String> = found.iter().map(|f| f.name.clone()).collect();
            names.sort();
            (names, total)
        };
        // The folder's own files aren't among them: the window lists those itself.
        assert_eq!(search("NEEDLE", &scope), (vec!["A Needle here.txt".to_string(), "needle-sized.bin".to_string(), "needless.md".to_string()], 3));
        let mut sized = Vec::new();
        chunks.iter().for_each(|c| scan(c, &scope, &Needle::new("sized"), false, &mut sized, &mut 0, CAP));
        assert_eq!((sized[0].size, sized[0].path.clone(), sized[0].dir), (4321, deep.join("needle-sized.bin"), false));
        assert!(sized[0].modified > SINCE_1601);
        assert_eq!(search("needle txt", &scope).0, vec!["A Needle here.txt".to_string()]);
        assert_eq!(search("*.md", &tidy(&root.join("one"))).1, 2);
        assert_eq!(search("two", &scope).0, vec!["two".to_string()]);
        assert!(index.covers(&tidy(&deep), false) && !index.covers(&scope, true));
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Everything in a list once it's whole: where, whether a folder, how big, when changed and
    /// whether hidden. Not when a folder changed: Windows writes that in the folder above in its
    /// own time, and two lists read a moment apart needn't agree on it.
    fn listed(index: &Index) -> Vec<(PathBuf, bool, u64, u64, bool)> {
        let mut chunks = index.chunks.lock().unwrap();
        while !chunks.1 {
            chunks = index.grew.wait(chunks).unwrap();
        }
        let mut all: Vec<_> = chunks.0.iter().flat_map(|c| (0..c.meta.len()).map(move |i| c.found(i, c.dir_of(i)))).map(|f| (f.path, f.dir, f.size, if f.dir { 0 } else { f.modified }, f.hidden)).collect();
        all.sort();
        all
    }

    fn hide(path: &std::path::Path, on: bool) {
        use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL, SetFileAttributesW};
        let _ = unsafe { SetFileAttributesW(PCWSTR(util::wide_path(path).as_ptr()), if on { FILE_ATTRIBUTE_HIDDEN } else { FILE_ATTRIBUTE_NORMAL }) };
    }

    /// Whatever is done to a tree, a list brought up to date from what the drive says has
    /// changed is the same as one read afresh, and only a few folders are read for it.
    #[test]
    fn a_list_caught_up_is_the_same_as_one_read_afresh() {
        let root = std::env::temp_dir().join(format!("view-follow-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for i in 0..150 {
            let d = root.join(format!("a{}", i % 5)).join(format!("b{}", i % 25)).join(format!("c{i}"));
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("file.txt"), "x").unwrap();
        }
        let scope = tidy(&root);
        if journal::now(&scope).is_none() {
            // Not a drive that keeps a list of changes.
            return std::fs::remove_dir_all(&root).unwrap();
        }
        // The same changes each time, unless others are asked for.
        let mut seed = std::env::var("VIEW_SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(0x2545_F491_4F6C_DD1Du64);
        let mut pick = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let rounds = std::env::var("VIEW_ROUNDS").ok().and_then(|s| s.parse().ok()).unwrap_or(40);
        for with_hidden in [true, false] {
            let mut index = Index::start(&scope, with_hidden, From::Nothing, None);
            listed(&index);
            for round in 0..rounds {
                let mut dirs = vec![root.clone()];
                let mut at = 0;
                while at < dirs.len() {
                    let below: Vec<_> = std::fs::read_dir(&dirs[at]).unwrap().flatten().filter(|e| e.path().is_dir()).map(|e| e.path()).collect();
                    dirs.extend(below);
                    at += 1;
                }
                for n in 0..1 + pick(12) {
                    let (one, other) = (dirs[pick(dirs.len())].clone(), dirs[pick(dirs.len())].clone());
                    // Some of these can't be done, a folder being gone already or put inside
                    // itself: then it's a round with less in it.
                    let _ = match pick(9) {
                        0 => std::fs::write(one.join(format!("new{round}-{n}")), vec![1u8; n * 100]),
                        1 => std::fs::write(one.join("file.txt"), vec![2u8; round + n]),
                        2 => std::fs::remove_file(one.join("file.txt")),
                        3 => std::fs::create_dir_all(one.join(format!("d{round}-{n}")).join("e")).and_then(|_| std::fs::write(one.join(format!("d{round}-{n}")).join("e").join("deep"), "")),
                        4 if one != root => std::fs::rename(&one, other.join(format!("m{round}-{n}"))),
                        5 if one != root => std::fs::rename(&one, one.with_file_name(format!("R{round}-{n}"))),
                        // Gone, and another in its place under the same name.
                        6 if one != root && pick(3) == 0 => std::fs::remove_dir_all(&one).and_then(|_| std::fs::create_dir(&one)).and_then(|_| std::fs::write(one.join("again"), "z")),
                        // Two folders change places.
                        7 if one != root && other != root => std::fs::rename(&one, root.join("tmp")).and_then(|_| std::fs::rename(&other, &one)).and_then(|_| std::fs::rename(root.join("tmp"), &other)),
                        _ if one != root => Ok(hide(&one, pick(3) != 0)),
                        _ => Ok(()),
                    };
                }
                let caught = Index::start(&scope, with_hidden, From::Held(index), None);
                let ours = listed(&caught);
                assert!(caught.patch.get().is_some(), "round {round}: read from scratch");
                let fresh = listed(&Index::start(&scope, with_hidden, From::Nothing, None));
                let (missing, extra): (Vec<_>, Vec<_>) = (fresh.iter().filter(|f| !ours.contains(f)).collect(), ours.iter().filter(|f| !fresh.contains(f)).collect());
                assert!(ours == fresh, "round {round}, hidden {with_hidden}: missing {missing:?}, extra {extra:?}");
                index = caught;
            }
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_list_comes_back_off_the_disk_as_it_was_or_not_at_all() {
        let root = std::env::temp_dir().join(format!("view-kept-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (tree, store) = (root.join("tree"), root.join("store"));
        for i in 0..40 {
            std::fs::create_dir_all(tree.join(format!("Größe {i}")).join("empty")).unwrap();
            std::fs::write(tree.join(format!("Größe {i}")).join("ünï.txt"), vec![0u8; i]).unwrap();
        }
        let scope = tidy(&tree);
        let index = Index::start(&scope, true, From::Nothing, None);
        let was = listed(&index);
        let moment = Moment { volume: 7, journal: u64::MAX, next: 12345 };
        index.write(&store, moment, 99).unwrap();
        let lists = saved(&store);
        assert_eq!((lists.len(), lists[0].root.as_str(), lists[0].hidden, lists[0].moment, lists[0].kept), (1, scope.as_str(), true, moment, 99));
        let file = lists[0].file.clone();
        let back = load(&file).unwrap();
        assert!(listed(&back) == was);
        assert!(back.covers(&format!("{scope}\\x"), false) && !back.covers(&tidy(&root), false));
        // That moment was never on this drive, so it's read from the start, and right all the same.
        std::fs::write(tree.join("later"), "").unwrap();
        let anew = Index::start(&scope, true, From::Saved(file.clone()), None);
        assert_eq!(listed(&anew).len(), was.len() + 1);
        assert!(anew.patch.get().is_none());
        // Cut short, or with any one byte of it changed, it's not taken.
        let whole = std::fs::read(&file).unwrap();
        for at in (0..whole.len()).step_by(97) {
            let mut bad = whole.clone();
            bad[at] ^= 0x10;
            std::fs::write(&file, &bad).unwrap();
            assert!(load(&file).is_none(), "byte {at}");
            std::fs::write(&file, &whole[..at]).unwrap();
            assert!(load(&file).is_none(), "cut at {at}");
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Timing, on a real tree: `VIEW_TREE=C:\\Users\\me cargo test --release -- --ignored --nocapture search_speed`.
    #[test]
    #[ignore]
    fn search_speed() {
        let scope = std::env::var("VIEW_TREE").unwrap().trim_end_matches('\\').to_string();
        let store = std::env::temp_dir().join(format!("view-speed-{}", std::process::id()));
        let took = |what: &str, make: &dyn Fn() -> Arc<Index>| {
            let t = Instant::now();
            let index = make();
            let mut chunks = index.chunks.lock().unwrap();
            while !chunks.1 {
                chunks = index.grew.wait(chunks).unwrap();
            }
            drop(chunks);
            println!("{what}: {:.0} ms, {} files, {} folders read again", t.elapsed().as_secs_f64() * 1000.0, index.files.load(Ordering::Relaxed), index.patch.get().map_or(0, |p| p.redo.len()));
            index
        };
        took("read", &|| Index::start(&scope, false, From::Nothing, None));
        let index = took("read again", &|| Index::start(&scope, false, From::Nothing, None));
        let t = Instant::now();
        index.write(&store, *index.moment.get().unwrap(), 1).unwrap();
        let file = saved(&store)[0].file.clone();
        println!("written: {:.0} ms, {} MB", t.elapsed().as_secs_f64() * 1000.0, std::fs::metadata(&file).unwrap().len() >> 20);
        for _ in 0..3 {
            took("caught up", &|| Index::start(&scope, false, From::Held(index.clone()), None));
        }
        let caught = took("caught up off the disk", &|| Index::start(&scope, false, From::Saved(file.clone()), None));
        let fresh = took("read to compare", &|| Index::start(&scope, false, From::Nothing, None));
        let (a, b) = (listed(&caught), listed(&fresh));
        let (a, b): (HashSet<_>, HashSet<_>) = (a.into_iter().map(|f| f.0).collect(), b.into_iter().map(|f| f.0).collect());
        println!("only in one: {:?}", a.symmetric_difference(&b).take(20).collect::<Vec<_>>());
        std::fs::remove_dir_all(&store).unwrap();
    }
}
