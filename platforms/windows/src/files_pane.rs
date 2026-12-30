//! The preview pane down the right of the file browser. What shows the file is View itself:
//! a second process (`view.exe --pane`), whose window sits inside the browser's and shows a
//! file exactly as the Space preview does, photos, videos, PDFs, models and all. So the
//! browser stays as light as it was, and closing the pane gives everything back. Under it the
//! browser draws what's known about the file.
//!
//! A window inside another's shares its keys and mouse with it, so a viewer that stopped
//! answering would take the browser's with it. The browser therefore never waits on it for
//! long (what it's told is posted, or sent with a short limit), and looks once a second to see
//! that it's still there and answering: one that isn't is stopped, and the file it stopped on
//! isn't tried again.

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;

/// What Windows says about a file, by what each thing is called.
type Details = Vec<(&'static str, String)>;

/// How long a viewer has to get its window up, and how many in a row may fail before the
/// pane gives up until it's turned off and on.
const START_LIMIT: Duration = Duration::from_secs(15);
const TRIES: u8 = 3;
/// How long the preview window Space brings up has to appear before it's taken to have gone,
/// and how long this window waits on it when it's busy, in milliseconds: it shares no keys or
/// mouse with it, so a slow one costs only that.
const PEEK_START: Duration = Duration::from_secs(3);
const PEEK_WAIT: u32 = 120;
/// The same for one that's known to be at it: it has heard, or its process was started for this
/// window and is still running. And how soon one that hasn't heard is asked again.
const PEEK_STUCK: Duration = Duration::from_secs(15);
const PEEK_AGAIN: Duration = Duration::from_millis(400);
/// The least time between one file and the next being sent to a preview, so that running
/// through a folder doesn't open every file in it.
const PACE: Duration = Duration::from_millis(100);
/// How long a viewer may go without answering before it's taken to have stopped: a little
/// over what Windows itself allows a window.
const SILENCE: Duration = Duration::from_secs(6);

/// Each "are you there?" asked of a viewer has a number: the last given out, and the highest
/// answered. Windows tells a window that isn't answering from one that's idle only by what
/// it's been sent, and not always then, so the viewer is asked outright.
static ASKED: AtomicUsize = AtomicUsize::new(0);
static ANSWERED: AtomicUsize = AtomicUsize::new(0);

/// The viewer got round to an "are you there?". Called on the browser's own thread.
unsafe extern "system" fn answered(_: HWND, _: u32, asked: usize, _: LRESULT) {
    ANSWERED.fetch_max(asked, Ordering::Relaxed);
}

#[derive(Default)]
pub struct Pane {
    /// The viewer, when it was started, and its window inside this one once it's said it's up.
    child: Option<std::process::Child>,
    started: Option<Instant>,
    pub window: Option<isize>,
    /// What it's known to have been given to show, what it's been sent (which it may not
    /// have got to yet), and what the selection has come to rest on.
    showing: Option<PathBuf>,
    told: Option<PathBuf>,
    want: Option<PathBuf>,
    /// When the viewer was last given something new.
    sent: Option<Instant>,
    /// The viewer is about to be told what's wanted.
    due: bool,
    /// The number of what it was last sent, and whether it has yet to say it got it.
    seq: u32,
    unheard: bool,
    /// Where its window was last put, in the browser's.
    placed: (i32, i32, i32, i32),
    pub details: Details,
    slot: Arc<Mutex<Option<(PathBuf, Details)>>>,
    /// The file a viewer stopped on, which isn't shown again until something else has been.
    broken: Option<PathBuf>,
    /// How many viewers in a row have stopped.
    fails: u8,
    /// The "are you there?" it hasn't answered yet, and when it was asked.
    asked: Option<(usize, Instant)>,
    /// Viewers told to close, and when: any that hasn't is stopped.
    closing: Vec<(std::process::Child, Instant)>,
}

impl Browser {
    /// How tall the block of details under the preview is.
    pub(super) fn pane_details_h(&self, g: &Geo) -> f32 {
        // When it was changed, its size unless it's a folder nobody has counted, and the rest.
        let sized = match self.selected.iter().next() {
            Some(&i) if self.selected.len() == 1 => self.items.get(i).is_none_or(|it| !it.dir || self.sizes.known.contains_key(&it.path)),
            _ => true,
        };
        let rows = 1 + sized as usize + self.pane.details.len().min(6);
        ((74.0 + rows as f32 * 22.0) * g.s).round()
    }

    /// What to say where the viewer would be, when it isn't there to show the file.
    pub(super) fn pane_note(&self) -> Option<&'static str> {
        if self.pane.fails >= TRIES {
            Some("The preview keeps stopping. Alt+P twice tries again")
        } else if self.pane.want.is_some() && self.pane.want == self.pane.broken {
            Some("No preview for this file")
        } else {
            None
        }
    }

    /// Where the viewer's window goes: the pane, above the details.
    fn pane_rect(&self, g: &Geo) -> (i32, i32, i32, i32) {
        let m = (10.0 * g.s).round();
        let (left, top) = (g.w - g.pane + 1.0 + m, g.top + 1.0 + m);
        let (w, h) = (g.pane - 1.0 - m * 2.0, g.h - self.pane_details_h(g) - top);
        // Out of sight while there's nothing for it to show, or a sheet is up over the window.
        if self.sheet.is_some() || self.pane.want.is_none() || w < 40.0 || h < 40.0 {
            return (-32000, -32000, 64, 64);
        }
        (left as i32, top as i32, w as i32, h as i32)
    }

    /// What the preview window would show: the file the keyboard is on if it's selected, or
    /// the only one that is. Not a computer or a share, which aren't files to look at.
    fn peek_target(&self) -> Option<PathBuf> {
        if self.virtual_dir() && !self.home() {
            return None;
        }
        let only = || if self.selected.len() == 1 { self.selected.iter().next().copied() } else { None };
        let it = &self.items[self.focus.filter(|i| self.selected.contains(i)).or_else(only)?];
        it.special.is_none().then(|| it.path.clone())
    }

    /// The files either side of one that's being previewed, as the list has them: the next one
    /// and the one before. A preview reads the photos among them ahead. Only from the same
    /// folder: a search finds files in others, which may be slow to get to.
    fn beside(&self, path: &Path) -> Vec<PathBuf> {
        let Some(row) = self.rows.iter().position(|&i| self.items[i].path == path) else { return Vec::new() };
        [row.checked_add(1), row.checked_sub(1)].into_iter().flatten().filter_map(|r| self.rows.get(r)).map(|&i| &self.items[i]).filter(|it| !it.dir && it.special.is_none() && it.path.parent() == path.parent()).map(|it| it.path.clone()).collect()
    }

    /// The preview window has been asked for and hasn't been up yet.
    fn peek_coming(&mut self) -> bool {
        // It can have been up and gone between two looks at it.
        self.peek_seen |= crate::spacebar::peek_seen_for(self.hwnd);
        let owner = crate::spacebar::peek_owner();
        // Another window has asked for something since: this one's isn't coming.
        self.peek_seen |= self.peek_unheard.is_none() && owner.is_some_and(|w| w != self.hwnd);
        let running = self.peek_child.as_mut().is_some_and(|child| matches!(child.try_wait(), Ok(None)));
        let limit = if running || owner == Some(self.hwnd) { PEEK_STUCK } else { PEEK_START };
        !self.peek_seen && self.peeked.as_ref().is_some_and(|(_, at)| at.elapsed() < limit)
    }

    /// Ask for a file in the preview window, and note whether it's been heard.
    fn peek_ask(&mut self, path: &Path) -> Option<std::process::Child> {
        let asked = crate::spacebar::show(self.hwnd, path, &self.beside(path), PEEK_WAIT);
        self.peek_unheard = asked.unheard.map(|number| (number, Instant::now()));
        asked.child
    }

    /// Space: the preview window comes up with the selected file, or goes if it's up.
    pub(super) fn peek_toggle(&mut self) {
        // The preview is a process that would have this window's rights.
        if util::admin_window() {
            return self.say("There's no preview in an administrator's window");
        }
        let coming = self.peek_coming();
        match &self.peeked {
            Some(_) if crate::spacebar::peek_visible_for(self.hwnd) => {
                self.peek_close();
            }
            // Asked for a moment ago and still on its way: a second press isn't a second one.
            Some(_) if coming => {}
            _ => match self.peek_target() {
                Some(path) => {
                    self.peek_child = self.peek_ask(&path);
                    self.peek_seen = false;
                    self.peeked = Some((path, Instant::now()));
                    unsafe {
                        SetTimer(Some(self.hwnd), TIMER_PEEK, 80, None);
                    }
                }
                None => self.say("Select a file to preview"),
            },
        }
    }

    /// Take the preview window away, if this window put it up. Says whether it was up, or on its
    /// way up.
    pub(super) fn peek_close(&mut self) -> bool {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_PEEK);
        }
        let coming = self.peek_coming();
        let child = self.peek_child.take();
        let up = self.peeked.take().is_some() && crate::spacebar::peek_visible_for(self.hwnd);
        // One that never came up isn't to do so later, however long it's had. Started for this
        // and with no window yet to be told through, nobody else can have asked it for anything.
        if (up || !self.peek_seen) && !crate::spacebar::hide(self.hwnd) {
            if let Some(mut child) = child {
                let _ = child.kill();
            }
        }
        self.peek_seen = true;
        self.peek_unheard = None;
        up || coming
    }

    /// A few times a second while the preview window is up: it shows what's selected now, and
    /// once it's gone (closed from its own side, or by a click elsewhere) it's forgotten.
    pub(super) fn peek_follow(&mut self) {
        if let (Some((path, _)), Some((number, at))) = (&self.peeked, self.peek_unheard) {
            if at.elapsed() >= PEEK_AGAIN {
                let heard = crate::spacebar::show_again(self.hwnd, path, &self.beside(path), number, PEEK_WAIT);
                self.peek_unheard = (!heard).then(|| (number, Instant::now()));
            }
        }
        if !crate::spacebar::peek_visible_for(self.hwnd) {
            // Unless it's still on its way up.
            if !self.peek_coming() {
                self.peek_close();
            }
            return;
        }
        let Some((shown, _)) = &self.peeked else {
            self.peek_close();
            return;
        };
        self.peek_seen = true;
        if let Some(path) = self.peek_target().filter(|path| path != shown) {
            self.peek_ask(&path);
            self.peeked = Some((path, Instant::now()));
        }
    }

    /// Start the viewer, if the pane is without one.
    pub(super) fn pane_start(&mut self) {
        // Not started for a file the last one stopped on, nor after too many have stopped.
        let hopeless = self.pane.fails >= TRIES || (self.pane.want.is_some() && self.pane.want == self.pane.broken);
        if self.pane.child.is_none() && !hopeless {
            match std::env::current_exe().and_then(|exe| std::process::Command::new(exe).arg("--pane").arg((self.hwnd.0 as isize).to_string()).spawn()) {
                Ok(child) => {
                    self.pane.child = Some(child);
                    self.pane.started = Some(Instant::now());
                    unsafe {
                        SetTimer(Some(self.hwnd), TIMER_WATCH, 1000, None);
                    }
                }
                // It can't be started at all, and trying again every frame would only fail
                // as often: the pane says so until it's turned off and on.
                Err(_) => self.pane.fails = TRIES,
            }
        }
    }

    /// Keep the pane in step with the window: started when it's wanted, stopped when it
    /// isn't, put where it belongs, and told what's selected once the selection has rested.
    pub(super) fn pane_sync(&mut self, g: &Geo) {
        // The window Space brings up follows the selection straight away too, rather than when
        // its timer next comes round.
        if self.peeked.as_ref().is_some_and(|(_, at)| at.elapsed() >= PACE) && self.peek_target().is_some_and(|path| self.peeked.as_ref().is_some_and(|(shown, _)| *shown != path)) {
            unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_TIMER, WPARAM(TIMER_PEEK), LPARAM(0));
            }
        }
        if g.pane <= 0.0 {
            if self.pane.child.is_some() || self.pane.window.is_some() || self.pane.fails > 0 || self.pane.broken.is_some() {
                self.pane_stop();
            }
            return;
        }
        // A box on its way past one file isn't a file chosen to look at.
        let target = match self.selected.len() {
            1 if self.boxed().is_none() && (!self.virtual_dir() || self.home()) => self.selected.iter().next().map(|&i| &self.items[i]).filter(|it| it.special.is_none()).map(|it| it.path.clone()),
            _ => None,
        };
        if target != self.pane.want {
            crate::util::trace("pane: selection moved");
            self.pane.want = target;
            self.pane.details.clear();
        }
        self.pane_start();
        // Once its window is up, that is: until then there's nobody to tell.
        if self.pane.window.is_some() && self.pane.want != self.pane.told && !self.pane.due {
            self.pane.due = true;
            // A file chosen on its own is shown at once. Going through many with a key held
            // down shows one every so often: each has to be opened, and is gone a moment later.
            let wait = self.pane.sent.map_or(Duration::ZERO, |at| PACE.saturating_sub(at.elapsed()));
            unsafe {
                if wait.is_zero() {
                    let _ = PostMessageW(Some(self.hwnd), WM_TIMER, WPARAM(TIMER_PANE), LPARAM(0));
                } else {
                    SetTimer(Some(self.hwnd), TIMER_PANE, wait.as_millis() as u32, None);
                }
            }
        }
        self.pane_place(g);
    }

    /// Put the viewer's window where the pane is now.
    fn pane_place(&mut self, g: &Geo) {
        if let Some(window) = self.pane.window {
            let r = self.pane_rect(g);
            if r != self.pane.placed {
                self.pane.placed = r;
                // Posted for the viewer to move itself: see `spacebar::WM_PEEK_PLACE`.
                let pack = |a: i32, b: i32| (a as i16 as u16 as usize) | ((b as i16 as u16 as usize) << 16);
                unsafe {
                    let _ = PostMessageW(Some(HWND(window as *mut _)), crate::spacebar::WM_PEEK_PLACE, WPARAM(pack(r.0, r.1)), LPARAM(pack(r.2, r.3) as isize));
                }
            }
        }
    }

    /// The window is closing: the viewers are stopped outright, and are gone before the window
    /// is. A viewer's window is inside this one, and Windows tells it when this one goes: one
    /// that had stopped answering would hold the close up for as long as it didn't. It has
    /// nothing of its own to save. Says whether they've all gone: one stuck on a drive that
    /// has stopped answering can take longer to die than a close should wait.
    pub(super) fn pane_end(&mut self) -> bool {
        let mut going: Vec<std::process::Child> = self.pane.closing.drain(..).map(|(child, _)| child).collect();
        going.extend(self.pane.child.take());
        for child in &mut going {
            let _ = child.kill();
        }
        let since = Instant::now();
        loop {
            let gone = going.iter_mut().all(|child| matches!(child.try_wait(), Ok(Some(_))));
            if gone || since.elapsed() >= Duration::from_millis(400) {
                // Still known of, for a window that has work to finish before it goes.
                self.pane.closing.extend(going.into_iter().filter_map(|mut child| (!matches!(child.try_wait(), Ok(Some(_)))).then_some((child, since))));
                return gone;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The pane is closed, or the window is: the viewer goes too.
    pub(super) fn pane_stop(&mut self) {
        let mut closing = std::mem::take(&mut self.pane.closing);
        if let Some(mut child) = self.pane.child.take() {
            match self.pane.window.map(|w| HWND(w as *mut _)).filter(|&w| unsafe { IsWindow(Some(w)).as_bool() && !IsHungAppWindow(w).as_bool() }) {
                // Asked to close, and stopped by the watch if it hasn't before long.
                Some(window) => {
                    unsafe {
                        let _ = PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                    closing.push((child, Instant::now()));
                }
                // It never got as far as a window, or has stopped answering: there's nobody to
                // ask. It's still kept track of until it has really gone, which a stalled
                // drive can put off, so that closing the window knows of it.
                None => {
                    let _ = child.kill();
                    closing.push((child, Instant::now()));
                }
            }
        }
        if closing.is_empty() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_WATCH);
            }
        }
        self.pane = Pane { slot: self.pane.slot.clone(), closing, ..Pane::default() };
    }

    /// Once a second: stop a viewer that didn't close when asked, and see that the one that's
    /// wanted is still there and answering.
    pub(super) fn pane_watch(&mut self) {
        // Each is kept until it has really gone: stopping one is only asking Windows to.
        self.pane.closing.retain_mut(|(child, since)| {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return false;
            }
            if since.elapsed() > Duration::from_secs(3) {
                let _ = child.kill();
            }
            true
        });
        let Some(child) = self.pane.child.as_mut() else {
            if self.pane.closing.is_empty() {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), TIMER_WATCH);
                }
            }
            return;
        };
        let gone = child.try_wait().map_or(true, |status| status.is_some());
        let up = self.pane.started.map_or(Duration::ZERO, |t| t.elapsed());
        let stuck = match self.pane.window.map(|w| HWND(w as *mut _)) {
            Some(window) => {
                let silent = match self.pane.asked {
                    Some((asked, _)) if ANSWERED.load(Ordering::Relaxed) >= asked => {
                        self.pane.asked = None;
                        false
                    }
                    Some((_, since)) => since.elapsed() > SILENCE,
                    None => false,
                };
                if self.pane.asked.is_none() {
                    // Asked without waiting: the answer comes back as a message of its own.
                    let asked = ASKED.fetch_add(1, Ordering::Relaxed) + 1;
                    if unsafe { SendMessageCallbackW(window, WM_NULL, WPARAM(0), LPARAM(0), Some(answered), asked) }.is_ok() {
                        self.pane.asked = Some((asked, Instant::now()));
                    }
                }
                silent || unsafe { IsHungAppWindow(window) }.as_bool()
            }
            None => up > START_LIMIT,
        };
        if gone || stuck {
            self.pane_lost(stuck && !gone);
        } else if self.pane.window.is_some() && up > Duration::from_secs(10) {
            // It's been up and answering a good while: whatever stopped the ones before is over.
            self.pane.fails = 0;
        }
    }

    /// The viewer has gone, or has stopped answering and is stopped here. The file it had
    /// last been given isn't tried again, or it would only do the same; one that's been
    /// selected since, which it never got, is no worse for it.
    fn pane_lost(&mut self, stuck: bool) {
        if let Some(mut child) = self.pane.child.take() {
            let _ = child.kill();
            self.pane.closing.push((child, Instant::now()));
        }
        let (want, blamed, fails, closing) = (self.pane.want.clone(), self.pane.showing.clone(), self.pane.fails + 1, std::mem::take(&mut self.pane.closing));
        self.pane = Pane { slot: self.pane.slot.clone(), want, showing: None, broken: blamed, fails, closing, ..Pane::default() };
        if stuck {
            self.say("The preview stopped answering and was closed");
        }
        self.invalidate();
    }

    /// A viewer says its window is up. Only the one this window started is listened to.
    pub(super) fn pane_ready(&mut self, window: isize) {
        let hwnd = HWND(window as *mut _);
        let mut process = 0u32;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut process));
        }
        if process == 0 || self.pane.child.as_ref().map(|c| c.id()) != Some(process) {
            // One from before the pane was last closed, most likely: it isn't wanted any more.
            if unsafe { GetParent(hwnd) }.ok() == Some(self.hwnd) {
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
            return;
        }
        self.pane.window = Some(window);
        (self.pane.showing, self.pane.told) = (None, None);
        self.pane.placed = (0, 0, 0, 1);
        // Its size first, so the photo is decoded for it.
        let g = self.geo();
        self.pane_place(&g);
        self.pane_send();
        self.invalidate();
    }

    /// Tell the viewer what to show, or that there's nothing to.
    pub(super) fn pane_send(&mut self) {
        self.pane.due = false;
        let Some(window) = self.pane.window.map(|w| HWND(w as *mut _)) else { return };
        if !unsafe { IsWindow(Some(window)) }.as_bool() {
            // It crashed, or was closed from outside.
            return self.pane_lost(false);
        }
        if self.pane.want != self.pane.told {
            // Something new to show. It's given a number, so that the viewer can tell it from
            // the same thing sent a second time because the first wasn't answered.
            self.pane.seq = self.pane.seq.wrapping_add(1);
            self.pane.sent = Some(Instant::now());
            self.pane.told = self.pane.want.clone();
            self.pane.unheard = true;
            // Something else is to show now, so the file a viewer stopped on can be tried again.
            if self.pane.want != self.pane.broken {
                self.pane.broken = None;
            }
            if let Some(path) = self.pane.told.clone() {
                // What Windows knows of it takes a moment to ask, so it's asked off this thread.
                let (slot, hwnd) = (self.pane.slot.clone(), self.hwnd.0 as isize);
                let _ = std::thread::Builder::new().name("details".into()).spawn(move || {
                    unsafe {
                        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
                    }
                    let details = shell::details(&path);
                    *slot.lock().unwrap() = Some((path, details));
                    unsafe {
                        let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_PANEINFO, WPARAM(0), LPARAM(0));
                    }
                });
            }
        } else if !self.pane.unheard {
            return;
        }
        match self.pane.told.clone() {
            Some(path) => {
                let text = crate::spacebar::request(self.hwnd, &path, Some(self.pane.seq), &self.beside(&path));
                let data = COPYDATASTRUCT { dwData: crate::spacebar::COPY_SHOW, cbData: (text.len() * 2) as u32, lpData: text.as_ptr() as *mut _ };
                let mut taken = 0usize;
                // The viewer only notes it and answers, so this is quick. If it's busy with
                // something else all the same, the wait is given up, and Windows may never
                // hand the message over: it's sent again shortly, under the same number, so
                // that the viewer opens the file once whichever of them reach it. One that
                // never gets free is the watch's to stop.
                let sent = unsafe { SendMessageTimeoutW(window, WM_COPYDATA, WPARAM(self.hwnd.0 as usize), LPARAM(&data as *const _ as isize), SMTO_ABORTIFHUNG, 100, Some(&mut taken)) };
                if sent.0 != 0 {
                    self.pane.showing = Some(path);
                    self.pane.unheard = false;
                } else {
                    self.pane.due = true;
                    unsafe {
                        SetTimer(Some(self.hwnd), TIMER_PANE, 400, None);
                    }
                }
            }
            None => {
                // Numbered like the rest, so that the viewer can tell one that something newer
                // to show has overtaken on the way.
                unsafe {
                    let _ = PostMessageW(Some(window), crate::spacebar::WM_PEEK_HIDE, WPARAM(self.pane.seq as usize), LPARAM(1));
                }
                self.pane.showing = None;
                self.pane.unheard = false;
            }
        }
        self.invalidate();
    }

    /// The file that's showing has changed on the disk: show it afresh, in the pane and in the
    /// window Space brings up.
    pub(super) fn pane_again(&mut self) {
        if let Some((path, _)) = self.peeked.clone().filter(|_| crate::spacebar::peek_visible_for(self.hwnd)) {
            self.peek_ask(&path);
        }
        (self.pane.showing, self.pane.told) = (None, None);
    }

    pub(super) fn pane_info(&mut self) {
        if let Some((path, details)) = self.pane.slot.lock().unwrap().take() {
            if self.pane.told.as_ref() == Some(&path) {
                self.pane.details = details;
                self.invalidate();
            }
        }
    }

    /// The wheel turned over the viewer's window but came here: it's passed on. True if so.
    pub(super) fn pane_wheel(&self, x: i32, y: i32, wp: WPARAM, lp: LPARAM) -> bool {
        let (Some(window), (left, top, w, h)) = (self.pane.window, self.pane.placed) else { return false };
        if x < left || y < top || x >= left + w || y >= top + h {
            return false;
        }
        unsafe {
            let _ = PostMessageW(Some(HWND(window as *mut _)), WM_MOUSEWHEEL, wp, lp);
        }
        true
    }
}
