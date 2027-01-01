//! More of what the file browser does: taking things back (Ctrl+Z), each folder's own layout,
//! pinned folders, zips, renaming several files at once, folders' sizes, the settings tab,
//! and the sheet of keys that comes up over the window.

use super::*;
use crate::copying::Progress;
use std::sync::atomic::AtomicU64;
use view_core::settings::{DateGroups, FolderView, FoldersFirst};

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
    /// Going to a folder by typing part of its name.
    Go,
    /// Renaming several files at once.
    Rename,
}

/// One of the settings that's on or off.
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
    /// Keep the names of files on disk, for the first search next time.
    KeepNames,
    ShowDate,
    ShowType,
    ShowSize,
    Preview,
    /// Folders opened anywhere in Windows come to View.
    Folders,
    /// Other programs' Open and Save dialogs are shown by View.
    Dialogs,
    /// Space shows a file in File Explorer too.
    SpacePreview,
    /// New versions download and go in by themselves.
    AutoUpdate,
    /// Folders opened from other apps get a window each, not a tab in the one that's open.
    NewWindows,
    WinE,
}

/// One of the settings with several answers, picked from a list.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Choice {
    View,
    Sort,
    Order,
    FoldersFirst,
    Groups,
    Thumb,
}

/// Something a settings row does at the press of its button.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Push {
    /// Drop every folder's own view.
    ForgetViews,
    /// Look for a new version of View, or install the one that's come.
    Update,
    /// Open the form for reporting a problem.
    Report,
}

/// What a settings row has at its right-hand end.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Ctl {
    Switch(Opt),
    Choice(Choice),
    /// A button, and what it says (see `push_says` for one that depends on how things stand).
    Push(Push, &'static str),
}

/// A settings row: its control, what it's called and what it means.
pub type Row = (Ctl, &'static str, &'static str);

/// The settings tab: its pages, each with the symbol beside its name, and on each the groups
/// of rows. The last page has no rows: it lists the keys.
pub const PAGES: &[(&str, char, &[(&str, &[Row])])] = &[
    (
        "General",
        '\u{E713}',
        &[
            (
                "Use View for",
                &[
                    (Ctl::Switch(Opt::Folders), "Folders", "Folders opened from other apps, and their \"Show in folder\", come here instead of File Explorer."),
                    (Ctl::Switch(Opt::WinE), "Win+E", "The shortcut opens View instead of File Explorer."),
                    (Ctl::Switch(Opt::Dialogs), "Open and Save dialogs", "Other apps' Open and Save dialogs come up as View. Apps that are open now need a restart."),
                    (Ctl::Switch(Opt::SpacePreview), "Space in File Explorer", "Select a file there or on the desktop and press Space to see it. Starts when you sign in."),
                ],
            ),
            ("Opening", &[(Ctl::Switch(Opt::SingleClick), "Open with one click", "Ctrl or Shift and a click still select."), (Ctl::Switch(Opt::NewTabHome), "New tabs open Home", "Rather than the folder that's showing.")]),
            ("Tabs", &[(Ctl::Switch(Opt::NewWindows), "Open folders in new windows", "Otherwise a folder opened from another app is a tab in the window that's open."), (Ctl::Switch(Opt::HideSingleTab), "Hide the tab strip with one tab", "It comes back with a second tab.")]),
            ("Deleting", &[(Ctl::Switch(Opt::ConfirmDelete), "Ask before deleting", "They go to the Recycle Bin either way, and Ctrl+Z undoes it.")]),
        ],
    ),
    (
        "View",
        '\u{E890}',
        &[
            (
                "How folders open",
                &[
                    (Ctl::Choice(Choice::View), "View", "Details is a list with columns. Grid shows thumbnails."),
                    (Ctl::Choice(Choice::Sort), "Sort by", "What the files are put in order by."),
                    (Ctl::Choice(Choice::Order), "Order", "Ascending is A to Z, and the oldest and smallest first."),
                    (Ctl::Choice(Choice::FoldersFirst), "Folders first", "Otherwise folders take their place among the files."),
                    (Ctl::Choice(Choice::Groups), "Group by date", "Puts a folder sorted by date under headings, as File Explorer does."),
                    (Ctl::Choice(Choice::Thumb), "Thumbnail size", "In the grid. Ctrl and the wheel changes it too."),
                ],
            ),
            (
                "Details view",
                &[
                    (Ctl::Switch(Opt::ShowDate), "Date modified column", "When each file was last changed."),
                    (Ctl::Switch(Opt::ShowType), "Type column", "What kind of file each is."),
                    (Ctl::Switch(Opt::ShowSize), "Size column", "How big each file is."),
                    (Ctl::Switch(Opt::Compact), "Compact rows", "More files to a screen."),
                ],
            ),
            (
                "Files",
                &[
                    (Ctl::Switch(Opt::Extensions), "File extensions", "The .jpg or .txt on the end of a name."),
                    (Ctl::Switch(Opt::Hidden), "Hidden files", "What Windows keeps out of sight, shown faintly."),
                    (Ctl::Switch(Opt::FolderSizes), "Folder sizes", "Counted in the background, by reading the whole of each."),
                ],
            ),
            ("Preview", &[(Ctl::Switch(Opt::Preview), "Preview pane", "The selected file, shown at the right of the window.")]),
        ],
    ),
    (
        "Folders",
        '\u{E8B7}',
        &[(
            "Each folder's view",
            &[
                (Ctl::Switch(Opt::PerFolder), "Remember each folder's view", "A layout or order chosen in a folder stays with that folder."),
                (Ctl::Switch(Opt::AutoGrid), "Thumbnails for picture folders", "Mostly photos or videos: a grid, until it's given a view."),
                (Ctl::Push(Push::ForgetViews, "Forget"), "Forget remembered views", ""),
            ],
        )],
    ),
    ("Search", '\u{E721}', &[("Searching", &[(Ctl::Switch(Opt::KeepNames), "Remember file names", "Makes the first search quick too. They're kept on this PC only."), (Ctl::Switch(Opt::Everything), "Search with Everything when it's running", "View's own search covers what Everything doesn't.")])]),
    (
        "About",
        '\u{E946}',
        &[
            (
                "New versions",
                &[
                    (Ctl::Push(Push::Update, "Check for updates"), concat!("View ", env!("CARGO_PKG_VERSION")), ""),
                    (Ctl::Switch(Opt::AutoUpdate), "Update automatically", "Looks once a day, and installs when you close View."),
                ],
            ),
            ("Help", &[(Ctl::Push(Push::Report, "Open GitHub"), "Report a problem", "")]),
        ],
    ),
    ("Keyboard", '\u{E765}', &[]),
];

/// The thumbnail sizes with names: small, medium, large and extra large.
pub const THUMBS: [u32; 4] = [64, 96, 144, 208];

/// The rows of a settings page, in order, whatever group each is in.
pub fn page_rows(page: usize) -> impl Iterator<Item = &'static Row> {
    PAGES.get(page).into_iter().flat_map(|(_, _, groups)| groups.iter()).flat_map(|(_, rows)| rows.iter())
}

/// The settings tab, while it's the one showing.
#[derive(Default)]
pub struct Prefs {
    /// The tab showing is the settings, not a folder.
    pub up: bool,
    pub page: usize,
    /// How far down the page is headed, how far it's drawn, and how far it can go.
    pub scroll: f32,
    pub shown: f32,
    pub max: f32,
    /// The row the keyboard is on; none while it's on the list of pages.
    pub focus: Option<usize>,
    /// The keyboard is in use here, so where it is gets a ring round it.
    pub keys: bool,
    /// The focused row has to be brought into view by the next frame, which knows where it is.
    pub reveal: bool,
}

/// Every key the browser answers to, for the F1 sheet.
pub const KEYS: &[(&str, &[(&str, &str)])] = &[
    (
        "Getting around",
        &[
            ("Ctrl+K", "Go to a folder by name"),
            ("Enter", "Open"),
            ("Space", "Preview, as in File Explorer"),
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
            ("F2", "Rename, one or several"),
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
            ("Ctrl+,", "Settings"),
            ("F1", "This list of keys"),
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

/// A number with its thousands marked off: 12,345.
fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, d) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(d);
    }
    out
}

/// How long is left, no more exactly than can be told.
fn time_left(seconds: f64) -> String {
    match seconds.ceil() as u64 {
        0..=5 => "a few seconds left".to_string(),
        s @ 6..=55 => format!("{} seconds left", s.div_ceil(5) * 5),
        56..=90 => "a minute left".to_string(),
        s if s < 3600 => format!("{} minutes left", (s + 30) / 60),
        s if s < 5400 => "an hour left".to_string(),
        s => format!("{} hours left", (s + 1800) / 3600),
    }
}

pub fn now() -> u64 {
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
        // Home is laid out its own way: cards over a list.
        if fileops::is_home(&self.dir) {
            f.view = FilesView::Details;
        }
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
    pub(super) fn transfer(&mut self, sources: Vec<PathBuf>, into: PathBuf, moving: bool) -> Option<usize> {
        self.transfer_cut(sources, into, moving, false)
    }

    /// The same, and with `cut` for files off the clipboard that were cut: those that have been
    /// moved are taken off it afterwards.
    pub(super) fn transfer_cut(&mut self, sources: Vec<PathBuf>, into: PathBuf, moving: bool, cut: bool) -> Option<usize> {
        if sources.is_empty() {
            return None;
        }
        self.typed = false;
        let token = self.next_token();
        // Two at once into one folder can't be told apart afterwards by what turned up in
        // it, so neither is kept for Ctrl+Z.
        // (What View copied itself is known exactly, whatever else is going on.)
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
            Box::new(move |made, windows| {
                if cut {
                    let left: Vec<PathBuf> = from.iter().filter(|p| !has_gone(p)).cloned().collect();
                    if left.len() < from.len() {
                        shell::cut_moved(&from, &left);
                    }
                }
                let sure: Vec<(PathBuf, Stamp)> = made.iter().filter_map(|p| Some((p.clone(), Stamp::of(p)?))).collect();
                if !sure.is_empty() {
                    slot.lock().unwrap().push((token, true, Undo::Copied(sure)));
                }
                // Only what Windows was given needs working out. Something new that looks like a
                // copy of a file View copied itself is somebody else's.
                let marked: Vec<(PathBuf, Stamp)> = if moving { marked } else { marked.into_iter().filter(|(p, _)| windows.contains(p)).collect() };
                if marked.is_empty() {
                    return;
                }
                let Some(mut before) = before else { return };
                before.extend(made.iter().filter_map(|p| p.file_name()).map(|n| n.to_string_lossy().to_lowercase()));
                if let Some(undo) = if moving { moved(&dir, &before, marked) } else { copied(&dir, &before, &marked) } {
                    slot.lock().unwrap().push((token, false, undo));
                }
            })
        });
        let progress = Arc::new(Progress::new());
        if fileops::transfer(self.hwnd, sources, into.clone(), moving, progress.clone(), WM_OPDONE, token, Some(around)) {
            self.inflight.insert(token, (into, alone));
            if !moving {
                self.copying(token, progress);
            }
            return Some(token);
        }
        None
    }

    /// Make a file of the picture or the words on the clipboard, here.
    pub(super) fn paste_as_file(&mut self) {
        let Some(clip) = shell::paste_clip(self.hwnd) else { return self.say("There's nothing to paste") };
        self.typed = false;
        let token = self.next_token();
        let (slot, pasted, dir, hwnd) = (self.outcomes.clone(), self.pasted.clone(), self.dir.clone(), self.hwnd.0 as isize);
        let started = std::thread::Builder::new().name("paste".into()).spawn(move || {
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            }
            match crate::pasted::save(&dir, clip) {
                Ok(path) => {
                    if let Some(stamp) = Stamp::of(&path) {
                        slot.lock().unwrap().push((token, true, Undo::Copied(vec![(path.clone(), stamp)])));
                    }
                    pasted.lock().unwrap().push((token, path));
                }
                Err(e) => *fileops::NOTE.lock().unwrap() = Some((e, true)),
            }
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_OPDONE, WPARAM(token), LPARAM(0));
            }
        });
        if started.is_ok() {
            // Not into the folder for `transfer`'s purposes: what this makes is known exactly.
            self.inflight.insert(token, (PathBuf::new(), true));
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
                Box::new(move |_, _| {
                    let until = filetime_now();
                    let gone: Vec<PathBuf> = sent.into_iter().filter(|p| !p.exists()).collect();
                    if !gone.is_empty() {
                        slot.lock().unwrap().push((token, true, Undo::Deleted(gone, since, until)));
                    }
                })
            })
        });
        // Windows goes through a folder file by file, which takes it a while over thousands of
        // them. Unless it's going to ask first, they're off the list at once all the same; if
        // it turns out any couldn't go, they're back on it when it's done.
        let ask = self.settings.files.confirm_delete;
        let going: HashSet<PathBuf> = if forever || ask { HashSet::new() } else { paths.iter().filter(|p| !fileops::remote(p)).cloned().collect() };
        if fileops::delete(self.hwnd, paths, forever, ask, WM_OPDONE, token, around) {
            self.inflight.insert(token, (PathBuf::new(), true));
            if !going.is_empty() {
                self.going.insert(token, going);
                self.binned = Some((token, self.undo_serial));
                self.without_going();
            }
        }
    }

    /// Whether a file is on its way to the Recycle Bin.
    pub(super) fn is_going(&self, path: &Path) -> bool {
        self.going.values().any(|g| g.contains(path))
    }

    /// The files Ctrl+Z would put back, if the last thing done was to delete them and Windows
    /// is still at it. They've gone from the list, so to whoever is looking that's over.
    fn still_binning(&self) -> Option<usize> {
        let (token, serial) = self.binned?;
        let last = self.going.contains_key(&token) && serial == self.undo_serial && self.inflight.keys().all(|t| *t <= token);
        last.then_some(token)
    }

    /// What Ctrl+Z would take back, for the menus.
    pub(super) fn undo_name(&self) -> Option<&'static str> {
        if self.still_binning().is_some() {
            return Some("Undo delete");
        }
        self.undo.last().map(|u| u.name())
    }

    /// Take what's on its way to the Recycle Bin off the list.
    fn without_going(&mut self) {
        let held = self.held();
        if matches!(self.edit, Some(Edit::Rename { .. })) {
            self.edit = None;
        }
        let items = std::mem::take(&mut self.items);
        let here = self.here;
        for (i, it) in items.into_iter().enumerate() {
            if self.is_going(&it.path) {
                self.here -= (i < here) as usize;
            } else {
                self.items.push(it);
            }
        }
        self.hold(held);
        self.rebuild_rows();
        self.invalidate();
    }

    /// A copy has begun: its progress is shown in the status bar until it's over.
    fn copying(&mut self, token: usize, progress: Arc<Progress>) {
        self.copies.insert(token, progress);
        self.clock();
    }

    fn clock(&self) {
        unsafe {
            SetTimer(Some(self.hwnd), TIMER_COPY, 100, None);
        }
    }

    /// Something is being made: a zip, or what comes out of one.
    fn making(&mut self, token: usize) {
        self.busy.insert(token, true);
        self.making_since.get_or_insert_with(Instant::now);
        self.clock();
    }

    /// Whether there's work whose progress is worth watching.
    pub(super) fn ticking(&self) -> bool {
        !self.copies.is_empty() || self.making_since.is_some()
    }

    /// Show how it's going on the window's button in the taskbar. How far along a zip is
    /// can't be told, only that it's being made, and that only once it's taking a while.
    pub(super) fn show_going(&mut self) {
        let going = match self.copy_news() {
            Some((along, _)) if along > 0.0 => taskbar::Going::Along((along * 100.0) as u8),
            Some(_) => taskbar::Going::Some,
            None if self.making_since.is_some_and(|t| t.elapsed() > Duration::from_secs(1)) => taskbar::Going::Some,
            None => taskbar::Going::Nothing,
        };
        if self.pick.is_none() {
            self.button.show(self.hwnd, going);
        }
    }

    /// How the copies are going, all together, once they've been at it long enough to mention:
    /// how far along from 0 to 1, and in words.
    pub(super) fn copy_news(&self) -> Option<(f32, String)> {
        let going: Vec<&Arc<Progress>> = self.copies.values().filter(|p| !p.handed_over.load(Ordering::Relaxed) && p.since.elapsed() > Duration::from_millis(400)).collect();
        let since = going.iter().map(|p| p.since).min()?;
        if going.iter().any(|p| p.stopped()) {
            return Some((0.0, "Stopping…".to_string()));
        }
        if !going.iter().all(|p| p.counted.load(Ordering::Relaxed)) {
            return Some((0.0, "Getting ready to copy…".to_string()));
        }
        let sum = |n: fn(&Progress) -> &AtomicU64| going.iter().map(|p| n(p).load(Ordering::Relaxed)).sum::<u64>();
        let (files, all, bytes, all_bytes) = (sum(|p| &p.files), sum(|p| &p.all_files), sum(|p| &p.bytes), sum(|p| &p.all_bytes));
        let (done, whole) = going.iter().map(|p| p.work()).fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
        let along = (done as f64 / whole.max(1) as f64).clamp(0.0, 1.0);
        let mut says = if all == 1 { "Copying".to_string() } else { format!("Copying {} of {}", thousands((files + 1).min(all)), thousands(all)) };
        // For files that amount to little, how many there are says it all.
        if all_bytes >= 10 << 20 {
            says.push_str(&format!("  ·  {} of {}", fileops::size_text(bytes.min(all_bytes)), fileops::size_text(all_bytes)));
        }
        let taken = since.elapsed().as_secs_f64();
        if taken > 3.0 && along > 0.02 {
            says.push_str(&format!("  ·  {}", time_left(taken * (1.0 - along) / along)));
        }
        Some((along as f32, says))
    }

    pub(super) fn stop_copies(&mut self) {
        for p in self.copies.values() {
            p.stop();
        }
        self.invalidate();
    }

    /// Whether anything is being done with files: copied, moved, deleted, zipped, extracted or
    /// put back.
    fn working(&self) -> bool {
        !self.inflight.is_empty() || !self.busy.is_empty()
    }

    /// The window has been closed: true if there's work to finish first. The window goes at
    /// once all the same, with everything it had going for show, and the process ends when the
    /// last of the work is done. Ending it in Task Manager stops the work.
    pub(super) fn finishing(&mut self) -> bool {
        if self.telling {
            return true;
        }
        if !self.working() {
            return false;
        }
        if !self.closing {
            self.closing = true;
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            // The viewers in the pane are stopped here. One that won't go is asked again at
            // the very end.
            self.pane_end();
            self.pane_stop();
            self.watcher = None;
            // No longer one of the windows Windows knows to be showing this folder.
            self.shell = None;
            self.search.forget();
            // A program that opened this as its dialog has its answer: it needn't wait.
            if let Some(pick) = &self.pick {
                pick.release();
            }
        }
        true
    }

    /// Something else is on the clipboard: which files are drawn as cut may have changed. Read
    /// off this thread, since the program they were cut in may be slow to hand them over.
    pub(super) fn clip_changed(&mut self) {
        self.cut_round += 1;
        let (slot, hwnd, round) = (self.cut_read.clone(), self.hwnd.0 as isize, self.cut_round);
        let _ = std::thread::Builder::new().name("cut".into()).spawn(move || {
            // Tried once more, later, if some program had it open the whole time. After that,
            // what's known stands.
            let again = || {
                std::thread::sleep(std::time::Duration::from_secs(5));
                shell::cut_files()
            };
            let Some(paths) = shell::cut_files().or_else(again) else { return };
            let cut = paths.iter().map(|p| p.to_string_lossy().to_lowercase()).collect();
            let mut slot = slot.lock().unwrap();
            // A later change has been read already: that's the one that counts.
            if slot.0 > round {
                return;
            }
            *slot = (round, Some(cut));
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_CUT, WPARAM(0), LPARAM(0));
            }
        });
    }

    pub(super) fn cut_read(&mut self) {
        let read = self.cut_read.lock().unwrap().1.take();
        if let Some(cut) = read.filter(|cut| *cut != self.cut) {
            self.cut = cut;
            self.invalidate();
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
        let making = self.busy.remove(&token).unwrap_or(false);
        self.cut_pasted.remove(&token);
        self.copies.remove(&token);
        self.going.remove(&token);
        if !self.busy.values().any(|&making| making) {
            self.making_since = None;
        }
        self.show_going();
        let sent = self.sent.remove(&token);
        let pasted = {
            let mut pasted = self.pasted.lock().unwrap();
            pasted.iter().position(|(t, _)| *t == token).map(|i| pasted.remove(i).1)
        };
        let (mine, others): (Vec<_>, Vec<_>) = std::mem::take(&mut *self.outcomes.lock().unwrap()).into_iter().partition(|(of, ..)| *of == token);
        self.outcomes.lock().unwrap().extend(others);
        // What View copied and what Windows did of the same copy are taken back together.
        let mut done: Option<Undo> = None;
        for (_, sure, undo) in mine {
            if sure || alone {
                done = Some(match (done, undo) {
                    (Some(Undo::Copied(mut all)), Undo::Copied(more)) => {
                        all.extend(more);
                        Undo::Copied(all)
                    }
                    (_, undo) => undo,
                });
            }
        }
        let back = self.back_after.take_if(|t| *t == token).is_some();
        // Files sent to a folder that isn't showing: that they've got there is worth a word.
        if let (Some(place), Some(undo), false) = (sent, &done, self.closing) {
            let (n, how) = match undo {
                Undo::Copied(all) => (all.len(), "Copied"),
                Undo::Moved(all) => (all.len(), "Moved"),
                _ => (0, ""),
            };
            if n > 0 {
                self.say(&format!("{how} {} to {place}", if n == 1 { "1 item".to_string() } else { format!("{n} items") }));
            }
        }
        // What was pasted is picked out, ready for a better name than it was given.
        if let Some(path) = pasted.filter(|p| !self.closing && self.edit.is_none() && self.sheet.is_none() && p.parent() == Some(self.dir.as_path())) {
            self.clear_filter();
            self.select_after = path.file_name().map(|n| n.to_string_lossy().into_owned());
            self.rename_after = true;
        }
        if let Some(undo) = done.take_if(|_| back) {
            // Ctrl+Z was pressed while this was going on. It's this that's taken back, whatever
            // has been done since.
            self.take_back(undo);
        }
        if let Some(undo) = done {
            // Not `did`: a search typed while this was going on is still the last thing done.
            self.record(undo);
            // One that was deleted after this, and is still on its way, is still the last.
            if let Some((_, serial)) = self.binned.as_mut().filter(|(t, _)| *t > token) {
                *serial = self.undo_serial;
            }
        }
        let note = fileops::NOTE.lock().unwrap().take();
        if let Some((note, wrong)) = note {
            if !self.closing {
                self.say(&note);
            } else if wrong {
                // There's no window to say it in any more, and it shouldn't go unsaid.
                let (text, title) = (Wide::new(&note), Wide::new("View"));
                let nested = std::mem::replace(&mut self.telling, true);
                unsafe { MessageBoxW(None, text.pcwstr(), title.pcwstr(), MB_OK | MB_ICONWARNING | MB_SETFOREGROUND) };
                self.telling = nested;
            }
        }
        if self.closing && !self.working() {
            unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        // What a zip or an extraction made is selected once it's there, by the name it really
        // got, and only if the folder it's in is the one showing.
        if let Some(made) = fileops::take_made(self.hwnd, token) {
            if making && !self.closing && made.parent() == Some(self.dir.as_path()) {
                self.select_after = made.file_name().map(|n| n.to_string_lossy().into_owned());
            }
        }
    }

    pub(super) fn undo(&mut self) {
        // Files that are still on their way to the bin can't be taken out of it yet. What was
        // done before them isn't undone in their place.
        if self.back_after.is_some() || self.still_binning().is_some() {
            self.back_after = self.back_after.or(self.still_binning());
            return self.say("Putting them back…");
        }
        let Some(u) = self.undo.pop() else { return self.say("Nothing to undo") };
        self.undo_serial += 1;
        self.take_back(u);
    }

    fn take_back(&mut self, u: Undo) {
        match u {
            Undo::Renamed(pairs) => {
                // Only the very thing that was renamed, and never onto something that has
                // taken the old name since.
                let back = pairs.iter().rev().filter(|(was, is, stamp)| stamp.is(is) && fileops::rename_new(is, was).is_ok()).count();
                self.select_after = pairs.first().and_then(|(was, ..)| was.file_name()).map(|n| n.to_string_lossy().into_owned());
                self.say(if back == pairs.len() { if pairs.len() == 1 { "Undone: the old name is back" } else { "Undone: the old names are back" } } else { "Not every name could be put back" });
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
                    let token = self.next_token();
                    if fileops::transfer(self.hwnd, files, home, true, Arc::new(Progress::new()), WM_OPDONE, token, None) {
                        self.busy.insert(token, false);
                    }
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
                let token = self.next_token();
                if fileops::delete(self.hwnd, there.into_iter().map(|(p, _)| p).collect(), false, ask, WM_OPDONE, token, None) {
                    self.busy.insert(token, false);
                }
                if !ask {
                    self.say("Undone: the copies are in the Recycle Bin");
                }
            }
            Undo::Deleted(paths, since, until) => {
                let token = self.next_token();
                if fileops::restore(self.hwnd, paths, since, until, WM_OPDONE, token) {
                    self.busy.insert(token, false);
                }
            }
        }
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
        let token = self.next_token();
        match fileops::zip(self.hwnd, dir, names, out, WM_OPDONE, token) {
            Ok(()) => {
                self.making(token);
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
        let token = self.next_token();
        match fileops::unzip(self.hwnd, archive, folder.clone(), !own_folder, WM_OPDONE, token) {
            Ok(()) => {
                self.making(token);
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
            self.pins_changed();
        }
    }

    pub(super) fn unpin(&mut self, dir: &Path) {
        let key = dir.to_string_lossy().to_lowercase();
        self.settings.files.pins.retain(|p| p.to_lowercase() != key);
        self.save();
        self.pins_changed();
    }

    /// Home lists the pinned folders, so it's read again when they change.
    fn pins_changed(&mut self) {
        self.relist_home();
    }

    /// Files were opened from here: Home lists them, newest first, the next time it's read.
    pub(super) fn note_opened(&mut self, files: &[PathBuf]) {
        if files.is_empty() {
            return;
        }
        // A viewer that comes up on one of these will ask what else is listed with it.
        self.just_opened.extend(files.iter().map(|f| (f.clone(), Instant::now())));
        // The first of several is the one listed first.
        for path in files.iter().rev() {
            self.settings.files.opened(&path.to_string_lossy(), now());
        }
        self.save();
    }

    /// Forget what was opened. Windows' own list isn't touched: Home just stops going back
    /// that far in it.
    pub(super) fn clear_recent(&mut self) {
        self.settings.files.clear_recent(now());
        self.save();
    }

    /// For a picker: the folders open in View's windows, the window in front's first. Not those
    /// the sidebar has already, and no more than a handful.
    pub(super) fn open_folders(&self) -> Vec<PathBuf> {
        if self.open_dirs.is_empty() {
            return Vec::new();
        }
        let key = |p: &Path| p.to_string_lossy().trim_end_matches('\\').to_lowercase();
        let mut seen: HashSet<String> = self.places.iter().map(|p| key(&p.path)).chain(self.pins().iter().map(|p| key(p))).chain(self.drives.iter().map(|d| key(&d.root))).collect();
        self.open_dirs.iter().flat_map(|(_, dirs)| dirs).filter(|d| seen.insert(key(d))).take(6).cloned().collect()
    }

    /// The sidebar's rows from the top down, with where each goes: for the keyboard.
    pub(super) fn side_targets(&self) -> Vec<(Hit, PathBuf)> {
        let mut out: Vec<(Hit, PathBuf)> = self.places.iter().enumerate().map(|(i, p)| (Hit::Place(i), p.path.clone())).collect();
        out.extend(self.open_folders().into_iter().enumerate().map(|(i, p)| (Hit::Open(i), p)));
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

    // ---- The settings tab ----

    /// Show the settings: in the tab they're already in, or a new one beside this.
    pub(super) fn open_settings(&mut self) {
        self.sheet = None;
        if self.prefs.up {
            return self.invalidate();
        }
        if let Some(at) = self.tabs.iter().position(|t| t.settings) {
            return self.switch_tab(at);
        }
        if self.tabs.len() >= self.tabs_fit() {
            return self.say("There's no room for another tab");
        }
        let at = self.tab + 1;
        self.tabs.insert(at, Tab { settings: true, ..Tab::default() });
        self.switch_tab(at);
    }

    /// The tab showing is the settings now: the folder that was showing is let go of, down to
    /// what was being read, watched, searched for and counted in it.
    pub(super) fn park(&mut self) {
        self.generation += 1;
        self.items.clear();
        self.rows.clear();
        self.groups.clear();
        self.selected.clear();
        self.focus = None;
        self.anchor = None;
        self.filter = Field::new(200);
        self.edit = None;
        self.error = None;
        self.select_after = None;
        self.scroll_after = None;
        self.rename_after = false;
        self.file_icons.clear();
        self.icon_asked.clear();
        self.loading = false;
        self.loading_shown = false;
        self.searching = false;
        self.here = 0;
        self.search.cancel();
        self.search.forget();
        self.finding = None;
        self.sought.clear();
        self.found_fresh.clear();
        self.found_total = 0;
        self.own_engine = false;
        self.arriving = false;
        self.arrive = None;
        self.side_focus = None;
        self.search_lit = false;
        self.forget_sizes();
        self.watcher = None;
        self.dir = PathBuf::new();
        self.scroll = 0.0;
        self.scroll_shown = 0.0;
        self.hover = None;
        self.press = None;
        // No folder is showing, so the layout in hand is the one folders open with.
        let f = &mut self.settings.files;
        (f.view, f.sort, f.descending) = (self.look.view, self.look.sort, self.look.descending);
        self.prefs = Prefs { up: true, page: self.prefs.page, ..Prefs::default() };
        unsafe {
            let _ = SetWindowTextW(self.hwnd, windows::core::w!("Settings - View"));
        }
        self.shell_sync();
    }

    /// What a list of answers offers, and which of them is chosen.
    pub(super) fn choice(&self, c: Choice) -> (&'static [&'static str], usize) {
        match c {
            Choice::View => (&["Details", "Grid"], (self.look.view == FilesView::Grid) as usize),
            Choice::Sort => (
                &["Name", "Date modified", "Type", "Size"],
                match self.look.sort {
                    FilesSort::Name => 0,
                    FilesSort::Modified => 1,
                    FilesSort::Kind => 2,
                    FilesSort::Size => 3,
                },
            ),
            Choice::Order => (&["Ascending", "Descending"], self.look.descending as usize),
            Choice::FoldersFirst => (
                &["Always", "When sorted by name", "Never"],
                match self.settings.files.folders_first {
                    FoldersFirst::Always => 0,
                    FoldersFirst::ByName => 1,
                    FoldersFirst::Never => 2,
                },
            ),
            Choice::Groups => (
                &["Off", "Today, yesterday, last week…", "Each day"],
                match self.settings.files.group_dates {
                    DateGroups::Off => 0,
                    DateGroups::Periods => 1,
                    DateGroups::Days => 2,
                },
            ),
            // The wheel can leave it between two of these: the nearer one is named.
            Choice::Thumb => (&["Small", "Medium", "Large", "Extra large"], THUMBS.iter().enumerate().min_by_key(|(_, t)| t.abs_diff(self.settings.files.thumb)).map_or(1, |(i, _)| i)),
        }
    }

    pub(super) fn choose(&mut self, c: Choice, picked: usize) {
        match c {
            Choice::View => self.look.view = if picked == 1 { FilesView::Grid } else { FilesView::Details },
            Choice::Sort => {
                let key = [FilesSort::Name, FilesSort::Modified, FilesSort::Kind, FilesSort::Size][picked.min(3)];
                if key != self.look.sort {
                    // Newest and biggest first is what those two are sorted for.
                    self.look.descending = matches!(key, FilesSort::Modified | FilesSort::Size);
                }
                self.look.sort = key;
            }
            Choice::Order => self.look.descending = picked == 1,
            Choice::FoldersFirst => self.settings.files.folders_first = [FoldersFirst::Always, FoldersFirst::ByName, FoldersFirst::Never][picked.min(2)],
            Choice::Groups => self.settings.files.group_dates = [DateGroups::Off, DateGroups::Periods, DateGroups::Days][picked.min(2)],
            Choice::Thumb => self.settings.files.thumb = THUMBS[picked.min(THUMBS.len() - 1)],
        }
        let f = &mut self.settings.files;
        (f.view, f.sort, f.descending) = (self.look.view, self.look.sort, self.look.descending);
        self.save();
        self.invalidate();
    }

    /// The answers to pick from, in a menu hanging from the row's button.
    pub(super) fn choice_menu(&mut self, c: Choice) {
        let Some(&(r, _)) = self.hits.iter().find(|(_, h)| *h == Hit::Choice(c)) else { return };
        let (names, now) = self.choice(c);
        let entries: Vec<Entry> = names.iter().enumerate().map(|(i, name)| Entry::Item { label: name.to_string(), key: "", cmd: Cmd::Files(Act::Choose(c, i as u8)), mark: if i == now { Mark::Dot } else { Mark::None }, enabled: true }).collect();
        let mut pt = POINT { x: r.right as i32, y: r.bottom as i32 + (4.0 * self.scale()) as i32 };
        unsafe {
            let _ = ClientToScreen(self.hwnd, &mut pt);
        }
        self.popup(&entries, pt.x, pt.y, true, false);
    }

    /// Whether a row's button has anything to do.
    pub(super) fn can_push(&self, p: Push) -> bool {
        match p {
            Push::ForgetViews => !self.settings.files.folders.is_empty(),
            Push::Update => self.update.button().1,
            Push::Report => true,
        }
    }

    pub(super) fn push(&mut self, p: Push) {
        if !self.can_push(p) {
            return;
        }
        match p {
            Push::ForgetViews => {
                self.settings.files.folders.clear();
                self.save();
                self.say("Every folder opens the usual way again");
            }
            // The row says how it's going, so there's nothing more to say here.
            Push::Update => {
                if let crate::update::Press::Install = self.update.press(self.hwnd) {
                    self.install_update();
                }
                self.invalidate();
            }
            Push::Report => shell::report_problem(),
        }
    }

    /// What a row's button says, where that depends on how things stand.
    pub(super) fn push_says(&self, p: Push, says: &'static str) -> &'static str {
        match p {
            Push::Update => self.update.button().0,
            Push::ForgetViews | Push::Report => says,
        }
    }

    /// Put the new version in now, and have it open the browser again on the folder beside the
    /// settings.
    fn install_update(&mut self) {
        // Setup would have to wait for it.
        if self.working() {
            return self.say("There's still work going on with files. Try again when that's done.");
        }
        self.save();
        let folder = |t: &Tab| (!t.settings && !fileops::is_home(&t.dir) && !t.dir.as_os_str().is_empty()).then(|| t.dir.clone());
        let reopen = if self.prefs.up { self.tabs[..self.tab].iter().rev().chain(&self.tabs[self.tab..]).find_map(folder) } else { Some(self.dir.clone()).filter(|d| !fileops::is_home(d)) };
        match self.update.install_now(reopen.as_deref(), true) {
            // The portable copy has started its new version: this one goes.
            Ok(true) => unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            },
            // Setup closes this window itself, in a moment.
            Ok(false) => {}
            Err(error) => self.say(&error),
        }
    }

    /// News of a new version. The About page shows it as it comes; anywhere else it's said.
    pub(super) fn update_news(&mut self, news: usize) {
        let line = self.update.on_message(news);
        let there = self.prefs.up && page_rows(self.prefs.page).any(|(ctl, ..)| matches!(ctl, Ctl::Push(Push::Update, _)));
        if let Some(line) = line.filter(|_| !there) {
            match self.update.elsewhere().map(str::to_string) {
                Some(version) => self.say(&format!("View {version} is out. Settings has it, under About.")),
                None => self.say(&line),
            }
        }
        self.invalidate();
    }

    /// What a row says under its name, where that depends on how things stand.
    pub(super) fn row_hint(&self, ctl: Ctl, hint: &'static str) -> std::borrow::Cow<'static, str> {
        match ctl {
            Ctl::Push(Push::ForgetViews, _) => match self.settings.files.folders.len() {
                0 => "No folder has a view of its own.".into(),
                1 => "1 folder has a view of its own.".into(),
                n => format!("{n} folders have a view of their own.").into(),
            },
            Ctl::Push(Push::Update, _) => self.update.status().into(),
            Ctl::Push(Push::Report, _) => view_core::report::hint(crate::update::CURRENT, util::windows_name()).into(),
            _ => hint.into(),
        }
    }

    /// Do what a settings row is for: flip its switch, show its list, press its button.
    pub(super) fn use_row(&mut self, ctl: Ctl) {
        match ctl {
            Ctl::Switch(opt) => self.flip(opt),
            Ctl::Choice(c) => self.choice_menu(c),
            Ctl::Push(p, _) => self.push(p),
        }
    }

    /// A key, with the settings showing. The arrows go down the rows of a page; left of them is
    /// the list of pages, where the arrows go from page to page.
    pub(super) fn prefs_key(&mut self, key: VIRTUAL_KEY, ctrl: bool, shift: bool) -> bool {
        let rows = page_rows(self.prefs.page).count();
        let page_h = (self.client_size().1 * 0.8).round();
        let was = (self.prefs.page, self.prefs.focus);
        match key {
            VK_T if ctrl && shift => self.act(Act::ReopenTab),
            VK_T if ctrl => self.act(Act::NewTab),
            VK_W if ctrl => self.act(Act::CloseTab(self.tab)),
            VK_N if ctrl && !shift => self.act(Act::NewWindow),
            VK_TAB if ctrl => self.act(Act::NextTab(!shift)),
            VIRTUAL_KEY(n @ 0x31..=0x39) if ctrl && !shift => self.act(Act::GoTab(if n == 0x39 { usize::MAX } else { (n - 0x31) as usize })),
            VK_OEM_COMMA if ctrl => {}
            VK_F1 => self.act(Act::Keys),
            VK_K if ctrl => self.act(Act::Jump),
            // Esc puts the settings away, unless they're all the window has.
            VK_ESCAPE if self.tabs.len() > 1 => self.act(Act::CloseTab(self.tab)),
            VK_NEXT => self.prefs.scroll = (self.prefs.scroll + page_h).min(self.prefs.max),
            VK_PRIOR => self.prefs.scroll = (self.prefs.scroll - page_h).max(0.0),
            _ if ctrl => return false,
            VK_DOWN | VK_UP | VK_HOME | VK_END => {
                let down = matches!(key, VK_DOWN | VK_END);
                let far = matches!(key, VK_HOME | VK_END);
                match self.prefs.focus {
                    Some(at) if rows > 0 => self.prefs.focus = Some(if far { if down { rows - 1 } else { 0 } } else if down { (at + 1).min(rows - 1) } else { at.saturating_sub(1) }),
                    _ => {
                        let last = PAGES.len() - 1;
                        let at = self.prefs.page;
                        self.prefs.page = if far { if down { last } else { 0 } } else if down { (at + 1).min(last) } else { at.saturating_sub(1) };
                        self.prefs.focus = None;
                    }
                }
            }
            VK_RIGHT | VK_TAB if self.prefs.focus.is_none() => {
                if rows > 0 {
                    self.prefs.focus = Some(0);
                }
            }
            VK_LEFT | VK_TAB => self.prefs.focus = None,
            VK_RETURN | VK_SPACE => match self.prefs.focus.and_then(|at| page_rows(self.prefs.page).nth(at)) {
                Some(&(ctl, ..)) => {
                    self.prefs.keys = true;
                    self.eat_char = true;
                    self.use_row(ctl);
                    return true;
                }
                None if rows > 0 => self.prefs.focus = Some(0),
                None => {}
            },
            _ => return false,
        }
        if !self.prefs.up {
            return true; // a key that left the settings
        }
        if matches!(key, VK_DOWN | VK_UP | VK_HOME | VK_END | VK_LEFT | VK_RIGHT | VK_TAB | VK_RETURN | VK_SPACE) {
            self.prefs.keys = true;
            self.prefs.reveal = self.prefs.focus.is_some();
        }
        if self.prefs.page != was.0 {
            (self.prefs.scroll, self.prefs.shown) = (0.0, 0.0);
        }
        self.eat_char = true;
        self.invalidate();
        true
    }

    // ---- The switches ----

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
            Opt::KeepNames => f.keep_names,
            Opt::ShowDate => f.show_date,
            Opt::ShowType => f.show_type,
            Opt::ShowSize => f.show_size,
            Opt::Preview => f.preview,
            Opt::Folders => self.folders_ours,
            Opt::WinE => self.win_e_ours,
            Opt::Dialogs => self.dialogs_ours,
            Opt::SpacePreview => self.space_on,
            Opt::AutoUpdate => self.settings.check_updates,
            Opt::NewWindows => f.new_windows,
        }
    }

    pub(super) fn flip(&mut self, o: Opt) {
        let on = !self.opt(o);
        // Not one of View's own settings: it's kept by Windows, for every program.
        if o == Opt::Folders {
            // A portable copy can be moved or deleted, and then no folder would open at all.
            if on && crate::util::is_portable() {
                return self.say("Only an installed View can open Windows' folders");
            }
            crate::filetypes::take_folders(on);
            self.folders_ours = crate::filetypes::folders_ours();
            self.shell_sync();
            return self.invalidate();
        }
        if o == Opt::WinE {
            if on && crate::util::is_portable() {
                return self.say("Only an installed View can take Win+E");
            }
            crate::filetypes::take_win_e(on);
            self.win_e_ours = crate::filetypes::win_e_ours();
            return self.invalidate();
        }
        // Nor is this one: it's which library Windows gives a program that asks for a dialog.
        if o == Opt::Dialogs {
            if on && !crate::filetypes::dialogs_possible() {
                return self.say("Only an installed View can show other apps' dialogs");
            }
            if !crate::filetypes::take_dialogs(on) && on {
                self.say("Windows wouldn't let View take the dialogs");
            }
            self.dialogs_ours = crate::filetypes::dialogs_ours();
            return self.invalidate();
        }
        // Kept by Windows as well, among what starts at sign-in.
        if o == Opt::SpacePreview {
            if !crate::spacebar::set_enabled(on) {
                self.say("Couldn't change that. Try again.");
            }
            self.space_on = crate::spacebar::enabled();
            return self.invalidate();
        }
        // This one is the viewer's as well as the browser's.
        if o == Opt::AutoUpdate {
            if !crate::update::want(on) {
                return self.say("Couldn't save that. Try again.");
            }
            self.settings.check_updates = on;
            return self.invalidate();
        }
        let f = &mut self.settings.files;
        match o {
            Opt::SingleClick => f.single_click = on,
            Opt::NewTabHome => f.new_tab_home = on,
            Opt::Extensions => f.extensions = on,
            // With a folder showing there's more to it: the folder is read again.
            Opt::Hidden if !self.prefs.up => return self.act(Act::Hidden),
            Opt::Hidden => f.hidden = on,
            Opt::Compact => f.compact = on,
            Opt::FolderSizes => {
                f.folder_sizes = on;
                if !on {
                    self.forget_sizes();
                } else if !self.prefs.up {
                    self.size_folders();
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
            Opt::KeepNames => {
                f.keep_names = on;
                self.search.remember(on);
                if !on {
                    crate::search::Search::forget_kept();
                }
            }
            Opt::ShowDate => f.show_date = on,
            Opt::ShowType => f.show_type = on,
            Opt::ShowSize => f.show_size = on,
            Opt::Preview => f.preview = on,
            Opt::NewWindows => f.new_windows = on,
            Opt::Folders | Opt::WinE | Opt::Dialogs | Opt::SpacePreview | Opt::AutoUpdate => {}
        }
        // What's set in the settings is kept there and then, not only when the window
        // closes: it would be lost if the window never got to.
        if self.prefs.up {
            self.save();
        }
        self.invalidate();
    }

    pub(super) fn show_sheet(&mut self, sheet: Option<Sheet>) {
        self.sheet = sheet;
        self.sheet_scroll = 0.0;
        if sheet != Some(Sheet::Rename) {
            self.batch = None;
        }
        // Put away, the box for choosing a folder sends nothing anywhere: not when a path
        // that was still being looked up is found, either.
        if sheet != Some(Sheet::Go) {
            self.jump_drop();
        }
        self.edit = None;
        self.hover = None;
        self.invalidate();
    }
}

/// Whether a file that was somewhere no longer is, rather than being out of reach on a disk
/// that's been unplugged. The folder it was in may have gone too.
fn has_gone(path: &Path) -> bool {
    let missing = |p: &Path| std::fs::symlink_metadata(p).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
    missing(path) && path.ancestors().last().is_some_and(|root| std::fs::symlink_metadata(root).is_ok())
}

#[cfg(test)]
mod tests {
    use super::{Ctl, PAGES, Push, Stamp, Undo, copied, copy_of, drop_moves, moved, page_rows, thousands, time_left};
    use std::collections::HashSet;

    #[test]
    fn each_setting_is_on_one_page_and_only_the_keys_page_has_no_rows() {
        let mut seen = Vec::new();
        for (page, (name, _, groups)) in PAGES.iter().enumerate() {
            assert_eq!(page_rows(page).count(), groups.iter().map(|(_, rows)| rows.len()).sum::<usize>());
            assert_eq!(groups.is_empty(), *name == "Keyboard", "{name}");
            for &(ctl, title, _) in page_rows(page) {
                assert!(!title.is_empty());
                // A button is known by what it does, whatever it says.
                let ctl = match ctl {
                    Ctl::Push(push, _) => Ctl::Push(push, ""),
                    other => other,
                };
                assert!(!seen.contains(&ctl), "{title} is there twice");
                seen.push(ctl);
            }
        }
        assert_eq!(page_rows(PAGES.len()).count(), 0);
    }

    /// It's where the version is, on a page called About, so that it's easy to find.
    #[test]
    fn a_problem_is_reported_from_the_page_with_the_version() {
        let about = PAGES.iter().position(|(name, ..)| *name == "About").expect("no About page");
        let has = |push: Push| page_rows(about).any(|(ctl, ..)| matches!(ctl, Ctl::Push(p, _) if *p == push));
        assert!(has(Push::Update) && has(Push::Report));
        assert!(page_rows(about).any(|(_, title, _)| *title == "Report a problem"));
    }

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
    fn progress_is_put_in_plain_words() {
        assert_eq!([0, 999, 1000, 1234567].map(thousands), ["0", "999", "1,000", "1,234,567"]);
        assert_eq!([0.2, 11.0, 54.0, 60.0, 100.0, 3599.0, 4000.0, 8000.0].map(time_left), ["a few seconds left", "15 seconds left", "55 seconds left", "a minute left", "2 minutes left", "60 minutes left", "an hour left", "2 hours left"]);
    }
}
