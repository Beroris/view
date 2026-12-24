//! Decoding off the interface thread. A few worker threads take jobs nearest-first; the window
//! hears about each result through a posted message and picks it up from the done list.
//!
//! Jobs that stop mattering (the user moved on) are dropped from the queue, and the ones
//! already running are told to stop through their cancel flag, which the decoders check
//! between bands of rows.

use crate::util::trace;
use crate::wic::{Failure, Request, Wic};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use view_core::cache::{Quality, Stamp};
use view_core::formats::{self, Format};
use view_core::picture::Picture;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

/// The most memory that finding out a file read ahead is an animation may take: decoding stops
/// there.
const AHEAD_ANIMATION: usize = 32 << 20;

/// Posted to the window when a job finishes.
pub const WM_JOB_DONE: u32 = WM_APP + 1;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Task {
    /// Decode for showing, at `Quality`.
    Decode(Quality),
    /// Read EXIF for the information panel.
    Metadata,
    /// Decode at full size, upright, and encode a PNG, for the clipboard.
    Copy,
}

pub struct Job {
    pub path: PathBuf,
    pub task: Task,
    /// Lower goes first.
    pub priority: u32,
    /// The screen size, for `Quality::Screen`.
    pub screen: (u32, u32),
    /// The most pixels a full decode may keep.
    pub max_pixels: u64,
    /// Decoded for the preview before it's asked for: see `Request::ahead`.
    pub ahead: bool,
}

pub enum Output {
    Picture(Arc<Picture>),
    Camera(Option<view_core::metadata::Camera>),
    /// Read ahead for the preview, and it turned out to be an animation, whatever its name says:
    /// those are only decoded once they're asked for, when more of one may be kept.
    Moves,
    Copy { width: u32, height: u32, pbgra: Vec<u8>, png: Option<Vec<u8>> },
    Failed { message: String, missing: bool },
}

pub struct Done {
    pub path: PathBuf,
    pub task: Task,
    /// What the decode turned out to be: a screen-sized request for a small image is full.
    pub quality: Quality,
    pub stamp: Option<Stamp>,
    pub output: Output,
}

struct Running {
    path: PathBuf,
    task: Task,
    cancel: Arc<AtomicBool>,
}

/// Does one job, or nothing if it was cancelled.
type Runner = dyn Fn(Option<&Wic>, &Job, &AtomicBool) -> Option<Done> + Send + Sync;

/// Where two of the locks are held at once, they're taken in this order: queue, done, running.
struct Shared {
    run: Box<Runner>,
    queue: Mutex<VecDeque<Job>>,
    wake: Condvar,
    running: Mutex<Vec<Running>>,
    done: Mutex<Vec<Done>>,
    finished: Condvar,
    hwnd: AtomicIsize,
    quit: AtomicBool,
}

pub struct Pool {
    shared: Arc<Shared>,
}

impl Pool {
    pub fn new(threads: usize) -> Pool {
        Pool::with(threads, Box::new(run))
    }

    fn with(threads: usize, run: Box<Runner>) -> Pool {
        let shared = Arc::new(Shared {
            run,
            queue: Mutex::new(VecDeque::new()),
            wake: Condvar::new(),
            running: Mutex::new(Vec::new()),
            done: Mutex::new(Vec::new()),
            finished: Condvar::new(),
            hwnd: AtomicIsize::new(0),
            quit: AtomicBool::new(false),
        });
        for i in 0..threads.max(1) {
            let shared = shared.clone();
            let _ = std::thread::Builder::new().name(format!("decode-{i}")).stack_size(1 << 20).spawn(move || work(shared));
        }
        Pool { shared }
    }

    /// Where to post results. Results finished before this are posted for at once.
    pub fn set_window(&self, hwnd: HWND) {
        self.shared.hwnd.store(hwnd.0 as isize, Ordering::Release);
        if !self.shared.done.lock().unwrap().is_empty() {
            notify(&self.shared);
        }
    }

    pub fn submit(&self, job: Job) {
        let mut q = self.shared.queue.lock().unwrap();
        if q.iter().any(|j| j.path == job.path && j.task == job.task) {
            // Already waiting: just move it up if it's more urgent now.
            for j in q.iter_mut().filter(|j| j.path == job.path && j.task == job.task) {
                j.priority = j.priority.min(job.priority);
                // Chosen while it waited to be read ahead: it's decoded as what was chosen is.
                j.ahead &= job.ahead;
            }
            return;
        }
        // Being done now, or finished and waiting to be picked up: the first photo is decoded
        // while the window is still being made, and asking again then would decode it a second
        // time.
        let done = self.shared.done.lock().unwrap();
        if done.iter().any(|d| d.path == job.path && d.task == job.task) || self.shared.running.lock().unwrap().iter().any(|r| r.path == job.path && r.task == job.task && !r.cancel.load(Ordering::Relaxed)) {
            return;
        }
        drop(done);
        q.push_back(job);
        drop(q);
        self.shared.wake.notify_one();
    }

    /// Keep only the work `wanted` still says yes to: drop the rest from the queue and tell the
    /// running ones to stop. Copies are never dropped; the user asked for them.
    pub fn retain(&self, wanted: impl Fn(&Path, Task) -> bool) {
        self.shared.queue.lock().unwrap().retain(|j| j.task == Task::Copy || wanted(&j.path, j.task));
        for r in self.shared.running.lock().unwrap().iter() {
            if r.task != Task::Copy && !wanted(&r.path, r.task) {
                r.cancel.store(true, Ordering::Relaxed);
            }
        }
    }

    /// A file has changed: nothing read from it before now is to be shown. What's being decoded
    /// from it is stopped, and what's finished and not picked up yet is dropped, so that asking
    /// again reads it afresh. Copies are left alone, as in `retain`.
    pub fn forget(&self, path: &Path) {
        let mut done = self.shared.done.lock().unwrap();
        for r in self.shared.running.lock().unwrap().iter().filter(|r| r.path == path && r.task != Task::Copy) {
            r.cancel.store(true, Ordering::Relaxed);
        }
        done.retain(|d| d.path != path || d.task == Task::Copy);
    }

    /// Wait up to `timeout` for a result.
    pub fn wait_done(&self, timeout: std::time::Duration) {
        let done = self.shared.done.lock().unwrap();
        if done.is_empty() {
            let _ = self.shared.finished.wait_timeout(done, timeout);
        }
    }

    pub fn take_done(&self) -> Vec<Done> {
        std::mem::take(&mut *self.shared.done.lock().unwrap())
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        self.shared.quit.store(true, Ordering::Relaxed);
        for r in self.shared.running.lock().unwrap().iter() {
            r.cancel.store(true, Ordering::Relaxed);
        }
        self.shared.wake.notify_all();
    }
}

fn notify(shared: &Shared) {
    let hwnd = shared.hwnd.load(Ordering::Acquire);
    if hwnd != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_JOB_DONE, WPARAM(0), LPARAM(0));
        }
    }
}

fn work(shared: Arc<Shared>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let wic = Wic::new();
    loop {
        let cancel = Arc::new(AtomicBool::new(false));
        let job = {
            let mut q = shared.queue.lock().unwrap();
            loop {
                if shared.quit.load(Ordering::Relaxed) {
                    return;
                }
                if let Some(best) = q.iter().enumerate().min_by_key(|(_, j)| j.priority).map(|(i, _)| i) {
                    let job = q.remove(best).unwrap();
                    // Before the queue is let go of, so that it's always in one or the other.
                    shared.running.lock().unwrap().push(Running { path: job.path.clone(), task: job.task, cancel: cancel.clone() });
                    break job;
                }
                q = shared.wake.wait(q).unwrap();
            }
        };
        let started = std::time::Instant::now();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (shared.run)(wic.as_ref(), &job, &cancel)));
        let result = match result {
            Ok(done) => done, // nothing, if it was cancelled
            Err(_) => Some(Done {
                path: job.path.clone(),
                task: job.task,
                quality: Quality::Full,
                stamp: None,
                output: Output::Failed { message: "View hit a problem decoding this image.".into(), missing: false },
            }),
        };
        trace(&format!("{:?} {} in {:.1} ms", job.task, job.path.display(), started.elapsed().as_secs_f64() * 1000.0));
        {
            // From running to done in one step: whoever asks finds it in one of them, and one
            // cancelled up to this moment is never handed over.
            let mut done = shared.done.lock().unwrap();
            shared.running.lock().unwrap().retain(|r| !Arc::ptr_eq(&r.cancel, &cancel));
            let Some(result) = result.filter(|_| job.task == Task::Copy || !cancel.load(Ordering::Relaxed)) else { continue };
            done.push(result);
        }
        shared.finished.notify_all();
        notify(&shared);
    }
}

fn run(wic: Option<&Wic>, job: &Job, cancel: &AtomicBool) -> Option<Done> {
    let stamp = Stamp::of(&job.path);
    let finish = |quality, output| Some(Done { path: job.path.clone(), task: job.task, quality, stamp, output });
    match job.task {
        Task::Metadata => finish(Quality::Full, Output::Camera(view_core::metadata::read(&job.path))),
        Task::Decode(quality) => {
            let req = match quality {
                Quality::Screen => Request { max_width: job.screen.0, max_height: job.screen.1, max_pixels: job.max_pixels, slack: 2.25, background: job.priority > 12, still: false, ahead: job.ahead },
                Quality::Full => Request { max_width: 0, max_height: 0, max_pixels: job.max_pixels, slack: 1.0, background: false, still: false, ahead: false },
            };
            match decode(wic, &job.path, req, cancel) {
                Ok(p) if job.ahead && (p.is_animated() || p.streams) => finish(quality, Output::Moves),
                Ok(p) => {
                    let q = if p.is_full() { Quality::Full } else { quality };
                    finish(q, Output::Picture(Arc::new(p)))
                }
                Err(Failure::Cancelled) => None,
                Err(f) => finish(
                    quality,
                    Output::Failed { message: f.message(), missing: matches!(f, Failure::NotFound) },
                ),
            }
        }
        Task::Copy => {
            let req = Request { max_width: 0, max_height: 0, max_pixels: job.max_pixels, slack: 1.0, background: false, still: false, ahead: false };
            match decode(wic, &job.path, req, cancel) {
                Ok(p) => {
                    let f = &p.frames[0].bitmap;
                    let (w, h, pixels) = view_core::orient::apply(p.orient, f.width, f.height, &f.data);
                    let png = wic.and_then(|w2| w2.encode_png(w, h, &pixels));
                    finish(Quality::Full, Output::Copy { width: w, height: h, pbgra: pixels, png })
                }
                Err(f) => finish(Quality::Full, Output::Failed { message: f.message(), missing: matches!(f, Failure::NotFound) }),
            }
        }
    }
}

/// Decode a file with whichever decoder suits it.
pub fn decode(wic: Option<&Wic>, path: &Path, req: Request, cancel: &AtomicBool) -> Result<Picture, Failure> {
    let io = |e: std::io::Error| match e.kind() {
        std::io::ErrorKind::NotFound => Failure::NotFound,
        std::io::ErrorKind::PermissionDenied => Failure::Denied,
        _ => Failure::Broken(format!("View couldn't read the file: {e}")),
    };
    const HEAD: usize = 4096;
    let mut head = read_head(path, HEAD).map_err(io)?;
    if head.is_empty() {
        return Err(Failure::Broken("The file is empty.".into()));
    }
    let sniffed = formats::sniff(&head);
    // An APNG's marker comes before the first image data, but big profiles and EXIF blocks can
    // push it past the first few kilobytes.
    if sniffed == Some(Format::Png) && head.len() == HEAD && !formats::is_apng(&head) {
        head = read_head(path, 256 << 10).map_err(io)?;
    }
    let own = sniffed.filter(|&f| view_core::decode::handles(f, &head, true));
    if let Some(format) = own {
        let first = decode_own(wic, path, format, req, cancel);
        // A HEIC that View's own decoder can't manage: Windows' codec may, if it's installed.
        if let (Format::Heif, Err(Failure::Broken(_)), Some(wic)) = (format, &first, wic) {
            if let Ok(p) = wic.decode(path, sniffed, req, cancel) {
                return Ok(p);
            }
        }
        return first;
    }
    let Some(wic) = wic else { return Err(Failure::Broken("Windows' imaging component isn't available.".into())) };
    match wic.decode(path, sniffed, req, cancel) {
        // No Windows codec (or it failed) for a format View can decode itself: do that instead.
        Err(Failure::NoCodec(_) | Failure::Broken(_)) if matches!(sniffed, Some(Format::WebP | Format::Png | Format::Gif | Format::Avif)) => {
            decode_own(Some(wic), path, sniffed.unwrap(), req, cancel)
        }
        other => other,
    }
}

fn decode_own(wic: Option<&Wic>, path: &Path, format: Format, req: Request, cancel: &AtomicBool) -> Result<Picture, Failure> {
    let data = std::fs::read(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => Failure::NotFound,
        _ => Failure::Broken(format!("View couldn't read the file: {e}")),
    })?;
    let limits = view_core::decode::Limits {
        max_width: req.max_width,
        max_height: req.max_height,
        max_pixels: req.max_pixels,
        slack: req.slack,
        background: req.background,
        thumbnail: req.still,
        animation_bytes: if req.still { 0 } else if req.ahead { AHEAD_ANIMATION } else { view_core::decode::Limits::default().animation_bytes },
        ..Default::default()
    };
    let mut p = view_core::decode::decode(&data, format, limits, cancel).map_err(|e| if e == "cancelled" { Failure::Cancelled } else { Failure::Broken(e) })?;
    if let (Some(icc), Some(wic)) = (p.icc.take(), wic) {
        let mut managed = false;
        for f in p.frames.iter_mut() {
            managed |= wic.manage_bitmap(&mut f.bitmap, &icc);
        }
        p.details.colour_managed = managed;
    }
    Ok(p)
}

fn read_head(path: &Path, max: usize) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let mut buf = vec![0u8; max];
    let mut n = 0;
    while n < max {
        match f.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    buf.truncate(n);
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::time::Duration;

    const LONG: Duration = Duration::from_secs(10);

    fn job(path: &str) -> Job {
        Job { path: path.into(), task: Task::Decode(Quality::Screen), priority: 0, screen: (100, 100), max_pixels: 10_000, ahead: false }
    }

    /// A pool of one whose jobs say when they start, and finish when they're told what they
    /// read. They take no notice of being cancelled, like a decoder on its last rows.
    fn gated() -> (Pool, Receiver<PathBuf>, Sender<&'static str>) {
        let (started, starts) = channel();
        let (gate, answers) = channel::<&'static str>();
        let (started, answers) = (Mutex::new(started), Mutex::new(answers));
        let pool = Pool::with(
            1,
            Box::new(move |_, job, _| {
                started.lock().unwrap().send(job.path.clone()).unwrap();
                let message = answers.lock().unwrap().recv().ok()?.to_string();
                Some(Done { path: job.path.clone(), task: job.task, quality: Quality::Screen, stamp: None, output: Output::Failed { message, missing: false } })
            }),
        );
        (pool, starts, gate)
    }

    /// Until something is finished, but not picked up yet.
    fn finished(pool: &Pool) {
        let since = std::time::Instant::now();
        while pool.shared.done.lock().unwrap().is_empty() {
            assert!(since.elapsed() < LONG, "nothing finished");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// What the pool hands over next, by what each job was told it read.
    fn results(pool: &Pool) -> Vec<String> {
        finished(pool);
        pool.take_done().into_iter().map(|d| if let Output::Failed { message, .. } = d.output { message } else { unreachable!() }).collect()
    }

    #[test]
    fn asking_twice_decodes_once() {
        let (pool, starts, gate) = gated();
        pool.submit(job("a"));
        starts.recv_timeout(LONG).unwrap();
        pool.submit(job("a")); // while it's being decoded
        gate.send("a").unwrap();
        finished(&pool);
        pool.submit(job("a")); // and once it's done, not picked up yet
        assert_eq!(results(&pool), ["a"]);
        // The next to start is the next one asked for, not "a" again.
        pool.submit(job("b"));
        assert_eq!(starts.recv_timeout(LONG).unwrap(), PathBuf::from("b"));
        gate.send("b").unwrap();
        assert_eq!(results(&pool), ["b"]);
    }

    #[test]
    fn a_changed_file_is_never_shown_as_it_was() {
        let (pool, starts, gate) = gated();
        pool.submit(job("a"));
        starts.recv_timeout(LONG).unwrap();
        // It changes while it's being decoded: what was read before is dropped, and asking
        // again reads it again.
        pool.forget(Path::new("a"));
        pool.submit(job("a"));
        gate.send("before").unwrap();
        starts.recv_timeout(LONG).unwrap();
        gate.send("after").unwrap();
        assert_eq!(results(&pool), ["after"]);
        // And when it was finished, but not picked up yet.
        pool.submit(job("a"));
        starts.recv_timeout(LONG).unwrap();
        gate.send("before").unwrap();
        finished(&pool);
        pool.forget(Path::new("a"));
        pool.submit(job("a"));
        starts.recv_timeout(LONG).unwrap();
        gate.send("after").unwrap();
        assert_eq!(results(&pool), ["after"]);
    }

    #[test]
    fn forgetting_one_file_leaves_the_others() {
        let (pool, starts, gate) = gated();
        pool.submit(job("a"));
        pool.submit(job("b"));
        starts.recv_timeout(LONG).unwrap();
        pool.forget(Path::new("b"));
        gate.send("a").unwrap();
        assert_eq!(results(&pool), ["a"]);
        // "b" hadn't been read yet, so it still is.
        assert_eq!(starts.recv_timeout(LONG).unwrap(), PathBuf::from("b"));
        gate.send("b").unwrap();
        assert_eq!(results(&pool), ["b"]);
    }

    #[test]
    fn a_photo_chosen_while_it_waits_is_no_longer_a_guess() {
        let (pool, starts, _gate) = gated();
        pool.submit(job("a"));
        starts.recv_timeout(LONG).unwrap();
        pool.submit(Job { ahead: true, priority: 12, ..job("b") });
        pool.submit(job("b"));
        let queue = pool.shared.queue.lock().unwrap();
        assert_eq!(queue.iter().map(|j| (j.priority, j.ahead)).collect::<Vec<_>>(), [(0, false)]);
    }

    /// An animation called `.png` is found out when it's read ahead, and left for later.
    #[test]
    fn animations_are_not_kept_from_reading_ahead() {
        // Two frames of one pixel each.
        let gif: &[u8] = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff\
            \x21\xf9\x04\x00\x0a\x00\x00\x00\x2c\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02\x44\x01\x00\
            \x21\xf9\x04\x00\x0a\x00\x00\x00\x2c\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02\x4c\x01\x00\x3b";
        let path = std::env::temp_dir().join(format!("view-moves-{}.png", std::process::id()));
        std::fs::write(&path, gif).unwrap();
        let go = AtomicBool::new(false);
        let mut job = job(&path.to_string_lossy());
        assert!(matches!(run(None, &job, &go).unwrap().output, Output::Picture(p) if p.frames.len() == 2));
        job.ahead = true;
        assert!(matches!(run(None, &job, &go).unwrap().output, Output::Moves));
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn closing_a_preview_drops_what_was_loading() {
        let (pool, starts, gate) = gated();
        pool.submit(job("a"));
        pool.submit(job("b"));
        starts.recv_timeout(LONG).unwrap();
        pool.retain(|_, _| false);
        gate.send("a").unwrap();
        // Only what's asked for next comes through.
        pool.submit(job("c"));
        assert_eq!(starts.recv_timeout(LONG).unwrap(), PathBuf::from("c"));
        gate.send("c").unwrap();
        assert_eq!(results(&pool), ["c"]);
    }
}
