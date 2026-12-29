//! Thumbnails for the filmstrip and the grid, made off the window's thread. View decodes a
//! small copy of an ordinary photo itself, which takes a few milliseconds where Windows takes
//! fifty or more to make one, and no longer than Windows does to look up one it has. For
//! everything else, and on a slow disk, Windows' own thumbnails come first; where it has none (a
//! format without a thumbnail handler), View decodes the file all the same; failing both, the
//! file type's icon. Only what's asked for is made, nearest first, and the least recently drawn
//! are let go past a memory budget.

use crate::gfx::{Gpu, Texture};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime};
use view_core::picture::Bitmap;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

/// Posted when thumbnails are ready to upload.
pub const WM_THUMB: u32 = WM_APP + 9;
/// The longest side of a thumbnail, in pixels.
pub const SIZE: u32 = 320;
/// How much GPU memory thumbnails may take.
const BUDGET: usize = 160 << 20;
/// How much the viewer keeps while its grid is closed: a screenful or so, for the filmstrip and
/// for opening the grid again.
const RESTING: usize = 40 << 20;
const THREADS: usize = 2;

/// How many threads make a whole window's worth of thumbnails: half the processor's.
pub fn grid_threads() -> usize {
    std::thread::available_parallelism().map_or(2, |n| n.get() / 2).clamp(2, 6)
}

enum Slot {
    Ready { texture: Texture, used: u64, born: std::time::Instant },
    Failed,
}

#[derive(Default)]
struct Shared {
    /// What to make next, most wanted first.
    queue: Mutex<Vec<PathBuf>>,
    wake: Condvar,
    /// Being made now, each with a number of its own: one that's no longer here when it's
    /// finished was made from a file that has changed since. Where more than one lock is held,
    /// they're taken in this order: queue, done, busy.
    busy: Mutex<HashMap<PathBuf, u64>>,
    count: AtomicU64,
    done: Mutex<Vec<(PathBuf, Option<Bitmap>)>>,
    hwnd: AtomicIsize,
    stop: AtomicBool,
}

/// A file's size, and when it was last changed.
type Stamp = (u64, Option<SystemTime>);

/// How long a file is left alone after it was last changed before its thumbnail is made again:
/// one that's still being written, such as a download, changes several times a second.
pub const SETTLE: Duration = Duration::from_secs(2);

/// Whether two are of the same version of a file. A search keeps only whole seconds.
fn same(a: Stamp, b: Stamp) -> bool {
    let whole = |t: SystemTime| t.duration_since(SystemTime::UNIX_EPOCH).ok().map(|d| (d.as_secs(), d.subsec_nanos() == 0));
    let dates = || match (whole(a.1?)?, whole(b.1?)?) {
        ((a, a_whole), (b, b_whole)) => Some(a == b && (a_whole || b_whole)),
    };
    a == b || (a.0 == b.0 && dates().unwrap_or(false))
}

pub struct Thumbs {
    shared: Arc<Shared>,
    slots: HashMap<PathBuf, Slot>,
    /// Each file's size and date when its thumbnail was asked for, where they're known.
    stamps: HashMap<PathBuf, Stamp>,
    /// Those whose file has changed since: the old one is shown until the new one's made.
    renew: HashSet<PathBuf>,
    clock: u64,
    bytes: usize,
    /// How many threads there are, and how many there may be: they're started when there's
    /// something to make.
    running: usize,
    threads: usize,
    /// The most bytes to keep, for now.
    most: usize,
    /// The clock when drawing last began: anything used since is in sight, and isn't let go of.
    drawn_from: u64,
}

impl Drop for Thumbs {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.shared.wake.notify_all();
    }
}

impl Thumbs {
    pub fn new() -> Thumbs {
        let mut thumbs = Thumbs::with_threads(THREADS);
        thumbs.most = RESTING;
        thumbs
    }

    /// With more hands than usual, for a grid that fills a whole window.
    pub fn with_threads(threads: usize) -> Thumbs {
        Thumbs { shared: Arc::new(Shared::default()), slots: HashMap::new(), stamps: HashMap::new(), renew: HashSet::new(), clock: 0, bytes: 0, running: 0, threads, most: BUDGET, drawn_from: 0 }
    }

    /// A grid that fills the window has opened: have the hands and the room it wants.
    pub fn open_up(&mut self) {
        self.most = BUDGET;
        self.threads = self.threads.max(grid_threads());
    }

    /// How many thumbnails to have ready past the ones in sight, where a grid shows `visible` of
    /// them and would like `ahead`: no more than there's room to keep. Past that, each one made
    /// would push out another that's then asked for again, for as long as the grid is open.
    pub fn room_ahead(visible: usize, ahead: usize) -> usize {
        ahead.min((BUDGET * 3 / 4 / (SIZE as usize * SIZE as usize * 4)).saturating_sub(visible))
    }

    /// Ask for these files' thumbnails, most wanted first. Anything asked for before and not
    /// started yet is dropped in favour of this list.
    pub fn want<'a>(&mut self, hwnd: HWND, paths: impl Iterator<Item = &'a Path>) {
        self.shared.hwnd.store(hwnd.0 as isize, Ordering::Relaxed);
        self.drawn_from = self.clock;
        {
            let mut queue = self.shared.queue.lock().unwrap();
            let done = self.shared.done.lock().unwrap();
            let busy = self.shared.busy.lock().unwrap();
            // Not one that's made, being made, or finished and not picked up yet.
            let list: Vec<PathBuf> = paths.filter(|p| (!self.slots.contains_key(*p) || self.renew.contains(*p)) && !busy.contains_key(*p) && !done.iter().any(|(d, _)| d == *p)).map(Path::to_path_buf).collect();
            if list.is_empty() && queue.is_empty() {
                return;
            }
            // Those scrolled past before they were made leave nothing behind but their stamps.
            if self.stamps.len() > self.slots.len() + 2000 {
                self.stamps.retain(|p, _| self.slots.contains_key(p) || busy.contains_key(p) || done.iter().any(|(d, _)| d == p) || list.contains(p));
            }
            *queue = list;
        }
        self.shared.wake.notify_all();
        while self.running < self.threads {
            let shared = self.shared.clone();
            let _ = std::thread::Builder::new().name(format!("thumbs{}", self.running)).spawn(move || work(shared));
            self.running += 1;
        }
    }

    /// How big a file is and when it was last changed, as the list that's about to ask for its
    /// thumbnail has it: one made when they were something else is made again, once the file
    /// has been left alone for a while. True if that's still to come.
    pub fn stamp(&mut self, path: &Path, stamp: Stamp) -> bool {
        match self.stamps.get(path) {
            Some(&had) if same(had, stamp) => return false,
            // A date yet to come is only a clock that's wrong: there's no waiting for it.
            Some(_) if stamp.1.is_some_and(|t| t.elapsed().is_ok_and(|e| e < SETTLE)) => return true,
            Some(_) => {
                self.shared.forget(path);
                if self.slots.contains_key(path) {
                    self.renew.insert(path.to_path_buf());
                }
            }
            None => {}
        }
        self.stamps.insert(path.to_path_buf(), stamp);
        false
    }

    /// A file's thumbnail, if it's been made. Marks it as just used.
    pub fn get(&mut self, path: &Path) -> Option<&Texture> {
        self.clock += 1;
        match self.slots.get_mut(path) {
            Some(Slot::Ready { texture, used, .. }) => {
                *used = self.clock;
                Some(texture)
            }
            _ => None,
        }
    }

    /// A file's thumbnail and how many seconds ago it arrived, for fading it in.
    pub fn get_aged(&mut self, path: &Path) -> Option<(&Texture, f32)> {
        self.clock += 1;
        match self.slots.get_mut(path) {
            Some(Slot::Ready { texture, used, born }) => {
                *used = self.clock;
                Some((texture, born.elapsed().as_secs_f32()))
            }
            _ => None,
        }
    }

    /// Whether View gave up on a file's thumbnail.
    pub fn failed(&self, path: &Path) -> bool {
        matches!(self.slots.get(path), Some(Slot::Failed))
    }

    /// Put finished thumbnails on the GPU. True if any arrived.
    pub fn take(&mut self, gpu: Option<&Gpu>) -> bool {
        let done = std::mem::take(&mut *self.shared.done.lock().unwrap());
        let any = !done.is_empty();
        for (path, bitmap) in done {
            let texture = bitmap.as_ref().and_then(|b| gpu.and_then(|g| g.upload(b)));
            self.clock += 1;
            self.renew.remove(&path);
            // One in place of another is just there: it doesn't fade in again.
            let born = match self.slots.get(&path) {
                Some(Slot::Ready { born, .. }) => *born,
                _ => std::time::Instant::now(),
            };
            let slot = match texture {
                Some(texture) => {
                    self.bytes += texture.width as usize * texture.height as usize * 4;
                    Slot::Ready { texture, used: self.clock, born }
                }
                None => Slot::Failed,
            };
            if let Some(Slot::Ready { texture, .. }) = self.slots.insert(path, slot) {
                self.bytes -= texture.width as usize * texture.height as usize * 4;
            }
        }
        self.trim();
        any
    }

    /// The grid has closed: stop making what it asked for, and let go of most of what it had.
    pub fn settle(&mut self) {
        self.shared.queue.lock().unwrap().clear();
        self.most = RESTING;
        self.drawn_from = self.clock;
        self.trim();
    }

    /// Past the most to keep, let go of the least recently drawn, but of nothing in sight.
    fn trim(&mut self) {
        if self.bytes <= self.most {
            return;
        }
        let mut ready: Vec<(u64, PathBuf, usize)> = self
            .slots
            .iter()
            .filter_map(|(p, s)| match s {
                Slot::Ready { texture, used, .. } => Some((*used, p.clone(), texture.width as usize * texture.height as usize * 4)),
                Slot::Failed => None,
            })
            .collect();
        ready.sort_by_key(|r| r.0);
        for (used, path, size) in ready {
            if self.bytes <= self.most * 3 / 4 || used > self.drawn_from {
                break;
            }
            self.slots.remove(&path);
            self.stamps.remove(&path);
            self.renew.remove(&path);
            self.bytes -= size;
        }
    }

    /// Forget a file's thumbnail, and one being made or on its way: it changed, or went.
    pub fn forget(&mut self, path: &Path) {
        self.shared.forget(path);
        self.stamps.remove(path);
        self.renew.remove(path);
        if let Some(Slot::Ready { texture, .. }) = self.slots.remove(path) {
            self.bytes -= texture.width as usize * texture.height as usize * 4;
        }
    }

    /// The GPU was replaced: everything has to be made again.
    pub fn reset(&mut self) {
        self.slots.clear();
        self.stamps.clear();
        self.renew.clear();
        self.bytes = 0;
    }
}

impl Shared {
    /// Start on a file's thumbnail: its number, or nothing if it's being made already.
    fn begin(&self, path: &Path) -> Option<u64> {
        let mut busy = self.busy.lock().unwrap();
        if busy.contains_key(path) {
            return None;
        }
        let number = self.count.fetch_add(1, Ordering::Relaxed);
        busy.insert(path.to_path_buf(), number);
        Some(number)
    }

    /// Hand over a finished one, unless its file was forgotten while it was being made.
    fn finish(&self, path: PathBuf, number: u64, bitmap: Option<Bitmap>) {
        let mut done = self.done.lock().unwrap();
        let mut busy = self.busy.lock().unwrap();
        if busy.get(&path) == Some(&number) {
            busy.remove(&path);
            done.push((path, bitmap));
        }
    }

    fn forget(&self, path: &Path) {
        let mut done = self.done.lock().unwrap();
        self.busy.lock().unwrap().remove(path);
        done.retain(|(p, _)| p != path);
    }
}

fn work(shared: Arc<Shared>) {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
    }
    let wic = crate::wic::Wic::new();
    loop {
        let (path, number) = {
            let mut queue = shared.queue.lock().unwrap();
            loop {
                if shared.stop.load(Ordering::Relaxed) {
                    return;
                }
                if !queue.is_empty() {
                    let path = queue.remove(0);
                    // Before the queue is let go of, so that it's always in one or the other.
                    match shared.begin(&path) {
                        Some(number) => break (path, number),
                        None => continue,
                    }
                }
                queue = shared.wake.wait(queue).unwrap();
            }
        };
        let started = std::time::Instant::now();
        let bitmap = make(wic.as_ref(), &path);
        if crate::util::tracing() {
            crate::util::trace(&format!("thumbnail: {} in {:.1} ms", path.display(), started.elapsed().as_secs_f64() * 1000.0));
        }
        shared.finish(path, number, bitmap);
        let hwnd = shared.hwnd.load(Ordering::Relaxed);
        unsafe {
            let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_THUMB, WPARAM(0), LPARAM(0));
        }
    }
}

/// The biggest file of this one's kind that View makes a thumbnail of quicker than Windows:
/// the common still formats, up to a size that decodes in a moment. A JPEG is decoded small from the start,
/// so a much bigger one is still quick.
fn quick_size(path: &Path) -> Option<u64> {
    match path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).as_deref() {
        Some("jpg" | "jpeg" | "jfif") => Some(16 << 20),
        Some("png" | "bmp") => Some(4 << 20),
        // A phone's photo has a small copy inside, and is quick to decode small without one.
        // Windows needs a codec from its Store for these, and takes longer with it.
        Some("heic" | "heif") => Some(16 << 20),
        _ => None,
    }
}

/// Whether View makes this one's thumbnail before asking Windows: one that's quick, and on
/// this PC. Not from a hard disk, a card or a stick, where reading the whole photo is the slow
/// part: Windows keeps the thumbnails it makes, and reads it once.
fn quicker_here(path: &Path) -> bool {
    let Some(most) = quick_size(path) else { return false };
    crate::fileops::at_hand(path).is_some_and(|size| size <= most) && crate::fileops::quick_disk(path)
}

/// Whether a file is of a kind that can be see-through.
fn see_through(path: &Path) -> bool {
    path.extension().is_some_and(|e| matches!(e.to_string_lossy().to_ascii_lowercase().as_str(), "png" | "apng" | "webp" | "gif" | "avif" | "tif" | "tiff" | "ico" | "cur" | "jxl" | "dds"))
}

/// One thumbnail, no more than [`SIZE`] either way.
fn make(wic: Option<&crate::wic::Wic>, path: &Path) -> Option<Bitmap> {
    make_at(wic, path, SIZE, false)
}

/// One thumbnail, no more than `side` either way: a small decode or Windows' own, whichever is
/// quicker, else the other, else the type's icon. For a folder's `card`, one that may be
/// see-through is View's own if it can be, since Windows' has black there, and View never has a
/// file that's only in the cloud downloaded to make one.
pub fn make_at(wic: Option<&crate::wic::Wic>, path: &Path, side: u32, card: bool) -> Option<Bitmap> {
    let shrink = |b: Bitmap| {
        let (w, h) = view_core::picture::fit_within(b.width, b.height, side, side, u64::MAX);
        if (w, h) == (b.width, b.height) { Some(b) } else { view_core::picture::downscale(&b, w, h) }
    };
    let own = || {
        let req = crate::wic::Request { max_width: side, max_height: side, max_pixels: side as u64 * side as u64 * 4, slack: 1.0, background: true, still: true, ahead: false };
        // A damaged file that trips a decoder up costs its own thumbnail, not the thread.
        let decode = || crate::worker::decode(wic, path, req, &AtomicBool::new(false));
        let p = std::panic::catch_unwind(std::panic::AssertUnwindSafe(decode)).ok()?.ok()?;
        let f = &p.frames[0].bitmap;
        let (w, h, data) = view_core::orient::apply(p.orient, f.width, f.height, &f.data);
        shrink(Bitmap { width: w, height: h, data })
    };
    let here = quicker_here(path) || (card && see_through(path) && crate::fileops::at_hand(path).is_some_and(|size| size <= 16 << 20));
    if let Some(b) = here.then(own).flatten() {
        return Some(b);
    }
    if let Some(b) = crate::shell::art(path, side as i32) {
        return shrink(b);
    }
    if !here && !crate::app::is_media(path) && !(card && crate::fileops::only_cloud(path)) {
        if let Some(b) = own() {
            return Some(b);
        }
    }
    crate::shell::thumbnail(path, side as i32).and_then(shrink)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn which_thumbnails_view_makes_first() {
        let most = |name: &str| quick_size(Path::new(name));
        assert_eq!(most("a.JPG"), Some(16 << 20));
        assert_eq!(most("a.jfif"), Some(16 << 20));
        assert_eq!(most("a.png"), Some(4 << 20));
        assert_eq!(most("a.bmp"), Some(4 << 20));
        assert_eq!(most("a.HEIC"), Some(16 << 20));
        for name in ["a.gif", "a.webp", "a.avif", "a.mp4", "a.pdf", "jpg", "a"] {
            assert_eq!(most(name), None, "{name}");
        }
    }

    #[test]
    fn a_file_saved_again_gets_a_new_thumbnail() {
        let mut thumbs = Thumbs::new();
        let path = Path::new("a.jpg");
        // Whole seconds and a bit, well in the past.
        let at = |ms: u64| Some(SystemTime::UNIX_EPOCH + Duration::from_millis(1_700_000_000_000 + ms));
        let mut check = |size, date, waits, again| {
            assert_eq!(thumbs.stamp(path, (size, date)), waits);
            assert_eq!(thumbs.renew.remove(path), again);
            thumbs.slots.insert(path.into(), Slot::Failed);
        };
        check(5, at(300), false, false); // the first time it's seen
        check(5, at(300), false, false); // the same file still
        check(5, at(0), false, false); // and as a search has it
        check(5, at(700), false, true); // another date
        check(6, at(700), false, true); // another size
        // Still being written: left as it is until it's been let alone.
        check(7, Some(SystemTime::now()), true, false);
        check(8, Some(SystemTime::now()), true, false);
        check(8, at(5000), false, true);
        // A date yet to come isn't waited for.
        check(8, Some(SystemTime::now() + Duration::from_secs(1000)), false, true);
        assert!(thumbs.failed(path)); // what it had is there until the new one is
    }

    #[test]
    fn a_changed_file_never_gets_its_old_thumbnail() {
        let shared = Shared::default();
        let path = Path::new("a.jpg");
        let old = shared.begin(path).unwrap();
        assert!(shared.begin(path).is_none()); // it's being made
        shared.forget(path);
        // Asked for again before the old one is finished, which then comes to nothing.
        let new = shared.begin(path).unwrap();
        shared.finish(path.to_path_buf(), old, None);
        assert!(shared.done.lock().unwrap().is_empty());
        shared.finish(path.to_path_buf(), new, None);
        assert_eq!(shared.done.lock().unwrap().len(), 1);
        assert!(shared.busy.lock().unwrap().is_empty());
        // Forgotten once it's finished, and before it's picked up.
        shared.forget(path);
        assert!(shared.done.lock().unwrap().is_empty());
    }
}
