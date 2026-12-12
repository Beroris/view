//! More of what the file browser does: taking things back (Ctrl+Z), each folder's own layout,
//! pinned folders, zips, renaming several files at once, folders' sizes, and the two sheets
//! that come up over the window: the options, and the keys.

use super::*;
use std::sync::atomic::AtomicU64;
use view_core::settings::FolderView;

/// What a file or folder was when it was copied, moved or renamed, to know it again before
/// Ctrl+Z does anything to it: Windows' own number for it, which nothing else on its drive
/// has, its size, and when it was last changed (for a folder, when something was last put in
/// it or taken out).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Stamp {
    folder: bool,
    len: u64,
    time: Option<std::time::SystemTime>,
    id: Option<(u32, u64)>,
}

impl Stamp {
    pub fn of(path: &Path) -> Option<Stamp> {
        let m = std::fs::symlink_metadata(path).ok()?;
        Some(Stamp { folder: m.is_dir(), len: if m.is_dir() { 0 } else { m.len() }, time: m.modified().ok(), id: fileops::identity(path) })
    }

    /// Whether this could be `other` copied: the same kind of thing, and for a file the same
    /// size and age. Times are given two seconds' grace: a memory stick keeps them more
    /// coarsely than a disk does.
    fn like(self, other: Stamp) -> bool {
        let near = |a: std::time::SystemTime, b: std::time::SystemTime| a.duration_since(b).or_else(|_| b.duration_since(a)).is_ok_and(|d| d <= Duration::from_secs(2));
        self.folder == other.folder && (self.folder || (self.len == other.len && matches!((self.time, other.time), (Some(a), Some(b)) if near(a, b))))
    }

    /// Whether this could be `other` moved: like it, and on the same drive the very same
    /// thing, since a move about a drive keeps Windows' number for it.
    fn moved_from(self, other: Stamp) -> bool {
        self.like(other) && !matches!((self.id, other.id), (Some(a), Some(b)) if a.0 == b.0 && a != b)
    }

    /// Whether what's at `path` is the very thing this was taken from, whatever's been done
    /// to it since. Where Windows gives no number for it there's no telling, so no.
    pub fn is(self, path: &Path) -> bool {
        self.id.is_some() && Stamp::of(path).is_some_and(|now| now.id == self.id && now.folder == self.folder)
    }

    /// Whether what's at `path` is the very thing, and as it was: for a file not a byte or
    /// a moment different, for a folder nothing put in or taken out of it.
    pub fn untouched(self, path: &Path) -> bool {
        self.id.is_some() && Stamp::of(path) == Some(self)
    }
}

/// Something done that Ctrl+Z takes back. Each thing is kept with what it was just after,
/// so that only that very thing is ever taken back.
pub enum Undo {
    /// Files renamed: what each was called, what it's called now, and what it is.
    Renamed(Vec<(PathBuf, PathBuf, Stamp)>),
    /// A folder or a file made new and empty, and what Windows knows it by.
    Made(PathBuf, (u32, u64)),
    /// Files moved: where each was, where it is now, and what it is.
    Moved(Vec<(PathBuf, PathBuf, Stamp)>),
    /// The copies made, and what each is.
    Copied(Vec<(PathBuf, Stamp)>),
    /// Files sent to the Recycle Bin, and between when and when (as Windows counts time).
    Deleted(Vec<PathBuf>, u64, u64),
}

impl Undo {
    /// What it would take back, for the menu.
    pub fn name(&self) -> &'static str {
        match self {
            Undo::Renamed(_) => "Undo rename",
            Undo::Made(..) => "Undo new",
            Undo::Moved(_) => "Undo move",
            Undo::Copied(_) => "Undo copy",
            Undo::Deleted(..) => "Undo delete",
        }
    }
}

/// What's up over the window.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sheet {
    Keys,
    Options,
}

/// One of the options: each is on or off.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Opt {
    SingleClick,
    NewTabHome,
    Extensions,
    Hidden,
    Compact,
    FolderSizes,
    PerFolder,
    AutoGrid,
    HideSingleTab,
    ConfirmDelete,
    Everything,
}

/// The options sheet: its sections, and each option with what it's called and what it means.
pub const OPTIONS: &[(&str, &[(Opt, &str, &str)])] = &[
    ("Opening", &[(Opt::SingleClick, "Open with one click", "Ctrl or Shift and a click still select."), (Opt::NewTabHome, "New tabs open Home", "Rather than the folder that's showing.")]),
    (
        "Showing",
        &[
            (Opt::Extensions, "File extensions", "The .jpg or .txt on the end of a name."),
            (Opt::Hidden, "Hidden files", "What Windows keeps out of sight, shown faintly."),
            (Opt::Compact, "Compact rows", "More files to a screen in the details view."),
            (Opt::FolderSizes, "Folder sizes", "Counted in the background, by reading the whole of each."),
        ],
    ),
    (
        "Each folder's view",
        &[
            (Opt::PerFolder, "Remember each folder's view", "A layout or order chosen in a folder stays with that folder."),
            (Opt::AutoGrid, "Thumbnails for picture folders", "Mostly photos or videos: a grid, until it's given a view."),
        ],
    ),
    ("Tabs", &[(Opt::HideSingleTab, "Hide the tab strip with one tab", "It comes back with a second tab.")]),
    ("Deleting", &[(Opt::ConfirmDelete, "Ask before deleting", "They go to the Recycle Bin either way, and Ctrl+Z undoes it.")]),
    ("Searching", &[(Opt::Everything, "Search with Everything when it's running", "View's own search covers what Everything doesn't.")]),
];

/// Every key the browser answers to, for the F1 sheet.
pub const KEYS: &[(&str, &[(&str, &str)])] = &[
    (
        "Getting around",
        &[
            ("Enter", "Open"),
            ("Space", "Show in View"),
            ("Backspace", "Back"),
            ("Alt+←  Alt+→", "Back, forward"),
            ("Alt+↑", "Up a folder"),
            ("Alt+D  Ctrl+L  F4", "Type a path"),
            ("F6", "Sidebar or files"),
            ("F5", "Refresh"),
        ],
    ),
    (
        "Searching",
        &[("Any letters", "Search here and below"), ("Ctrl+F  Ctrl+E", "Start a new search"), ("kind:image", "Only that kind of file"), ("*  ?", "Match the whole name"), ("Esc", "Clear the search")],
    ),
    (
        "Tabs and windows",
        &[
            ("Ctrl+T", "New tab"),
            ("Ctrl+W", "Close tab"),
            ("Ctrl+Shift+T", "Reopen closed tab"),
            ("Ctrl+Tab", "Next tab"),
            ("Ctrl+1 … 9", "Go to a tab"),
            ("Middle click", "Open in a tab, or close one"),
            ("Ctrl+N", "New window"),
        ],
    ),
    (
        "Files",
        &[
            ("Ctrl+C  Ctrl+X  Ctrl+V", "Copy, cut, paste"),
            ("Ctrl+D", "Duplicate"),
            ("Ctrl+Z", "Undo"),
            ("F2", "Rename (several at once too)"),
            ("Del", "Delete"),
            ("Shift+Del", "Delete for good"),
            ("Ctrl+Shift+N", "New folder"),
            ("Ctrl+Shift+C", "Copy path"),
            ("Alt+Enter", "Properties"),
        ],
    ),
    ("Selecting", &[("Ctrl+A", "Select all"), ("Ctrl+I", "Invert the selection"), ("Shift+arrows", "Extend the selection"), ("Ctrl+click", "Add or take away one")]),
    (
        "View",
        &[
            ("Ctrl+Shift+1", "Details"),
            ("Ctrl+Shift+2", "Grid"),
            ("Ctrl+wheel", "Thumbnail size"),
            ("Alt+P", "Preview pane"),
            ("Ctrl+H", "Hidden files"),
            ("Ctrl+,", "Options"),
            ("F1", "This sheet"),
            ("Shift+F10", "Right-click menu"),
        ],
    ),
];

/// How big folders are, as far as it's been worked out.
#[derive(Default)]
pub struct Sizes {
    pub known: HashMap<PathBuf, u64>,
    /// The folders being counted now, so that none is counted twice over at once.
    counting: HashSet<PathBuf>,
    done: Arc<Mutex<Vec<(u64, PathBuf, u64)>>>,
    /// Which round of counting is wanted: an earlier one stops when it sees this has moved on.
    wanted: Arc<AtomicU64>,
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The names in a folder, or nothing if it can't be read, all of it.
fn names_in(dir: &Path) -> Option<Vec<String>> {
    std::fs::read_dir(dir).ok()?.map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned())).collect()
}

/// What a move into `dir` did, for Ctrl+Z, from the names that were there before and what
/// each thing sent was. Only what's certain: where something of the name was there already,
/// Windows merged, replaced or renamed, and which can't be told, so those are left out.
fn moved(dir: &Path, before: &HashSet<String>, sources: Vec<(PathBuf, Stamp)>) -> Option<Undo> {
    let moved: Vec<(PathBuf, PathBuf, Stamp)> = sources
        .into_iter()
        .filter_map(|(was, stamp)| {
            let name = was.file_name()?;
            let is = dir.join(name);
            if before.contains(&name.to_string_lossy().to_lowercase()) || was.exists() {
                return None;
            }
            let now = Stamp::of(&is).filter(|now| now.moved_from(stamp))?;
            Some((was, is, now))
        })
        .collect();
    (!moved.is_empty()).then_some(Undo::Moved(moved))
}

/// What a copy into `dir` made, for Ctrl+Z: what's new there, is named as Windows names a
/// copy of one of the things sent, and is the same size and age as it. One new thing for
/// each thing sent, at most, and each new thing from one of them only: anything else means
/// something was copying the same files here at the same time, and there's no telling whose
/// are whose. Then none are taken for this copy's.
fn copied(dir: &Path, before: &HashSet<String>, sources: &[(PathBuf, Stamp)]) -> Option<Undo> {
    let mut made = Vec::new();
    let mut has_copy = vec![false; sources.len()];
    for name in names_in(dir)? {
        if before.contains(&name.to_lowercase()) {
            continue;
        }
        let path = dir.join(&name);
        let Some(stamp) = Stamp::of(&path) else { continue };
        let from = |(source, was): &(PathBuf, Stamp)| stamp.like(*was) && stamp.id != was.id && source.file_name().is_some_and(|of| copy_of(&name, &of.to_string_lossy(), stamp.folder));
        let mut of = (0..sources.len()).filter(|&i| from(&sources[i]));
        let Some(source) = of.next() else { continue };
        if of.next().is_some() || std::mem::replace(&mut has_copy[source], true) {
            return None;
        }
        made.push((path, stamp));
    }
    (!made.is_empty()).then_some(Undo::Copied(made))
}

/// The drive something is on, or the shared folder on another computer.
fn drive(path: &Path) -> Option<std::ffi::OsString> {
    path.components().next().map(|c| c.as_os_str().to_ascii_lowercase())
}

/// Whether what's dragged onto a folder is moved there, and not copied. As Windows has it:
/// Shift moves and Ctrl copies; with neither (or both), it's a move within a drive and a copy
/// to another, where a move would take the files off the drive they were on.
pub fn drop_moves(sources: &[PathBuf], into: &Path, ctrl: bool, shift: bool) -> bool {
    if ctrl != shift {
        return shift;
    }
    sources.iter().all(|source| drive(source) == drive(into))
}

/// The time now, as Windows counts it: hundreds of nanoseconds since 1601.
fn filetime_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| (d.as_nanos() / 100) as u64 + 116_444_736_000_000_000)
}

/// Whether `name` is what Windows calls a copy of `of`: the same name, or with " - Copy",
/// " - Copy (2)" or " (2)" on the end of it, before the same extension. Anything else new in
/// a folder is somebody else's, however alike its name.
pub fn copy_of(name: &str, of: &str, folder: bool) -> bool {
    let (name, of) = (name.to_lowercase(), of.to_lowercase());
    let split = |s: &str| match s.rfind('.').filter(|&dot| dot > 0 && !folder) {
        Some(dot) => (s[..dot].to_string(), s[dot..].to_string()),
        None => (s.to_string(), String::new()),
    };
    let ((stem, ext), (of_stem, of_ext)) = (split(&name), split(&of));
    let Some(rest) = stem.strip_prefix(of_stem.as_str()).filter(|_| ext == of_ext) else { return false };
    let numbered = |s: &str| s.strip_prefix(" (").and_then(|s| s.strip_suffix(')')).is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    rest.is_empty() || numbered(rest) || rest.strip_prefix(" - copy").is_some_and(|r| r.is_empty() || numbered(r))
}

/// The name several files being renamed at once get: what was typed with their number, each
/// keeping its own extension. A run of `#` is where the number goes, as wide as the run; with
/// none, it goes in brackets on the end.
pub fn numbered(typed: &str, n: usize, ext: &str) -> String {
    let dot = if ext.is_empty() { String::new() } else { format!(".{ext}") };
    match typed.find('#') {
        Some(at) => {
            let run = typed[at..].chars().take_while(|&c| c == '#').count();
            format!("{}{:0run$}{}{dot}", &typed[..at], n, &typed[at + run..])
        }
        None => format!("{typed} ({n}){dot}"),
    }
}

impl Browser {
    // ---- Each folder's own layout ----

    pub(super) fn look_now(&self) -> FolderView {
        let f = &self.settings.files;
        FolderView { view: f.view, sort: f.sort, descending: f.descending, used: now() }
    }

    /// Lay the folder just entered out its own way if it has one, and the usual way if not.
    pub(super) fn apply_look(&mut self) {
        let key = self.dir.to_string_lossy().into_owned();
        let f = &mut self.settings.files;
        let own = if f.per_folder { f.remembered(&key) } else { None };
        // Coming back to a folder counts as using its layout: the ones dropped when there are
        // too many are those not visited longest.
        if let Some(v) = own {
            f.remember(&key, FolderView { used: now(), ..v });
        }
        let v = own.unwrap_or(self.look);
        (f.view, f.sort, f.descending) = (v.view, v.sort, v.descending);
        // Whether what's in it gets a say: only where nobody has chosen.
        self.look_open = f.per_folder && f.auto_grid && own.is_none();
    }

    /// The layout or the order was changed by hand: for this folder, or for all of them.
    pub(super) fn look_changed(&mut self) {
        let v = self.look_now();
        self.look_open = false;
        if self.settings.files.per_folder && !self.virtual_dir() {
            let key = self.dir.to_string_lossy().into_owned();
            self.settings.files.remember(&key, v);
        } else {
            self.look = v;
        }
    }

    /// A folder that's mostly pictures and videos, and has no layout of its own, opens as a grid.
    pub(super) fn look_by_content(&mut self) {
        if !std::mem::take(&mut self.look_open) || self.virtual_dir() {
            return;
        }
        let files = self.items[..self.here].iter().filter(|it| !it.dir && !it.hidden);
        let (mut all, mut seen) = (0usize, 0usize);
        for it in files {
            all += 1;
            seen += crate::search::is_kind(&it.ext, "image") as usize + crate::search::is_kind(&it.ext, "video") as usize;
        }
        if all >= 4 && seen * 10 >= all * 7 {
            self.settings.files.view = FilesView::Grid;
        }
    }

    // ---- Taking things back ----

    /// Something was done, there and then, that Ctrl+Z can take back.
    pub(super) fn did(&mut self, u: Undo) {
        self.typed = false;
        self.record(u);
    }

    fn record(&mut self, u: Undo) {
        self.undo_serial += 1;
        self.undo.push(u);
        if self.undo.len() > 30 {
            self.undo.remove(0);
        }
    }

    /// Copy or move files into a folder. What it did is worked out on the thread that does
    /// it, from what was in the folder before and after, and kept for Ctrl+Z when it's over.
    pub(super) fn transfer(&mut self, sources: Vec<PathBuf>, into: PathBuf, moving: bool) {
        if sources.is_empty() {
            return;
        }
        self.typed = false;
        let token = self.next_token();
        // Two at once into one folder can't be told apart afterwards by what turned up in
        // it, so neither is kept for Ctrl+Z.
        let mut alone = true;
        for (dir, single) in self.inflight.values_mut() {
            if *dir == into {
                (*single, alone) = (false, false);
            }
        }
        let (slot, dir, from) = (self.outcomes.clone(), into.clone(), sources.clone());
        let around: fileops::Around = Box::new(move || -> fileops::After {
            // If the folder can't be read, there'll be no telling what arrived: nothing's kept.
            let before: Option<HashSet<String>> = names_in(&dir).map(|names| names.into_iter().map(|n| n.to_lowercase()).collect());
            let marked: Vec<(PathBuf, Stamp)> = from.iter().filter_map(|s| Some((s.clone(), Stamp::of(s)?))).collect();
            Box::new(move || {
                let Some(before) = before else { return };
                if let Some(undo) = if moving { moved(&dir, &before, marked) } else { copied(&dir, &before, &marked) } {
                    slot.lock().unwrap().push((token, undo));
                }
            })
        });
        if fileops::transfer(self.hwnd, sources, into.clone(), moving, WM_OPDONE, token, Some(around)) {
            self.inflight.insert(token, (into, alone));
        }
    }

    pub(super) fn bin(&mut self, forever: bool) {
        let paths = self.selection();
        if paths.is_empty() {
            return;
        }
        self.typed = false;
        let token = self.next_token();
        let (slot, sent) = (self.outcomes.clone(), paths.clone());
        // When it started and ended, to find these in the Recycle Bin again and no others
        // from the same place. The start is a twentieth of a second early: Windows' clock
        // for the bin ticks more coarsely than the one read here.
        let around: Option<fileops::Around> = (!forever).then(|| -> fileops::Around {
            Box::new(move || -> fileops::After {
                let since = filetime_now().saturating_sub(500_000);
                Box::new(move || {
                    let until = filetime_now();
                    let gone: Vec<PathBuf> = sent.into_iter().filter(|p| !p.exists()).collect();
                    if !gone.is_empty() {
                        slot.lock().unwrap().push((token, Undo::Deleted(gone, since, until)));
                    }
                })
            })
        });
        if fileops::delete(self.hwnd, paths, forever, self.settings.files.confirm_delete, WM_OPDONE, token, around) {
            self.inflight.insert(token, (PathBuf::new(), true));
        }
    }

    fn next_token(&mut self) -> usize {
        self.next_op += 1;
        self.next_op
    }

    /// Something Windows was doing with files is over. If it was a copy, move or delete of
    /// this window's (`token` says which), what it did is kept for Ctrl+Z.
    pub(super) fn op_done(&mut self, token: usize) {
        let alone = self.inflight.remove(&token).is_some_and(|(_, alone)| alone);
        let (mine, others): (Vec<_>, Vec<_>) = std::mem::take(&mut *self.outcomes.lock().unwrap()).into_iter().partition(|(of, _)| *of == token);
        self.outcomes.lock().unwrap().extend(others);
        if alone {
            // Not `did`: a search typed while this was going on is still the last thing done.
            for (_, undo) in mine {
                self.record(undo);
            }
        }
        if let Some(note) = fileops::NOTE.lock().unwrap().take() {
            self.say(&note);
        }
        // What a zip or an extraction made is selected once it's there: not when something
        // else happens to finish first.
        if token == fileops::MADE {
            if let Some(name) = self.select_next.take() {
                self.select_after = Some(name);
            }
        }
    }

    pub(super) fn undo(&mut self) {
        let Some(u) = self.undo.pop() else { return self.say("Nothing to undo") };
        self.undo_serial += 1;
        match u {
            Undo::Renamed(pairs) => {
                // Only the very thing that was renamed, and never onto something that has
                // taken the old name since.
                let back = pairs.iter().rev().filter(|(was, is, stamp)| stamp.is(is) && fileops::rename_new(is, was).is_ok()).count();
                self.select_after = pairs.first().and_then(|(was, ..)| was.file_name()).map(|n| n.to_string_lossy().into_owned());
                self.say(if back == pairs.len() { "Undone: the old name is back" } else { "Not every name could be put back" });
                self.list();
                self.seek_afresh();
            }
            Undo::Made(path, id) => {
                // Only the very thing that was made, and only while it's as empty as it was
                // made: anything put in it since is kept, and so is anything else that has
                // its name now.
                let gone = fileops::remove_made(&path, id);
                self.say(if gone { "Undone: it's gone again" } else { "It isn't as it was made any more, so it's been left" });
                self.list();
            }
            Undo::Moved(pairs) => {
                // Back to where each came from: only the very thing that was moved, and by a
                // rename that Windows refuses if the old name has been taken. To another
                // drive Windows has to carry it, a folder's worth at a time: not if the old
                // name has been taken there either, when it would merge with or offer to
                // replace what has it now.
                let (mut back, mut left) = (0, 0);
                let mut homes: Vec<(PathBuf, Vec<PathBuf>)> = Vec::new();
                for (was, is, stamp) in pairs {
                    let Some(home) = was.parent().map(Path::to_path_buf) else { continue };
                    if !stamp.is(&is) {
                        left += 1;
                    } else if drive(&was) != drive(&is) {
                        // Only if the old name is known to be free: not if it's taken, and not
                        // if that can't be told.
                        if !matches!(std::fs::symlink_metadata(&was), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
                            left += 1;
                            continue;
                        }
                        match homes.iter_mut().find(|(h, _)| *h == home) {
                            Some((_, files)) => files.push(is),
                            None => homes.push((home, vec![is])),
                        }
                    } else if fileops::rename_new(&is, &was).is_ok() {
                        back += 1;
                    } else {
                        left += 1;
                    }
                }
                let far = !homes.is_empty();
                for (home, files) in homes {
                    fileops::transfer(self.hwnd, files, home, true, WM_OPDONE, 0, None);
                }
                self.say(match (back, far, left) {
                    (0, false, _) => "They've changed, or their old names are taken, so they've been left",
                    (_, true, 0) => "Moving them back…",
                    (_, true, _) => "Moving back the ones whose old names are still free…",
                    (_, false, 0) => "Undone: moved back",
                    _ => "Not all of them could be moved back",
                });
                self.list();
                self.seek_afresh();
            }
            Undo::Copied(copies) => {
                // Only the very copies, and only as they were made: one that's been changed
                // since stays. What's deep inside a folder can't be told so cheaply, so for a
                // folder Windows asks first.
                let there: Vec<(PathBuf, Stamp)> = copies.into_iter().filter(|(p, stamp)| stamp.untouched(p)).collect();
                if there.is_empty() {
                    return self.say("The copies have changed or gone since, so they've been left");
                }
                let ask = there.iter().any(|(_, stamp)| stamp.folder);
                fileops::delete(self.hwnd, there.into_iter().map(|(p, _)| p).collect(), false, ask, WM_OPDONE, 0, None);
                if !ask {
                    self.say("Undone: the copies are in the Recycle Bin");
                }
            }
            Undo::Deleted(paths, since, until) => fileops::restore(self.hwnd, paths, since, until, WM_OPDONE),
        }
    }

    // ---- Renaming several at once ----

    /// Give every file being renamed the name typed, numbered. `ext` is the extension of the
    /// file the name was typed on, which the others don't take.
    pub(super) fn rename_many(&mut self, typed: &str, ext: &str) {
        let paths = std::mem::take(&mut self.rename_all);
        let typed = match typed.rsplit_once('.') {
            Some((stem, e)) if !ext.is_empty() && e.eq_ignore_ascii_case(ext) => stem,
            _ => typed,
        };
        let mut done = Vec::new();
        let (mut renamed, mut left) = (0, 0);
        for (n, was) in paths.iter().enumerate() {
            let own = if was.is_dir() { String::new() } else { was.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default() };
            let to = was.with_file_name(numbered(typed, n + 1, &own));
            if to == *was {
                continue;
            }
            if fileops::rename_new(was, &to).is_ok() {
                renamed += 1;
                if let Some(stamp) = Stamp::of(&to) {
                    done.push((was.clone(), to, stamp));
                }
            } else {
                left += 1;
            }
        }
        let n = renamed;
        if !done.is_empty() {
            self.did(Undo::Renamed(done));
        }
        self.say(&if left == 0 { format!("Renamed {n} items") } else { format!("Renamed {n} items; {left} were left, their new names being taken") });
        self.list();
        self.seek_afresh();
    }

    // ---- Zips, shortcuts and the like ----

    pub(super) fn zip_selected(&mut self) {
        let paths = self.selection();
        let Some(dir) = paths.first().and_then(|p| p.parent()).map(Path::to_path_buf) else { return };
        // One zip holds files from one folder: a search's finds from several aren't half done.
        if paths.iter().any(|p| p.parent() != Some(dir.as_path())) {
            return self.say("These are in different folders: a zip is made from one folder's files");
        }
        let names: Vec<std::ffi::OsString> = paths.iter().filter_map(|p| p.file_name().map(|n| n.to_os_string())).collect();
        let stem = match &paths[..] {
            [one] => one.file_stem().map(|n| n.to_string_lossy().into_owned()),
            _ => dir.file_name().map(|n| n.to_string_lossy().into_owned()),
        }
        .unwrap_or_else(|| "Archive".to_string());
        let out = fileops::unique(&dir, &stem, "zip");
        match fileops::zip(self.hwnd, dir, names, out.clone(), WM_OPDONE) {
            Ok(()) => {
                self.select_next = out.file_name().map(|n| n.to_string_lossy().into_owned());
                self.say("Compressing…");
            }
            Err(e) => self.say(&format!("A zip can't be made here: {e}")),
        }
    }

    /// Extract the selected archive: beside itself, or into a folder named after it.
    pub(super) fn unzip_selected(&mut self, own_folder: bool) {
        let Some(archive) = self.selection().into_iter().next() else { return };
        let Some(dir) = archive.parent().map(Path::to_path_buf) else { return };
        // Always into a new folder of its own, made now: nothing in an archive can then land
        // on anything that's here. For "here", what comes out is moved up beside it after,
        // so the folder has a name nothing in an archive would have: one named after the
        // archive would be in the way of the folder most archives hold.
        let stem = archive.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "Extracted".to_string());
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        // Short, whatever the archive is called: a long name with more on the end may be
        // longer than a name can be.
        let named = if own_folder { stem } else { format!("Extracting {:x}{now:x}", std::process::id()) };
        let folder = match fileops::claim_dir(&dir, &named) {
            Ok(folder) => folder,
            Err(e) => return self.say(&format!("Windows wouldn't make a folder here: {e}")),
        };
        match fileops::unzip(self.hwnd, archive, folder.clone(), !own_folder, WM_OPDONE) {
            Ok(()) => {
                if own_folder {
                    self.select_next = folder.file_name().map(|n| n.to_string_lossy().into_owned());
                }
                self.say("Extracting…");
            }
            Err(e) => {
                let _ = std::fs::remove_dir(&folder);
                self.say(&format!("Windows couldn't start extracting: {e}"));
            }
        }
    }

    pub(super) fn make_shortcuts(&mut self) {
        let mut made = 0;
        let mut why = None;
        for target in self.selection() {
            let Some(dir) = target.parent() else { continue };
            let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let link = fileops::unique(dir, &format!("{name} - Shortcut"), "lnk");
            match shell::shortcut(&target, &link) {
                Ok(()) => {
                    made += 1;
                    self.select_after = link.file_name().map(|n| n.to_string_lossy().into_owned());
                }
                Err(e) => why = Some(e),
            }
        }
        match why {
            Some(e) if made == 0 => self.say(&e),
            _ => self.say(if made == 1 { "Made a shortcut" } else { "Made the shortcuts" }),
        }
        self.list();
    }

    pub(super) fn rotate_selected(&mut self, clockwise: bool) {
        let mut why = None;
        for path in self.selection() {
            if !shell::can_save_orientation(&path) {
                continue;
            }
            match shell::rotate(&path, clockwise) {
                Ok(()) => self.thumbs.forget(&path),
                Err(e) => why = Some(e),
            }
        }
        if let Some(e) = why {
            self.say(&e);
        }
        self.pane_again();
        self.list();
    }

    // ---- Pinned folders ----

    pub(super) fn pins(&self) -> Vec<PathBuf> {
        self.settings.files.pins.iter().map(PathBuf::from).collect()
    }

    pub(super) fn is_pinned(&self, dir: &Path) -> bool {
        let key = dir.to_string_lossy().to_lowercase();
        self.settings.files.pins.iter().any(|p| p.to_lowercase() == key)
    }

    pub(super) fn pin(&mut self, dirs: Vec<PathBuf>) {
        let mut added = 0;
        for dir in dirs {
            if dir.is_dir() && !self.is_pinned(&dir) && self.settings.files.pins.len() < 30 {
                self.settings.files.pins.push(dir.to_string_lossy().into_owned());
                added += 1;
            }
        }
        if added > 0 {
            self.say(if added == 1 { "Pinned to the sidebar" } else { "Pinned them to the sidebar" });
            self.save();
        }
    }

    pub(super) fn unpin(&mut self, dir: &Path) {
        let key = dir.to_string_lossy().to_lowercase();
        self.settings.files.pins.retain(|p| p.to_lowercase() != key);
        self.save();
    }

    /// The sidebar's rows from the top down, with where each goes: for the keyboard.
    pub(super) fn side_targets(&self) -> Vec<(Hit, PathBuf)> {
        let mut out: Vec<(Hit, PathBuf)> = self.places.iter().enumerate().map(|(i, p)| (Hit::Place(i), p.path.clone())).collect();
        out.extend(self.pins().into_iter().enumerate().map(|(i, p)| (Hit::Pin(i), p)));
        out.extend(self.drives.iter().enumerate().map(|(i, d)| (Hit::Drive(i), d.root.clone())));
        out.push((Hit::Network, PathBuf::from(fileops::NETWORK)));
        out
    }

    // ---- Folders' sizes ----

    /// Work out how big the folders listed are, where that's wanted and isn't known yet.
    pub(super) fn size_folders(&mut self) {
        // Not over the network, where reading every folder through would take minutes.
        if !self.settings.files.folder_sizes || self.virtual_dir() || fileops::remote(&self.dir) {
            return;
        }
        let dirs: Vec<PathBuf> = self.items[..self.here].iter().filter(|it| it.dir && !self.sizes.known.contains_key(&it.path) && !self.sizes.counting.contains(&it.path)).map(|it| it.path.clone()).collect();
        if dirs.is_empty() {
            return;
        }
        self.sizes.counting.extend(dirs.iter().cloned());
        let (done, wanted, hwnd) = (self.sizes.done.clone(), self.sizes.wanted.clone(), self.hwnd.0 as isize);
        let round = wanted.load(Ordering::Relaxed);
        let _ = std::thread::Builder::new().name("sizes".into()).spawn(move || {
            for dir in dirs {
                // A link to a folder somewhere else isn't followed: it isn't this folder's
                // size, and where it leads may be a long way off.
                if std::fs::symlink_metadata(&dir).is_ok_and(|m| m.file_type().is_symlink()) {
                    continue;
                }
                let still = || wanted.load(Ordering::Relaxed) == round;
                let Some(size) = fileops::dir_size(&dir, &still) else { return };
                done.lock().unwrap().push((round, dir, size));
                unsafe {
                    let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_SIZES, WPARAM(0), LPARAM(0));
                }
            }
        });
    }

    pub(super) fn take_sizes(&mut self) {
        let done = std::mem::take(&mut *self.sizes.done.lock().unwrap());
        let round = self.sizes.wanted.load(Ordering::Relaxed);
        let mut counted = false;
        for (of, dir, size) in done {
            if of == round {
                self.sizes.counting.remove(&dir);
                self.sizes.known.insert(dir, size);
                counted = true;
            }
        }
        // In order of size, each folder takes its place as it's counted; a press that's
        // being held stays on the file it was made on.
        if counted && self.settings.files.sort == FilesSort::Size {
            let pressed = self.pressed_on();
            self.rebuild_rows();
            self.press_follow(pressed);
        }
        self.invalidate();
    }

    /// Stop counting, and forget what's been counted: the window is going somewhere else, or
    /// is to look again at where it is.
    pub(super) fn forget_sizes(&mut self) {
        self.sizes.wanted.fetch_add(1, Ordering::Relaxed);
        self.sizes.known.clear();
        self.sizes.counting.clear();
        self.sizes.done.lock().unwrap().clear();
    }

    // ---- The sheets ----

    pub(super) fn opt(&self, o: Opt) -> bool {
        let f = &self.settings.files;
        match o {
            Opt::SingleClick => f.single_click,
            Opt::NewTabHome => f.new_tab_home,
            Opt::Extensions => f.extensions,
            Opt::Hidden => f.hidden,
            Opt::Compact => f.compact,
            Opt::FolderSizes => f.folder_sizes,
            Opt::PerFolder => f.per_folder,
            Opt::AutoGrid => f.auto_grid,
            Opt::HideSingleTab => f.hide_single_tab,
            Opt::ConfirmDelete => f.confirm_delete,
            Opt::Everything => f.everything,
        }
    }

    pub(super) fn flip(&mut self, o: Opt) {
        let on = !self.opt(o);
        let f = &mut self.settings.files;
        match o {
            Opt::SingleClick => f.single_click = on,
            Opt::NewTabHome => f.new_tab_home = on,
            Opt::Extensions => f.extensions = on,
            Opt::Hidden => return self.act(Act::Hidden),
            Opt::Compact => f.compact = on,
            Opt::FolderSizes => {
                f.folder_sizes = on;
                if on {
                    self.size_folders();
                } else {
                    self.forget_sizes();
                }
            }
            Opt::PerFolder => {
                f.per_folder = on;
                // What's showing carries on as it is, as everyone's or as this folder's.
                if !on {
                    self.look = self.look_now();
                }
            }
            Opt::AutoGrid => f.auto_grid = on,
            Opt::HideSingleTab => f.hide_single_tab = on,
            Opt::ConfirmDelete => f.confirm_delete = on,
            Opt::Everything => {
                f.everything = on;
                self.own_engine = false;
                self.seek_afresh();
            }
        }
        self.invalidate();
    }

    pub(super) fn show_sheet(&mut self, sheet: Option<Sheet>) {
        // What was chosen in the options is kept as they're put away, not only when the
        // window closes: it would be lost if the window never got to.
        if matches!(self.sheet, Some(Sheet::Options)) {
            self.save();
        }
        self.sheet = sheet;
        self.sheet_scroll = 0.0;
        self.edit = None;
        self.hover = None;
        self.invalidate();
    }
}

#[cfg(test)]
mod tests {
    use super::{Stamp, Undo, copied, copy_of, drop_moves, moved, numbered};
    use std::collections::HashSet;

    /// A folder to try things in, emptied first.
    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("view-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn names(dir: &std::path::Path) -> HashSet<String> {
        std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_lowercase()).collect()
    }

    #[test]
    fn only_the_real_copy_is_taken_for_one_and_only_while_untouched() {
        let dir = scratch("copy");
        let source = dir.join("a.txt");
        std::fs::write(&source, "twelve bytes").unwrap();
        // An hour old, as a copy of it will be too.
        std::fs::File::options().write(true).open(&source).unwrap().set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600)).unwrap();
        let (before, sent) = (names(&dir), vec![(source.clone(), Stamp::of(&source).unwrap())]);
        std::fs::copy(&source, dir.join("a - Copy.txt")).unwrap();
        // Somebody else's: named like a copy and the same size, but made just now; and one
        // that's another size altogether.
        std::fs::write(dir.join("a - Copy (2).txt"), "twelve bytes").unwrap();
        std::fs::write(dir.join("a (2).txt"), "longer than twelve bytes").unwrap();
        // Two of them made at the same moment (somebody else copying the same file): no
        // telling which is whose, so neither is taken.
        std::fs::copy(&source, dir.join("a - Copy (3).txt")).unwrap();
        assert!(copied(&dir, &before, &sent).is_none());
        // Nor when another file was sent along with it and skipped, so that the count comes
        // out right: two of them are still both from the one.
        let other = dir.join("b.txt");
        std::fs::write(&other, "b").unwrap();
        let both = vec![sent[0].clone(), (other.clone(), Stamp::of(&other).unwrap())];
        assert!(copied(&dir, &names(&dir).into_iter().filter(|n| !n.starts_with("a - copy")).collect(), &both).is_none());
        std::fs::remove_file(&other).unwrap();
        std::fs::remove_file(dir.join("a - Copy (3).txt")).unwrap();
        let Some(Undo::Copied(made)) = copied(&dir, &before, &sent) else { panic!("no copy found") };
        assert_eq!(made.iter().map(|(p, _)| p.file_name().unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>(), ["a - Copy.txt"]);
        let (copy, stamp) = (&made[0].0, made[0].1);
        assert!(stamp.untouched(copy) && stamp.is(copy));
        // The original is another file, however alike.
        assert!(!stamp.is(&source));
        // Written to since: still the same file, but not as it was.
        std::fs::write(copy, "twelve bytes, and more").unwrap();
        assert!(stamp.is(copy) && !stamp.untouched(copy));
        // Gone, and another put in its place under the same name.
        std::fs::remove_file(copy).unwrap();
        std::fs::write(dir.join("other.txt"), "twelve bytes").unwrap();
        std::fs::rename(dir.join("other.txt"), copy).unwrap();
        assert!(!stamp.is(copy));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_drop_moves_within_a_drive_and_copies_to_another_unless_a_key_says() {
        use std::path::{Path, PathBuf};
        let from = [PathBuf::from(r"C:\Photos\a.jpg"), PathBuf::from(r"c:\Photos\b.jpg")];
        let (near, far) = (Path::new(r"C:\Sorted"), Path::new(r"D:\Sorted"));
        // With no key: moved within the drive, copied to another.
        assert!(drop_moves(&from, near, false, false));
        assert!(!drop_moves(&from, far, false, false));
        // Ctrl copies and Shift moves, wherever it's going.
        assert!(!drop_moves(&from, near, true, false));
        assert!(drop_moves(&from, far, false, true));
        // Both at once is neither.
        assert!(drop_moves(&from, near, true, true) && !drop_moves(&from, far, true, true));
        // From two drives at once, nothing is taken off the one it's on.
        let mixed = [from[0].clone(), PathBuf::from(r"D:\Photos\c.jpg")];
        assert!(!drop_moves(&mixed, near, false, false) && !drop_moves(&mixed, far, false, false));
        // A shared folder on another computer counts as a drive of its own.
        let shared = [PathBuf::from(r"\\nas\photos\a.jpg")];
        assert!(drop_moves(&shared, Path::new(r"\\nas\photos\sorted"), false, false));
        assert!(!drop_moves(&shared, Path::new(r"\\nas\other\sorted"), false, false));
        assert!(!drop_moves(&shared, near, false, false));
    }

    #[test]
    fn a_move_is_only_what_went_and_a_folder_in_its_place_is_not_it() {
        let dir = scratch("move");
        let (from, to) = (dir.join("from"), dir.join("to"));
        std::fs::create_dir_all(from.join("album")).unwrap();
        std::fs::create_dir_all(&to).unwrap();
        std::fs::write(from.join("note.txt"), "a note").unwrap();
        std::fs::write(from.join("stays.txt"), "staying").unwrap();
        std::fs::write(to.join("stays.txt"), "there already").unwrap();
        let sent: Vec<_> = ["album", "note.txt", "stays.txt"].iter().map(|n| (from.join(n), Stamp::of(&from.join(n)).unwrap())).collect();
        let before = names(&to);
        std::fs::rename(from.join("album"), to.join("album")).unwrap();
        std::fs::rename(from.join("note.txt"), to.join("note.txt")).unwrap();
        let Some(Undo::Moved(went)) = moved(&to, &before, sent) else { panic!("no move found") };
        let mut what: Vec<_> = went.iter().map(|(_, is, _)| is.file_name().unwrap().to_string_lossy().into_owned()).collect();
        what.sort();
        assert_eq!(what, ["album", "note.txt"]);
        let album = went.iter().find(|(_, is, _)| is.ends_with("album")).unwrap();
        // Something put in it since: still the folder that was moved.
        std::fs::write(album.1.join("new.txt"), "new work").unwrap();
        assert!(album.2.is(&album.1) && !album.2.untouched(&album.1));
        // Taken away, and another folder made under its name: not it.
        std::fs::remove_dir_all(&album.1).unwrap();
        std::fs::create_dir(&album.1).unwrap();
        assert!(!album.2.is(&album.1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_what_windows_names_a_copy_is_a_copy() {
        assert!(copy_of("a.txt", "a.txt", false));
        assert!(copy_of("a - Copy.txt", "a.txt", false));
        assert!(copy_of("A - Copy (3).TXT", "a.txt", false));
        assert!(copy_of("a (2).txt", "a.txt", false));
        assert!(copy_of("Photos - Copy", "Photos", true));
        assert!(copy_of("v1.2 - Copy", "v1.2", true));
        // Somebody else's files, however alike.
        assert!(!copy_of("apple.txt", "a.txt", false));
        assert!(!copy_of("budget-final.xlsx", "budget.xlsx", false));
        assert!(!copy_of("a - Copy.md", "a.txt", false));
        assert!(!copy_of("a (x).txt", "a.txt", false));
        assert!(!copy_of("a - Copy of.txt", "a.txt", false));
    }

    #[test]
    fn files_renamed_together_are_numbered() {
        assert_eq!(numbered("Holiday", 1, "jpg"), "Holiday (1).jpg");
        assert_eq!(numbered("IMG_###", 7, "png"), "IMG_007.png");
        assert_eq!(numbered("a # b", 12, ""), "a 12 b");
        assert_eq!(numbered("##-x", 123, "txt"), "123-x.txt");
    }
}
