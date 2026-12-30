//! The file browser: `view.exe --files [folder]`, or `view.exe <folder>`. A window of its own,
//! drawn the way the rest of View is (Direct2D, Geist), meant to be what File Explorer isn't:
//! up at once, and never waiting on anything. Folders are read on a thread of their own, icons
//! come from the file's extension rather than the file, and thumbnails are only made in the grid.
//!
//! Nothing waits to move, either: scrolling, highlights and a folder's arrival are eased over a
//! few frames, and stop being so when Windows' own animations are turned off.
//!
//! Typing searches: the folder's own files at once, then the folders below it (`search.rs`),
//! listed after them with where each one is. Enter opens with Windows' default app; Space shows the file in
//! View. Copying, moving and deleting go through the shell (see `fileops.rs`), so they behave
//! as they do in Explorer.
//!
//! The drawing is in `files_draw.rs`.

use crate::cmd::Cmd;
use crate::gfx::{Gpu, Texture, rect};
use crate::popup::{Entry, Mark};
use crate::text::{Align, Text};
use crate::theme::{self, Palette, Rgb};
use crate::util::{self, Wide};
use crate::{fileops, shell};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};
use view_core::field::Field;
use view_core::picture::Bitmap;
use view_core::settings::{DateGroups, FilesSort, FilesView, Placement, Settings};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct3D11::ID3D11Device;
use windows::Win32::Graphics::DirectWrite::IDWriteTextLayout;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::PCWSTR;

#[path = "files_draw.rs"]
mod draw;
#[path = "files_group.rs"]
mod group;
#[path = "files_more.rs"]
mod more;
#[path = "files_pane.rs"]
mod pane;
#[path = "files_pick.rs"]
mod picking;
#[path = "files_go.rs"]
mod going;
#[path = "files_rename.rs"]
mod renaming;
#[path = "files_taskbar.rs"]
mod taskbar;

use more::{Choice, Opt, Push, Sheet, Stamp, Undo};

pub const CLASS: &str = "View.Files";
/// The preview pane: the viewer's window inside the browser's.
pub const PANE_CLASS: &str = "View.Pane";
/// From the preview pane's process: its window is up, and this is it.
pub const WM_PANE: u32 = WM_APP + 27;
/// What Windows knows about the file in the pane has been read.
const WM_PANEINFO: u32 = WM_APP + 28;
/// A folder's size has been worked out.
const WM_SIZES: u32 = WM_APP + 29;
/// Another program wants a file picked out in the folder showing ("Show in folder"): the
/// flags it asked with, and a boxed `PathBuf` to take.
const WM_SHELLSELECT: u32 = WM_APP + 33;
/// Another View window has handed this one a folder to show: `link_waiting` says which.
const WM_LINKED: u32 = WM_APP + 34;
/// Something the Ctrl+K box was waiting to know has come.
const WM_JUMP: u32 = WM_APP + 35;
/// Windows' permission box has been answered: the error code if no window came of it, else 0.
const WM_ADMIN: u32 = WM_APP + 37;

/// The colour behind the files, which the preview pane takes too.
pub fn content_colour(p: &Palette) -> Rgb {
    Colors::new(p).content
}

/// A folder has been read.
const WM_LISTED: u32 = WM_APP + 20;
/// Something in the folder changed on disk.
const WM_CHANGED: u32 = WM_APP + 21;
/// Icons read from files are ready.
const WM_ICONS: u32 = WM_APP + 22;
/// The list of drives is ready.
const WM_DRIVES: u32 = WM_APP + 23;
/// A copy, move or delete has finished.
const WM_OPDONE: u32 = WM_APP + 24;
/// Which files on the clipboard have been cut has been read.
const WM_CUT: u32 = WM_APP + 36;
/// The search has found some more.
const WM_FOUND: u32 = WM_APP + 25;

/// Read the folder again, a moment after it last changed.
const TIMER_RELIST: usize = 1;
/// Say "Loading" if the folder is taking a while.
const TIMER_LOADING: usize = 2;
/// Take the message in the status bar away.
const TIMER_TOAST: usize = 3;
/// Let go of what the search read, once it's gone unused for a while.
const TIMER_FORGET: usize = 4;
/// The selection has rested: show it in the preview pane.
const TIMER_PANE: usize = 5;
/// Once a second while the preview pane's viewer is running: is it still there, and answering?
const TIMER_WATCH: usize = 6;
/// While the preview window is up: keep it on what's selected, and notice when it's gone.
const TIMER_PEEK: usize = 7;
/// A file in view has changed: its thumbnail is made again once it's been left alone.
const TIMER_THUMBS: usize = 8;
/// Once, a little after the window opens: look for a new version of View.
const TIMER_UPDATE: usize = 9;
/// While files are being copied: show how it's going.
const TIMER_COPY: usize = 10;

// Sizes in DIPs.
const TABS: f32 = 38.0;
const TOOLBAR: f32 = 50.0;
const SIDEBAR: f32 = 220.0;
const HEADER: f32 = 32.0;
const ROW: f32 = 32.0;
const STATUS: f32 = 28.0;

/// What the browser can be asked to do, from a key, a click or a menu.
/// What the menu on one of the sidebar's places offers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    Open,
    Tab,
    Window,
    CopyPath,
    Terminal,
    Explorer,
    Properties,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Act {
    Open,
    /// Show the file in View.
    Preview,
    OpenWith,
    Cut,
    Copy,
    Paste,
    CopyPath,
    Rename,
    /// To the Recycle Bin, or with `true` for good.
    Delete(bool),
    Properties,
    NewFolder,
    Refresh,
    Sort(FilesSort),
    /// Split a folder sorted by date under headings, or stop.
    Groups(DateGroups),
    Layout(FilesView),
    Hidden,
    Terminal,
    Explorer,
    NewWindow,
    SelectAll,
    Back,
    Forward,
    Up,
    EditPath,
    ClearFilter,
    /// Go to the folder a file found by searching is in.
    Reveal,
    /// Another tab on the folder that's open.
    NewTab,
    /// The selected folders, each in a tab of its own.
    OpenInTab,
    CloseTab(usize),
    /// Every tab but this one.
    CloseOthers(usize),
    /// The tab after the one showing, or with `false` the one before.
    NextTab(bool),
    /// The tab at this place along the strip.
    GoTab(usize),
    ReopenTab,
    /// With one of the apps Windows suggests for the file, by its place in the list.
    OpenWithApp(usize),
    NewText,
    Zip,
    /// Take an archive apart: here, or with `true` into a folder of its own.
    Unzip(bool),
    CopyName,
    Shortcut,
    /// Put the selected folders, or the one showing, in the sidebar.
    Pin,
    Unpin(usize),
    UnpinSelected,
    /// Empty Home's list of what was opened lately.
    ClearRecent,
    /// From the menu on one of the sidebar's places: done to that place.
    Side(Side),
    Wallpaper,
    /// A quarter turn: clockwise, or with `false` the other way.
    Rotate(bool),
    /// Windows' own menu, with what other apps have added to it.
    ShellMenu,
    Undo,
    Duplicate,
    Invert,
    ThumbSize(u32),
    /// Show or hide a column of the details view: 0 the date, 1 the type, 2 the size.
    Column(u8),
    Compact,
    /// Make this folder's layout the one every folder opens with.
    Everywhere,
    /// The preview pane.
    Pane,
    /// While picking a file for another program: show this one of the kinds it offers.
    PickKind(usize),
    /// The settings, in a tab of their own.
    Options,
    /// One of a setting's answers, by its place in the list.
    Choose(Choice, u8),
    Keys,
    FocusSearch,
    /// Go to a folder by typing part of its name.
    Jump,
    /// Copy what's selected to one of the menu's folders, by its place in the list, or with
    /// `true` move it.
    SendTo(bool, usize),
    /// The same, to a folder that's asked for.
    SendElsewhere(bool),
}

/// One file or folder.
pub struct Item {
    pub name: String,
    pub path: PathBuf,
    pub dir: bool,
    pub size: u64,
    pub modified: Option<std::time::SystemTime>,
    pub hidden: bool,
    /// Lower case, without the dot; empty for folders and files with none.
    pub ext: String,
    /// A computer or a share, which aren't folders to Windows though they open like them.
    special: Option<&'static str>,
    /// The date as it's shown, worked out the first time it's drawn.
    date: std::cell::OnceCell<String>,
    /// The local day it was changed on, worked out the first time it's grouped by.
    day: std::cell::OnceCell<Option<group::Day>>,
}

impl Item {
    fn date(&self) -> &str {
        self.date.get_or_init(|| self.modified.map(util::local_time).unwrap_or_default())
    }

    fn day(&self) -> Option<group::Day> {
        *self.day.get_or_init(|| self.modified.and_then(group::local_day))
    }

    /// What its icon and type are filed under.
    fn kind_key(&self) -> &str {
        match self.special {
            Some(kind) => kind,
            None if self.dir => fileops::KIND_FOLDER,
            None => &self.ext,
        }
    }
}

/// A folder as read from disk, for the window to take.
struct Listing {
    generation: u64,
    result: Result<Vec<Item>, String>,
    /// The folder is a link that Windows won't list, and this is where it leads: read that.
    leads: Option<PathBuf>,
    /// This is what's known so far, and a fuller one is on its way.
    more: bool,
}

/// The sidebar's icons for a pinned folder, the network and a drive. A tab showing one of
/// them has the same.
const PIN_GLYPH: char = '\u{E8B7}';
const NETWORK_GLYPH: char = '\u{E968}';

fn drive_glyph(drive: &fileops::Drive) -> char {
    if drive.network {
        '\u{E8CE}'
    } else if drive.removable {
        '\u{E88E}'
    } else {
        '\u{EDA2}'
    }
}

/// A tab that isn't the one showing. Only where it is and how to come back to it is kept: its
/// folder is read again when it's switched to, so a tab left open costs next to nothing.
#[derive(Default)]
struct Tab {
    dir: PathBuf,
    back: Vec<Visit>,
    forward: Vec<Visit>,
    focus: Option<String>,
    scroll: f32,
    filter: String,
    /// Not a folder at all: the settings.
    settings: bool,
}

/// What a folder is called on its tab and in the window's title. Home and the user's own
/// folder are called what the sidebar calls them.
fn place_name(dir: &Path) -> String {
    // Asked for on every frame, for every tab: Windows is asked where it is only once.
    static USER: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    if fileops::is_home(dir) {
        return "Home".to_string();
    }
    match fileops::net(dir) {
        Some(fileops::Net::Root) => "Network".to_string(),
        Some(fileops::Net::Server(name)) => name,
        None if *dir == *USER.get_or_init(fileops::home) => "User".to_string(),
        None => dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| dir.to_string_lossy().trim_end_matches('\\').to_string()),
    }
}

/// What an administrator's window doesn't do: anything that would start another program with
/// its rights (Windows' own tar, for zips, is one) or load other programs' parts into it, and
/// what's kept in the settings, which it leaves alone. Opening a file is let through, to be
/// done without those rights.
fn not_as_admin(act: Act) -> bool {
    matches!(
        act,
        Act::OpenWith
            | Act::OpenWithApp(_)
            | Act::NewWindow
            | Act::Side(Side::Window | Side::Terminal | Side::Explorer | Side::Properties)
            | Act::Terminal
            | Act::Explorer
            | Act::ShellMenu
            | Act::Properties
            | Act::Zip
            | Act::Unzip(_)
            | Act::Options
            | Act::Pane
            | Act::Everywhere
            | Act::Pin
            | Act::Unpin(_)
            | Act::UnpinSelected
            | Act::ClearRecent
    )
}

/// Show a folder in File Explorer, or its own Home or Network for ours.
fn in_explorer(dir: &Path) {
    let mut explorer = std::process::Command::new("explorer.exe");
    if fileops::is_home(dir) {
        explorer.arg("shell:::{679f85cb-0220-4080-b29b-5540cc05aab6}");
    } else if fileops::net(dir) == Some(fileops::Net::Root) {
        explorer.arg("shell:NetworkPlacesFolder");
    } else {
        explorer.arg(dir);
    }
    let _ = explorer.spawn();
}

/// Where the user has been, to go back to.
struct Visit {
    dir: PathBuf,
    focus: Option<String>,
    scroll: f32,
}

/// What's known about a kind of file: its icon and what Windows calls it.
struct Kind {
    type_name: String,
    icon: Option<Texture>,
    /// When the icon arrived, to fade it in.
    born: Option<Instant>,
}

/// An icon to fetch, off the window's thread.
enum Ask {
    /// The one all files of a kind share.
    Kind(String),
    /// One file's own.
    File(PathBuf),
}

enum Got {
    Kind(String, Option<Bitmap>),
    File(PathBuf, Option<Bitmap>),
}

/// What's easing in or out: highlights under the mouse, the selection, and the like. Each is
/// asked for by key while it's drawn, and moves a step towards where it's headed every frame.
#[derive(Default)]
pub struct Fades {
    values: HashMap<u64, (f32, u64)>,
    frame: u64,
    dt: f32,
    on: bool,
    busy: bool,
}

impl Fades {
    fn begin(&mut self, dt: f32, on: bool) {
        self.frame += 1;
        self.dt = dt;
        self.on = on;
        self.busy = false;
    }

    /// How far along `key` is, from 0 to 1, on its way to being lit or not. `ms` is how long
    /// fading out takes; fading in takes half that, so the window answers faster than it lets go.
    /// Something not drawn last frame starts where it's headed: only a change in view is eased.
    fn get(&mut self, key: u64, lit: bool, ms: f32) -> f32 {
        let to = if lit { 1.0 } else { 0.0 };
        if !self.on {
            return to;
        }
        let e = self.values.entry(key).or_insert((to, 0));
        if e.1 + 1 < self.frame {
            e.0 = to;
        }
        e.1 = self.frame;
        if e.0 < to {
            e.0 = (e.0 + self.dt * 2000.0 / ms).min(to);
        } else if e.0 > to {
            e.0 = (e.0 - self.dt * 1000.0 / ms).max(to);
        }
        if e.0 != to {
            self.busy = true;
        }
        // Eased at both ends.
        e.0 * e.0 * (3.0 - 2.0 * e.0)
    }

    /// Forget what wasn't drawn this frame. True if anything is still on its way.
    fn end(&mut self) -> bool {
        let frame = self.frame;
        self.values.retain(|_, e| e.1 == frame);
        self.busy
    }
}

enum Edit {
    /// Typing a path in the address box.
    Path(Field),
    /// Renaming a file, in place.
    Rename { item: usize, field: Field },
}

/// What the mouse was pressed on, while it's held.
enum Press {
    /// A file: dragged far enough, it's dragged out. `collapse` is for a press on one of several
    /// selected files, which only becomes the whole selection if it's let go without dragging.
    /// With `around`, dragging draws a box from here instead: the press was beside the file's
    /// name, on one that wasn't selected.
    Row { row: usize, x: f32, y: f32, collapse: bool, plain: bool, around: Option<Around> },
    /// The space between files, or beside their names: dragging draws a box, and selects what
    /// it touches.
    Box(Boxed),
    /// The preview pane's edge, to make it wider or narrower.
    Divider,
    /// The scroll bar's thumb, held this far below its top.
    Thumb { grab: f32 },
    /// The text box, to select by dragging.
    Field,
    /// A picker's name box, likewise.
    Name,
    /// One of the text boxes in a sheet.
    SheetField(usize),
}

/// Icons of the apps in "Open with": where each is kept, how big it was wanted, and the icon.
type AppIcons = Rc<RefCell<HashMap<((String, i32), u32), Option<Rc<Bitmap>>>>>;

/// What was selected before a box was started, and what the box does to it.
struct Around {
    before: HashSet<PathBuf>,
    /// Ctrl: what's in the box is turned over, selected if it wasn't and not if it was. Without
    /// it, it's added to what there was.
    toggle: bool,
}

/// A box being drawn over the files.
struct Boxed {
    /// The corner it was started from, with the list scrolled to its top, so that it stays on
    /// the same file as the list scrolls.
    from: (f32, f32),
    /// Where the mouse is, in the window.
    to: (f32, f32),
    /// The mouse has gone far enough for it to be a box and not a click.
    drawn: bool,
    around: Around,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    Back,
    Forward,
    Up,
    Refresh,
    Crumb(usize),
    PathBox,
    FilterBox,
    ClearFilter,
    ViewToggle,
    More,
    Place(usize),
    Drive(usize),
    Network,
    Tab(usize),
    TabClose(usize),
    NewTab,
    /// A folder pinned to the sidebar.
    Pin(usize),
    /// In a picker's sidebar: a folder that's open in a browser window.
    Open(usize),
    PaneToggle,
    /// The preview pane's edge, and the pane itself.
    Divider,
    Pane,
    /// A sheet over the window: outside it, on it, its close button, and one of its options.
    SheetOut,
    SheetIn,
    SheetClose,
    /// In a sheet: a text box, one of the folders listed, a way of renaming, "Match case",
    /// and the two buttons.
    SheetField(usize),
    GoRow(usize),
    Way(usize),
    Case,
    SheetOk,
    SheetCancel,
    Opt(Opt),
    /// In the settings tab: a page in its list, a row's list of answers, and a row's button.
    Nav(usize),
    Choice(Choice),
    Push(Push),
    Header(FilesSort),
    Scroll,
    Row(usize),
    /// The list, off any file.
    List,
    /// The text box being typed in.
    Field,
    /// A picker's bar along the foot of the window: its name box, the kinds of file to show,
    /// its two buttons, and the bar itself.
    Name,
    Kind,
    Accept,
    Cancel,
    Foot,
    /// In the status bar: stop copying.
    StopCopy,
    /// Under what's said of a folder that needs an administrator.
    Admin,
}

/// The browser's colours: pure greys, with the accent for what's selected.
#[derive(Clone, Copy)]
struct Colors {
    dark: bool,
    /// The title bar, toolbar and sidebar.
    chrome: Rgb,
    /// Behind the files.
    content: Rgb,
    /// Text boxes.
    field: Rgb,
    text: Rgb,
    dim: Rgb,
    /// Hairlines and hover fills are this colour, thinly.
    edge: Rgb,
    line: f32,
    hover: f32,
    accent: Rgb,
}

impl Colors {
    fn new(p: &Palette) -> Colors {
        if p.dark {
            Colors { dark: true, chrome: Rgb(0x18, 0x18, 0x18), content: Rgb(0x20, 0x20, 0x20), field: Rgb(0x27, 0x27, 0x27), text: Rgb(0xEC, 0xEC, 0xEC), dim: Rgb(0x9C, 0x9C, 0x9C), edge: Rgb(255, 255, 255), line: 0.08, hover: 0.06, accent: p.accent }
        } else {
            Colors { dark: false, chrome: Rgb(0xF1, 0xF1, 0xF1), content: Rgb(0xFC, 0xFC, 0xFC), field: Rgb(0xFF, 0xFF, 0xFF), text: Rgb(0x1A, 0x1A, 0x1A), dim: Rgb(0x66, 0x66, 0x66), edge: Rgb(0, 0, 0), line: 0.10, hover: 0.05, accent: p.accent }
        }
    }
}

/// Where everything is, for drawing and for the mouse: worked out the same way by both.
#[derive(Clone)]
struct Geo {
    s: f32,
    w: f32,
    h: f32,
    /// The sidebar's width; none when the window is narrow.
    side: f32,
    /// The bottom of the tabs, and of the toolbar under them.
    strip: f32,
    top: f32,
    header: D2D_RECT_F,
    list: D2D_RECT_F,
    status: D2D_RECT_F,
    grid: bool,
    cols: usize,
    cell_w: f32,
    row_h: f32,
    pad_x: f32,
    pad_top: f32,
    count: usize,
    /// How wide the preview pane is; none when it's closed or there's no room.
    pane: f32,
    /// The grid's thumbnails, in pixels.
    thumb: f32,
    /// Which of the date, type and size columns are wanted.
    show: (bool, bool, bool),
    /// How tall a group's heading is; nothing when the list isn't split into groups.
    head: f32,
    /// The rows in runs, each under a heading. Unsplit, the whole list is the one run.
    bands: Vec<Band>,
    /// How tall a picker's bar is, under everything else: `h` stops where it starts.
    foot: f32,
}

/// A run of rows that share a heading, and how they're laid out: a list's rows one to a line,
/// a grid's tiles, or Home's cards.
#[derive(Clone, Copy)]
struct Band {
    first: usize,
    len: usize,
    /// Where its heading starts, down from the top of the list's contents.
    top: f32,
    /// How many lines of rows there are above it.
    line: usize,
    cols: usize,
    cell_w: f32,
    row_h: f32,
    /// Home's cards, rather than rows or tiles.
    cards: bool,
}

impl Band {
    fn lines(&self) -> usize {
        self.len.div_ceil(self.cols)
    }
}

/// What a run is made of: this many rows, this many across, each this big.
#[derive(Clone, Copy)]
struct Run {
    len: usize,
    cols: usize,
    cell_w: f32,
    row_h: f32,
    cards: bool,
}

/// The rows under one heading, and what the heading says.
struct Group {
    len: usize,
    label: String,
    /// Shown as cards: Home's folders and drives.
    cards: bool,
}

impl Geo {
    fn view_h(&self) -> f32 {
        self.list.bottom - self.list.top
    }

    fn content_h(&self) -> f32 {
        self.pad_top * 2.0 + self.bands.last().map_or(0.0, |b| b.top + self.head + b.lines() as f32 * b.row_h)
    }

    /// The run a row is in.
    fn band(&self, row: usize) -> Band {
        let after = self.bands.partition_point(|b| b.first <= row);
        self.bands.get(after.saturating_sub(1)).copied().unwrap_or(Band { first: 0, len: 0, top: 0.0, line: 0, cols: self.cols, cell_w: self.cell_w, row_h: self.row_h, cards: false })
    }

    /// The run that's at this far down the list's contents.
    fn band_at(&self, y: f32) -> Option<&Band> {
        self.bands.get(self.bands.partition_point(|b| b.top <= y).checked_sub(1)?)
    }

    fn max_scroll(&self) -> f32 {
        (self.content_h() - self.view_h()).max(0.0)
    }

    /// Where row `row` is drawn.
    fn cell(&self, row: usize, scroll: f32) -> D2D_RECT_F {
        let b = self.band(row);
        let at = row.saturating_sub(b.first);
        let (col, line) = (at % b.cols, at / b.cols);
        rect(self.list.left + self.pad_x + col as f32 * b.cell_w, self.list.top + self.pad_top + b.top + self.head + line as f32 * b.row_h - scroll, b.cell_w, b.row_h)
    }

    /// The room over a row that's shown with it: its group's heading, over the group's first line.
    fn lead(&self, row: usize) -> f32 {
        let b = self.band(row);
        if row.saturating_sub(b.first) < b.cols { self.head } else { 0.0 }
    }

    /// The row `lines` lines down from this one, or up, in the same column where the line
    /// reaches that far. Past the last line it's the last row; past the first, the first, though
    /// a single step up from the first line stays where it is.
    fn step(&self, row: usize, lines: isize) -> usize {
        let Some(last) = self.bands.last() else { return row };
        let b = self.band(row);
        let at = row.saturating_sub(b.first);
        let to = (b.line + at / b.cols) as isize + lines;
        if to < 0 {
            return if lines == -1 { row } else { 0 };
        }
        if to as usize >= last.line + last.lines() {
            return self.count.saturating_sub(1);
        }
        // A run with fewer across than the one left: its last column is as near as it gets.
        let t = self.bands[self.bands.partition_point(|b| b.line <= to as usize).saturating_sub(1)];
        t.first + ((to as usize - t.line) * t.cols + (at % b.cols).min(t.cols - 1)).min(t.len.saturating_sub(1))
    }

    /// The headings at least partly in view: which group each is, and where it's drawn.
    fn heads(&self, scroll: f32) -> Vec<(usize, D2D_RECT_F)> {
        if self.head <= 0.0 {
            return Vec::new();
        }
        let top = self.list.top + self.pad_top - scroll;
        let from = self.bands.partition_point(|b| top + b.top + self.head <= self.list.top);
        self.bands.iter().enumerate().skip(from).take_while(|(_, b)| top + b.top < self.list.bottom).map(|(i, b)| (i, D2D_RECT_F { left: self.list.left, top: top + b.top, right: self.list.right, bottom: top + b.top + self.head })).collect()
    }

    fn row_at(&self, x: f32, y: f32, scroll: f32) -> Option<usize> {
        let l = self.list;
        if x < l.left || x >= l.right || y < l.top || y >= l.bottom {
            return None;
        }
        let (lx, ly) = (x - l.left - self.pad_x, y - l.top - self.pad_top + scroll);
        if lx < 0.0 || ly < 0.0 {
            return None;
        }
        let b = self.band_at(ly)?;
        // A heading isn't a row.
        let down = ly - b.top - self.head;
        if down < 0.0 || lx >= b.cols as f32 * b.cell_w {
            return None;
        }
        let at = (down / b.row_h) as usize * b.cols + (lx / b.cell_w) as usize;
        (at < b.len).then_some(b.first + at)
    }

    /// The rows a box touches, in runs. The box is where it would be with the list scrolled to
    /// its top, as `cell` gives a row for a scroll of nothing. A tile counts from the edge of
    /// its picture and name, so a box started between two doesn't take one at once.
    fn within(&self, r: &D2D_RECT_F) -> Vec<std::ops::Range<usize>> {
        let mut out: Vec<std::ops::Range<usize>> = Vec::new();
        for b in &self.bands {
            let (ix, iy) = if b.cards { (4.0 * self.s, 4.0 * self.s) } else if self.grid { (12.0 * self.s, 8.0 * self.s) } else { (0.0, 0.0) };
            // Which lines, or columns, of this band come between two edges: the first, and one
            // past the last.
            let span = |from: f32, to: f32, start: f32, size: f32, inset: f32, n: usize| {
                let first = ((from - start + inset) / size).floor().max(0.0) as usize;
                let last = ((to - start - inset) / size).floor() + 1.0;
                (first, (last.max(0.0) as usize).min(n))
            };
            let (l0, l1) = span(r.top, r.bottom, self.list.top + self.pad_top + b.top + self.head, b.row_h, iy, b.lines());
            let (c0, c1) = span(r.left, r.right, self.list.left + self.pad_x, b.cell_w, ix, b.cols);
            if c0 >= c1 {
                continue;
            }
            for line in l0..l1 {
                let (from, to) = (b.first + line * b.cols + c0, b.first + (line * b.cols + c1).min(b.len));
                match out.last_mut() {
                    _ if from >= to => {}
                    Some(last) if last.end == from => last.end = to,
                    _ => out.push(from..to),
                }
            }
        }
        out
    }

    /// The rows at least partly in view.
    fn visible(&self, scroll: f32) -> std::ops::Range<usize> {
        // The start of the line this far down, or with `past` the end of it.
        let edge = |y: f32, past: usize| {
            self.band_at(y).map_or(0, |b| {
                let line = ((y - b.top - self.head) / b.row_h).floor().max(0.0) as usize;
                b.first + ((line + past) * b.cols).min(b.len)
            })
        };
        // A line more than shows, for what's on its way in.
        edge(scroll - self.pad_top, 0)..edge(scroll + self.view_h() + self.row_h, 1)
    }

    /// The scroll bar's track and thumb, when there's more than fits.
    fn scroll_bar(&self, scroll: f32) -> Option<(D2D_RECT_F, D2D_RECT_F)> {
        let max = self.max_scroll();
        if max <= 0.0 {
            return None;
        }
        let w = (12.0 * self.s).round();
        let track = rect(self.list.right - w, self.list.top, w, self.view_h());
        let thumb_h = (self.view_h() * self.view_h() / self.content_h()).max(36.0 * self.s).min(self.view_h());
        let thumb = rect(track.left, track.top + (self.view_h() - thumb_h) * (scroll / max), w, thumb_h);
        Some((track, thumb))
    }

    /// The details view's columns after the name: left edge and width of date, type and size.
    /// The first two go when there's no room for them.
    fn columns(&self) -> (Option<(f32, f32)>, Option<(f32, f32)>, Option<(f32, f32)>) {
        let px = |d: f32| (d * self.s).round();
        let lw = self.list.right - self.list.left;
        let mut right = self.list.right - px(26.0);
        let mut take = |wanted: bool, w: f32| {
            wanted.then(|| {
                right -= w;
                (right, w)
            })
        };
        let size = take(self.show.2, px(84.0));
        let kind = take(self.show.1 && lw > px(680.0), px(160.0));
        let date = take(self.show.0 && lw > px(460.0), px(150.0));
        (date, kind, size)
    }

    /// Where the name column ends.
    fn name_right(&self) -> f32 {
        let (date, kind, size) = self.columns();
        date.or(kind).or(size).map_or(self.list.right - (26.0 * self.s).round(), |col| col.0) - (12.0 * self.s).round()
    }
}

/// The runs one under the other: each with its heading, then its rows on lines of their own.
fn banded(runs: &[Run], head: f32) -> Vec<Band> {
    let (mut first, mut top, mut line) = (0, 0.0, 0);
    let mut bands = Vec::with_capacity(runs.len());
    for r in runs.iter().filter(|r| r.len > 0) {
        let band = Band { first, len: r.len, top, line, cols: r.cols.max(1), cell_w: r.cell_w, row_h: r.row_h, cards: r.cards };
        bands.push(band);
        first += r.len;
        top += head + band.lines() as f32 * r.row_h;
        line += band.lines();
    }
    bands
}

fn inside(r: &D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

pub struct Browser {
    hwnd: HWND,
    dpi: u32,
    settings: Settings,
    palette: Palette,
    colors: Colors,
    d3d: Option<ID3D11Device>,
    gpu: Option<Gpu>,
    text: Text,

    /// Every tab, in order. The one showing lives in the fields below; its own entry here is
    /// only brought up to date when another is switched to.
    tabs: Vec<Tab>,
    tab: usize,
    /// Tabs that were closed, to bring back with Ctrl+Shift+T.
    closed: Vec<Tab>,
    /// How a folder is laid out when it has no layout of its own: `settings.files` holds the
    /// layout of the folder showing.
    look: view_core::settings::FolderView,
    /// The folder just entered has no layout of its own, so what's in it may choose one.
    look_open: bool,
    /// What Ctrl+Z takes back, newest last, and what Windows is still doing.
    undo: Vec<Undo>,
    /// Goes up whenever what Ctrl+Z would take back changes.
    undo_serial: u64,
    /// Copies, moves and deletes Windows is still doing, by the number each was given: the
    /// folder each goes into, and whether it's the only one going into it.
    inflight: HashMap<usize, (PathBuf, bool)>,
    /// What each did, left here by its thread for Ctrl+Z.
    /// With whether that's known for sure, or worked out from what turned up in the folder.
    outcomes: Arc<Mutex<Vec<(usize, bool, Undo)>>>,
    /// How the copies View is making itself are going.
    copies: HashMap<usize, Arc<crate::copying::Progress>>,
    /// Files on their way to the Recycle Bin, already off the list.
    going: HashMap<usize, HashSet<PathBuf>>,
    /// The last of those to have been asked for, and `undo_serial` as it was then: until
    /// something else has been done, that's what Ctrl+Z means.
    binned: Option<(usize, u64)>,
    /// Ctrl+Z was pressed before these had all got there: they're put back once they have.
    back_after: Option<usize>,
    /// The window has been closed as far as anyone can see, and goes when the work is done.
    closing: bool,
    /// Something that went wrong after that is being said.
    telling: bool,
    /// Work Ctrl+Z has nothing to do with: zips, extractions and what Ctrl+Z itself started.
    /// With whether it makes something to be selected once it's there.
    busy: HashMap<usize, bool>,
    next_op: usize,
    /// The last thing done was typing in the search box: that's what Ctrl+Z takes back.
    typed: bool,
    /// Files to select when the folder's next read: the ones just renamed together.
    select_many: HashSet<PathBuf>,
    /// The files that have been cut, here or elsewhere, and not pasted yet, in lower case:
    /// they're drawn faint.
    cut: HashSet<String>,
    /// The same, read off the clipboard and not picked up yet, and which reading it was: they're
    /// counted, and an earlier one that ends late doesn't replace a later one.
    cut_read: Arc<Mutex<(u64, Option<HashSet<String>>)>>,
    cut_round: u64,
    /// Pastes that are moving cut files, each with those files.
    cut_pasted: HashMap<usize, Vec<PathBuf>>,
    /// The Ctrl+K box, and several files being renamed, while their sheets are up.
    jump: going::Jump,
    batch: Option<renaming::Batch>,
    /// The text boxes in the sheet, as last drawn: which each is, its text, where that starts
    /// and the box itself.
    sheet_fields: Vec<(usize, IDWriteTextLayout, f32, D2D_RECT_F)>,
    /// The folder being entered was asked for, and counts as visited once it's been read.
    visiting: bool,
    /// The folders the menu's "Copy to" and "Move to" listed.
    destinations: Vec<PathBuf>,
    /// What the folder's called that each of these pieces of work is putting files in.
    sent: HashMap<usize, String>,
    /// Files made from what was on the clipboard, by the work that made each.
    pasted: Arc<Mutex<Vec<(usize, PathBuf)>>>,
    /// Since when a zip has been being made, or taken apart.
    making_since: Option<Instant>,
    button: taskbar::Button,
    /// Folders other View windows have handed over, to show.
    link_waiting: Vec<String>,
    /// Files opened from here a moment ago, which a viewer may be about to ask about.
    just_opened: Vec<(PathBuf, Instant)>,
    /// The viewers going through a folder of this window's, and the file each is on.
    followers: Vec<(isize, PathBuf)>,
    /// The apps in the "Open with" list last shown.
    handlers: Vec<shell::Handler>,
    /// Their icons, by where each is kept and how big it was wanted.
    app_icons: AppIcons,
    /// The settings, while their tab is the one showing.
    prefs: more::Prefs,
    update: crate::update::Updater,
    /// A menu the wheel put away, fading out, and how far down the list was when it did if
    /// the menu is to go with the list.
    fading: Option<(crate::popup::Fading, Option<f32>)>,
    /// The keys, up over the window, and how far down the sheet is scrolled.
    sheet: Option<Sheet>,
    sheet_scroll: f32,
    sheet_max: f32,
    /// The keyboard is in the sidebar, on this row of it.
    side_focus: Option<usize>,
    /// How far down the sidebar is scrolled, when it's taller than the window, how far it can
    /// be, and whether the keyboard's row has to be brought into view.
    side_scroll: f32,
    side_max: f32,
    side_reveal: bool,
    /// For a picker: the folders open in each browser window, by window.
    open_dirs: Vec<(isize, Vec<PathBuf>)>,
    /// The place the sidebar's menu is up for, or was last.
    side_menu: Option<PathBuf>,
    /// Ctrl+F: the search box is lit, and typing starts a new search.
    search_lit: bool,
    /// Whether folders opened anywhere in Windows come to this View.
    folders_ours: bool,
    /// Whether Win+E does.
    win_e_ours: bool,
    /// Whether Space preview is on in File Explorer: as it was when the window opened.
    space_on: bool,
    /// Whether other programs' Open and Save dialogs do.
    dialogs_ours: bool,
    /// The window's place among Windows' folder windows, while it shows a folder and folders
    /// are View's: how "Show in folder" in other programs finds it.
    shell: Option<crate::shellwin::Registration>,
    pane: pane::Pane,
    /// The preview window Space brings up, as it does over File Explorer: what it was last
    /// asked to show, and when. None once it's gone.
    peeked: Option<(PathBuf, Instant)>,
    /// The preview process, if this window started it, and whether its window has been up.
    peek_child: Option<std::process::Child>,
    peek_seen: bool,
    /// The number of what it was last asked for, if it hasn't said it got it, and when.
    peek_unheard: Option<(u32, Instant)>,
    sizes: more::Sizes,
    /// What was last dragged out of this window, and when the drag ended.
    dragged: Option<(Vec<PathBuf>, Instant)>,
    dir: PathBuf,
    /// The folder's own files, then from `here` on those the search found in the folders below.
    items: Vec<Item>,
    here: usize,
    /// The items shown, in order: `items` filtered and sorted.
    rows: Vec<usize>,
    /// The headings `rows` is split under; none when it isn't split.
    groups: Vec<Group>,
    /// Selected items, the one the keyboard is on, and where a Shift selection starts. All index
    /// `items`.
    selected: HashSet<usize>,
    focus: Option<usize>,
    anchor: Option<usize>,
    loading: bool,
    /// Whether to say so: only once it's taken a moment.
    loading_shown: bool,
    /// The network is still being searched for computers, beyond the ones listed.
    searching: bool,
    error: Option<String>,
    /// Counts folders entered, so a slow folder's listing can't land in the next one.
    generation: u64,
    listed: Arc<(Mutex<Option<Listing>>, Condvar)>,
    back: Vec<Visit>,
    forward: Vec<Visit>,
    /// A file to select once the folder is read, and how far down to start.
    select_after: Option<String>,
    scroll_after: Option<f32>,
    /// Start renaming the file selected then: a new folder.
    rename_after: bool,
    /// How far down the list is headed, and how far it's drawn: the second eases to the first.
    scroll: f32,
    scroll_shown: f32,
    /// Whether to ease things at all: Windows' "animation effects" setting.
    motion: bool,
    fades: Fades,
    /// The next listing is a folder just entered, not a refresh, and comes in from this side:
    /// 1 for going deeper, -1 for coming back out.
    arriving: bool,
    heading: f32,
    /// A folder's contents easing in: since when, and from which side (0 to fade in place).
    arrive: Option<(Instant, f32)>,
    /// Where the sidebar's marker is drawn, on its way to the place the window is showing.
    side_mark: Option<f32>,
    /// When the last frame was drawn, while frames are following one another.
    last_frame: Option<Instant>,
    /// What's been typed to narrow the folder down.
    filter: Field,
    search: crate::search::Search,
    /// The search that's still running, and what was typed for the last one.
    finding: Option<u64>,
    sought: String,
    /// What the running search has found in the tree as it is now: all that stays when it ends.
    found_fresh: HashSet<PathBuf>,
    /// How many matched below, counting those past what's listed, and whether Everything said.
    found_total: usize,
    by_everything: bool,
    /// Everything doesn't keep track of this folder, so it isn't asked again here.
    own_engine: bool,
    /// The match selected for the user, ready for Enter: the first one. While it's still the
    /// selection, a better first match takes its place as the search finds more.
    first_pick: Option<PathBuf>,
    edit: Option<Edit>,
    field_scroll: f32,
    /// The text box as last drawn, for placing the caret with the mouse.
    field_hit: Option<(IDWriteTextLayout, f32, D2D_RECT_F)>,
    /// A key that was acted on also types a character, to be left out.
    eat_char: bool,
    /// The first half of a character that comes in two.
    high_surrogate: Option<u16>,

    places: Vec<fileops::Place>,
    drives: Vec<fileops::Drive>,
    drives_slot: Arc<Mutex<Option<Vec<fileops::Drive>>>>,
    kinds: HashMap<String, Kind>,
    /// Icons of files that have their own, and those asked for.
    file_icons: HashMap<PathBuf, Option<(Texture, Instant)>>,
    icon_asked: HashSet<PathBuf>,
    icon_tx: mpsc::Sender<Ask>,
    icon_done: Arc<Mutex<Vec<Got>>>,
    thumbs: crate::thumbs::Thumbs,

    /// The buttons and boxes as last drawn.
    hits: Vec<(D2D_RECT_F, Hit)>,
    hover: Option<Hit>,
    tracking: bool,
    press: Option<Press>,
    /// Files are being dragged out of this window, so a drop on it isn't a new arrival.
    dragging: bool,
    watcher: Option<Watcher>,
    toast: Option<String>,
    /// Windows' permission box is up for the folder showing.
    admin_asked: bool,
    /// The window is another program's Open or Save dialog (see `files_pick.rs`).
    pick: Option<Box<picking::Pick>>,
}

// ---- Reading folders ----

/// What's said of a folder this window hasn't the rights to list.
const REFUSED: &str = "Only an administrator can open this folder.";

/// Whether this is the folder Windows keeps on every drive for itself, shut to administrators
/// too. It goes by the name: without their rights, Windows won't say who may open it.
fn kept_by_windows(dir: &Path) -> bool {
    use std::path::{Component, Prefix};
    let mut parts = dir.components();
    matches!(parts.next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
        && parts.next() == Some(Component::RootDir)
        && matches!(parts.next(), Some(Component::Normal(name)) if name.eq_ignore_ascii_case("System Volume Information"))
        && parts.next().is_none()
}

/// How many places each way the administrator's window is told of, and how long its command line
/// may get with them.
const CARRIED: usize = 20;
const CARRIED_LEN: usize = 8000;

/// The command line for the administrator's window: the folder, and where Back and Forward go
/// from it, the nearest first.
fn admin_args(dir: &Path, back: &[PathBuf], forward: &[PathBuf]) -> Vec<u16> {
    let mut args: Vec<u16> = "--admin ".encode_utf16().chain(util::quoted(dir)).collect();
    let mut room = CARRIED_LEN.saturating_sub(args.len());
    for (which, places) in [(" --back", back), (" --forward", forward)] {
        args.extend(which.encode_utf16());
        for place in places.iter().rev().take(CARRIED) {
            let place = util::quoted(place);
            // Not on to the ones after it, which would leave a gap.
            let Some(left) = room.checked_sub(place.len() + 1) else { break };
            room = left;
            args.push(b' ' as u16);
            args.extend(place);
        }
    }
    args
}

/// Where Back and Forward go, out of what `admin_args` put after the folder. Anything could have
/// started this window: only what names a folder is taken, by its look alone. Nothing is
/// opened or asked about until it's gone to.
fn carried(args: impl Iterator<Item = std::ffi::OsString>) -> (Vec<Visit>, Vec<Visit>) {
    let (mut back, mut forward) = (Vec::new(), Vec::new());
    let mut into = None;
    for arg in args.take(2 * CARRIED + 2) {
        if arg == "--back" {
            into = Some(&mut back);
        } else if arg == "--forward" {
            into = Some(&mut forward);
        } else if let Some(places) = into.as_mut().filter(|places| places.len() < CARRIED) {
            let dir = PathBuf::from(arg);
            if names_a_folder(&dir) {
                places.push(Visit { dir, focus: None, scroll: 0.0 });
            }
        }
    }
    back.reverse();
    forward.reverse();
    (back, forward)
}

/// Whether this could be a folder's full path, or is one of View's own places. Not a device or
/// a pipe, and nothing that climbs back out of itself.
fn names_a_folder(dir: &Path) -> bool {
    use std::path::{Component, Prefix};
    if fileops::is_home(dir) || fileops::net(dir).is_some() {
        return true;
    }
    let known = match dir.components().next() {
        Some(Component::Prefix(p)) => match p.kind() {
            Prefix::Disk(_) | Prefix::VerbatimDisk(_) => true,
            Prefix::UNC(_, share) | Prefix::VerbatimUNC(_, share) => !share.eq_ignore_ascii_case("pipe") && !share.eq_ignore_ascii_case("mailslot"),
            // A drive with no letter.
            Prefix::Verbatim(name) => name.to_string_lossy().starts_with("Volume{"),
            Prefix::DeviceNS(_) => false,
        },
        _ => false,
    };
    known && dir.has_root() && !dir.components().any(|part| part == Component::ParentDir)
}

/// Where a folder that's a link leads, however many links on. `None` if it isn't a link, or
/// that can't be told. Windows blocks listing its own old ones, such as `C:\ProgramData\Documents`,
/// for everyone, though not following them.
fn leads_to(dir: &Path) -> Option<Result<PathBuf, String>> {
    // A separator on the end would ask about what the link leads to.
    let dir: PathBuf = dir.components().collect();
    if !std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_symlink()) {
        return None;
    }
    match std::fs::canonicalize(&dir) {
        Ok(real) => {
            // Without the long form's start, unless that would make it another folder's name
            // (one that ends in a dot, say) or it has no other form (a drive with no letter).
            let plain = real.to_str().and_then(|text| match text.strip_prefix("\\\\?\\UNC\\") {
                Some(rest) => Some(PathBuf::from(format!("\\\\{rest}"))),
                None => text.strip_prefix("\\\\?\\").map(PathBuf::from),
            });
            Some(Ok(plain.filter(|plain| std::fs::canonicalize(plain).is_ok_and(|there| there == real)).unwrap_or(real)))
        }
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => None,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(Err("This folder is a link to one that isn't there any more.".to_string())),
        Err(_) => Some(Err("This folder is a link that doesn't lead anywhere.".to_string())),
    }
}

/// What's in a folder. `search` is for the network's list of computers: without it, only the
/// ones Windows knows of already.
fn read_folder(dir: &Path, search: bool) -> Result<Vec<Item>, String> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows::Win32::Storage::FileSystem::*;
    let place = |name: String, path: String, kind: &'static str| Item { name, path: PathBuf::from(path), dir: true, size: 0, modified: None, hidden: false, ext: String::new(), special: Some(kind), date: std::cell::OnceCell::new(), day: std::cell::OnceCell::new() };
    match fileops::net(dir) {
        Some(fileops::Net::Root) => return Ok(fileops::computers(search).into_iter().map(|name| place(name.clone(), format!("\\\\{name}"), fileops::KIND_SERVER)).collect()),
        Some(fileops::Net::Server(server)) => return Ok(fileops::shares(&server)?.into_iter().map(|name| place(name.clone(), format!("\\\\{server}\\{name}"), fileops::KIND_SHARE)).collect()),
        None => {}
    }
    let sep = b'\\' as u16;
    let mut pattern: Vec<u16> = dir.as_os_str().encode_wide().collect();
    // Past Windows' old limit on a path's length, it has to be asked for in its long form.
    if pattern.len() > 240 && !pattern.starts_with(&[sep, sep, b'?' as u16]) {
        pattern = if pattern.starts_with(&[sep, sep]) { "\\\\?\\UNC".encode_utf16().chain(pattern[1..].iter().copied()).collect() } else { "\\\\?\\".encode_utf16().chain(pattern.iter().copied()).collect() };
    }
    if pattern.last() != Some(&sep) {
        pattern.push(sep);
    }
    pattern.extend([b'*' as u16, 0]);
    let mut found = WIN32_FIND_DATAW::default();
    // Names, sizes and dates all come with the listing itself, many to a round trip and without
    // the old short names: nothing more is read from disk per file.
    let handle = match unsafe { FindFirstFileExW(PCWSTR(pattern.as_ptr()), FindExInfoBasic, &mut found as *mut _ as *mut _, FindExSearchNameMatch, None, FIND_FIRST_EX_LARGE_FETCH) } {
        Ok(handle) => handle,
        Err(e) => {
            return match e.code().0 as u32 & 0xFFFF {
                2 | 18 => Ok(Vec::new()),
                // Being an administrator here is nothing to another computer.
                5 if fileops::remote(dir) => Err("Windows won't let View open this folder.".to_string()),
                5 if kept_by_windows(dir) => Err("Only Windows itself can open this folder.".to_string()),
                5 if util::elevated() || util::shut_to_admins(dir) => Err("Not even an administrator can open this folder.".to_string()),
                5 => Err(REFUSED.to_string()),
                3 | 53 | 67 => Err("This folder isn't there any more.".to_string()),
                21 => Err("There's nothing in this drive.".to_string()),
                _ => Err(format!("Windows couldn't open this folder: {}", e.message())),
            };
        }
    };
    let mut items = Vec::new();
    loop {
        let len = found.cFileName.iter().position(|&u| u == 0).unwrap_or(found.cFileName.len());
        let wide = &found.cFileName[..len];
        if wide != [b'.' as u16] && wide != [b'.' as u16, b'.' as u16] {
            let name = std::ffi::OsString::from_wide(wide);
            let path = dir.join(&name);
            let attrs = found.dwFileAttributes;
            let is_dir = attrs & 0x10 != 0;
            let ext = if is_dir { String::new() } else { path.extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default() };
            // Windows counts in tenths of a microsecond from 1601.
            let ticks = ((found.ftLastWriteTime.dwHighDateTime as u64) << 32) | found.ftLastWriteTime.dwLowDateTime as u64;
            let modified = ticks.checked_sub(116_444_736_000_000_000).map(|t| std::time::UNIX_EPOCH + Duration::new(t / 10_000_000, (t % 10_000_000) as u32 * 100));
            let size = if is_dir { 0 } else { ((found.nFileSizeHigh as u64) << 32) | found.nFileSizeLow as u64 };
            items.push(Item { name: name.to_string_lossy().into_owned(), path, dir: is_dir, size, modified, hidden: attrs & 0x2 != 0, ext, special: None, date: std::cell::OnceCell::new(), day: std::cell::OnceCell::new() });
        }
        if unsafe { FindNextFileW(handle, &mut found) }.is_err() {
            break;
        }
    }
    unsafe {
        let _ = FindClose(handle);
    }
    Ok(items)
}

/// Tells the window when its folder changes on disk, until dropped.
struct Watcher {
    stop: Arc<Event>,
}

struct Event(isize);

impl Drop for Event {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(HANDLE(self.0 as *mut _));
        }
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::System::Threading::SetEvent(HANDLE(self.stop.0 as *mut _));
        }
    }
}

fn watch(hwnd: HWND, dir: &Path, generation: u64) -> Option<Watcher> {
    use windows::Win32::Storage::FileSystem::*;
    use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForMultipleObjects};
    let path = Wide::path(dir);
    let filter = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME | FILE_NOTIFY_CHANGE_SIZE | FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_ATTRIBUTES;
    let change = unsafe { FindFirstChangeNotificationW(path.pcwstr(), false, filter) }.ok()?;
    let stop = Arc::new(Event(unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.ok()?.0 as isize));
    let (theirs, change, owner) = (stop.clone(), change.0 as isize, hwnd.0 as isize);
    let _ = std::thread::Builder::new().name("watch".into()).spawn(move || unsafe {
        let handles = [HANDLE(change as *mut _), HANDLE(theirs.0 as *mut _)];
        while WaitForMultipleObjects(&handles, false, INFINITE) == WAIT_OBJECT_0 {
            let _ = PostMessageW(Some(HWND(owner as *mut _)), WM_CHANGED, WPARAM(generation as usize), LPARAM(0));
            // A download or a build changes a folder many times a second; one look is enough.
            std::thread::sleep(std::time::Duration::from_millis(250));
            if FindNextChangeNotification(handles[0]).is_err() {
                break;
            }
        }
        let _ = FindCloseChangeNotification(handles[0]);
    });
    Some(Watcher { stop })
}

impl Browser {
    fn scale(&self) -> f32 {
        self.dpi as f32 / 96.0
    }

    fn client_size(&self) -> (f32, f32) {
        let mut r = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut r);
        }
        ((r.right - r.left).max(1) as f32, (r.bottom - r.top).max(1) as f32)
    }

    /// Whether Ctrl or Shift is down. A build made for testing can be told they are, by a mark
    /// left on the window, as the keys themselves can't be posted to it.
    fn held_key(&self, key: VIRTUAL_KEY) -> bool {
        #[cfg(debug_assertions)]
        {
            let told = unsafe { GetPropW(self.hwnd, windows::core::w!("View.TestKeys")) }.0 as usize;
            if told & (if key == VK_CONTROL { 1 } else { 2 }) != 0 {
                return true;
            }
        }
        unsafe { GetKeyState(key.0 as i32) < 0 }
    }

    /// How long a menu takes to fade out when the wheel puts it away.
    fn fade_ms(&self) -> f32 {
        // A test can ask for longer, to see it happen.
        #[cfg(debug_assertions)]
        {
            let asked = unsafe { GetPropW(self.hwnd, windows::core::w!("View.TestFade")) }.0 as usize;
            if asked > 0 {
                return asked as f32;
            }
        }
        50.0
    }

    fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn say(&mut self, what: &str) {
        self.toast = Some(what.to_string());
        unsafe {
            SetTimer(Some(self.hwnd), TIMER_TOAST, 4000, None);
        }
        self.invalidate();
    }

    /// The folder showing needs an administrator, and there can be a window for that. Not from
    /// another program's dialog, which has to be answered from where it is.
    fn needs_admin(&self) -> bool {
        self.pick.is_none() && self.error.as_deref() == Some(REFUSED)
    }

    /// Have Windows ask whether View may open this folder as an administrator, in a window of
    /// its own. Asked off this thread, which would be stuck for as long as the box is up.
    fn open_as_admin(&mut self) {
        if std::mem::replace(&mut self.admin_asked, true) {
            return;
        }
        let places = |visits: &[Visit]| visits.iter().map(|v| v.dir.clone()).collect::<Vec<_>>();
        let args = admin_args(&self.dir, &places(&self.back), &places(&self.forward));
        let hwnd = self.hwnd.0 as isize;
        let _ = std::thread::Builder::new().name("admin".into()).spawn(move || {
            let hwnd = HWND(hwnd as *mut _);
            let code = shell::run_as_admin(hwnd, args);
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_ADMIN, WPARAM(code as usize), LPARAM(0));
            }
        });
    }

    fn geo(&self) -> Geo {
        let s = self.scale();
        let (w, h) = self.client_size();
        let px = |d: f32| (d * s).round();
        // A picker's bar is under everything: the rest is laid out in what's above it.
        let foot = if self.pick.is_some() { px(picking::FOOT) } else { 0.0 };
        let h = (h - foot).max(1.0);
        let f = &self.settings.files;
        let side = if w > px(600.0) { px(SIDEBAR) } else { 0.0 };
        let strip = if f.hide_single_tab && self.tabs.len() == 1 { 0.0 } else { px(TABS) };
        let top = strip + px(TOOLBAR);
        // Home is laid out its own way: cards over a list, with no columns to head.
        let home = self.home();
        let grid = f.view == FilesView::Grid && !home;
        // The preview pane, where there's room to keep a list beside it. Home has folders and
        // drives on it, and is left whole.
        let pane = if f.preview && !home && !self.prefs.up && !util::admin_window() && w - side > px(520.0) { px(f.preview_width as f32).clamp(px(220.0), ((w - side) * 0.6).round()) } else { 0.0 };
        let right = w - pane;
        let status = rect(side, h - px(STATUS), right - side, px(STATUS));
        let header = rect(side, top, right - side, if grid || home { 0.0 } else { px(HEADER) });
        let list = D2D_RECT_F { left: side, top: header.bottom, right, bottom: status.top.max(header.bottom + 1.0) };
        let lw = list.right - list.left;
        let thumb = px(f.thumb.clamp(48, 224) as f32);
        let (cols, cell_w, row_h, pad_x, pad_top) = if grid {
            let (pad, cell) = (px(12.0), thumb + px(28.0));
            ((((lw - pad * 2.0) / cell).floor().max(1.0)) as usize, cell, thumb + px(54.0), pad, px(10.0))
        } else {
            (1, (lw - px(20.0)).max(1.0), px(if f.compact { 26.0 } else { ROW }), px(8.0), px(if home { 8.0 } else { 4.0 }))
        };
        // Each group's heading, then its rows on lines of their own: a group's last line can
        // stop short, and the next heading starts under it.
        let count = self.rows.len();
        let head = if self.groups.is_empty() { 0.0 } else { px(if grid { 36.0 } else { 32.0 }) };
        let run = |len: usize| Run { len, cols, cell_w, row_h, cards: false };
        // Home's cards: as many across as fit, sharing the width out between them.
        let across = (((lw - px(20.0)) / px(216.0)).floor().max(1.0)) as usize;
        let card = |len: usize| Run { len, cols: across, cell_w: ((lw - px(20.0)) / across as f32).floor().max(1.0), row_h: px(68.0), cards: true };
        let bands = if self.groups.is_empty() { banded(&[run(count)], head) } else { banded(&self.groups.iter().map(|g| if g.cards { card(g.len) } else { run(g.len) }).collect::<Vec<_>>(), head) };
        Geo { s, w, h, side, strip, top, header, list, status, grid, cols, cell_w, row_h, pad_x, pad_top, count, pane, thumb, show: (f.show_date, f.show_type, f.show_size), head, bands, foot }
    }

    /// A file's name as it's shown: without its extension, where those are hidden.
    fn shown_name<'a>(&self, it: &'a Item) -> &'a str {
        if self.settings.files.extensions || it.dir {
            return &it.name;
        }
        match it.name.rfind('.') {
            Some(dot) if dot > 0 => &it.name[..dot],
            _ => &it.name,
        }
    }

    // ---- Tabs ----

    fn tab_name(&self, tab: usize) -> String {
        if self.tabs[tab].settings {
            return "Settings".to_string();
        }
        place_name(if tab == self.tab { &self.dir } else { &self.tabs[tab].dir })
    }

    /// The sidebar's icon for a tab's folder, if the folder is one the sidebar lists: a place,
    /// a pinned folder, a drive or the network. Any other folder has a folder's picture.
    fn tab_glyph(&self, tab: usize) -> Option<char> {
        let dir = if tab == self.tab { &self.dir } else { &self.tabs[tab].dir };
        if let Some(place) = self.places.iter().find(|p| p.path == *dir) {
            return Some(place.glyph);
        }
        if self.is_pinned(dir) {
            return Some(PIN_GLYPH);
        }
        if let Some(drive) = self.drives.iter().find(|d| d.root == *dir) {
            return Some(drive_glyph(drive));
        }
        dir.to_string_lossy().starts_with("\\\\").then_some(NETWORK_GLYPH)
    }

    /// How many tabs there's room for across the window.
    fn tabs_fit(&self) -> usize {
        let g = self.geo();
        (((g.w - 54.0 * g.s) / (36.0 * g.s)) as usize).max(1)
    }

    /// Open a folder in a tab next to this one, and go to it or leave it for later.
    fn new_tab(&mut self, dir: PathBuf, front: bool) {
        // A picker is one folder at a time.
        if self.pick.is_some() {
            return;
        }
        if self.tabs.len() >= self.tabs_fit() {
            return self.say("There's no room for another tab");
        }
        // One gone to opens beside this one; those left for later line up at the end, in the
        // order they were opened.
        let at = if front { self.tab + 1 } else { self.tabs.len() };
        self.tabs.insert(at, Tab { dir, ..Tab::default() });
        if front {
            self.switch_tab(at);
        }
        self.invalidate();
    }

    fn switch_tab(&mut self, to: usize) {
        if to == self.tab || to >= self.tabs.len() {
            return;
        }
        // The one being left remembers where it was, down to what was typed to search it.
        let leaving = if self.prefs.up {
            Tab { settings: true, ..Tab::default() }
        } else {
            Tab { dir: self.dir.clone(), back: std::mem::take(&mut self.back), forward: std::mem::take(&mut self.forward), focus: self.focus.map(|i| self.items[i].name.clone()), scroll: self.scroll, filter: self.filter.text(), settings: false }
        };
        self.tabs[self.tab] = leaving;
        self.tab = to;
        let t = std::mem::take(&mut self.tabs[to]);
        self.tabs[to].dir = t.dir.clone();
        self.tabs[to].settings = t.settings;
        self.back = t.back;
        self.forward = t.forward;
        self.heading = 0.0;
        self.prefs.up = t.settings;
        if t.settings {
            self.park();
            return self.invalidate();
        }
        self.enter(t.dir, t.focus, t.scroll);
        if !t.filter.is_empty() {
            self.filter = Field::with_text(&t.filter, 200);
            self.filter_changed();
            // It was typed before the tab was left, not just now: Ctrl+Z is still for the
            // last thing done to a file.
            self.typed = false;
        }
        self.invalidate();
    }

    fn close_tab(&mut self, tab: usize) {
        if tab >= self.tabs.len() {
            return;
        }
        // The last tab takes the window with it.
        if self.tabs.len() == 1 {
            unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            return;
        }
        if tab == self.tab {
            // On to the one that slides into its place, or back one from the end. The settings
            // go back to the tab they were opened from, which is the one before.
            self.switch_tab(if tab + 1 < self.tabs.len() && !(self.prefs.up && tab > 0) { tab + 1 } else { tab - 1 });
        }
        let gone = self.tabs.remove(tab);
        if !gone.settings {
            self.closed.push(gone);
        }
        if self.closed.len() > 20 {
            self.closed.remove(0);
        }
        if tab < self.tab {
            self.tab -= 1;
        }
        self.invalidate();
    }

    /// The menu on a tab.
    fn tab_menu(&mut self, tab: usize) {
        let item = |label: &str, key: &'static str, act: Act, enabled: bool| Entry::Item { label: label.into(), key, cmd: Cmd::Files(act), mark: Mark::None, enabled };
        let entries = [
            item("New tab", "Ctrl+T", Act::NewTab, true),
            item("Reopen closed tab", "Ctrl+Shift+T", Act::ReopenTab, !self.closed.is_empty()),
            Entry::Separator,
            item("Close tab", "Ctrl+W", Act::CloseTab(tab), true),
            item("Close other tabs", "", Act::CloseOthers(tab), self.tabs.len() > 1),
        ];
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        self.popup(&entries, pt.x, pt.y, false, false);
    }

    /// The menu on one of the sidebar's places: at the mouse, or with `at_row` beside the row,
    /// for the keyboard.
    fn side_menu(&mut self, hit: Hit, at_row: bool) {
        let Some((_, dir)) = self.side_targets().into_iter().find(|(h, _)| *h == hit) else { return };
        let item = |label: &str, key: &'static str, act: Act, enabled: bool| Entry::Item { label: label.into(), key, cmd: Cmd::Files(act), mark: Mark::None, enabled };
        // Home and the network aren't folders: there's no path to them, and nowhere for a
        // terminal to start.
        let folder = fileops::net(&dir) != Some(fileops::Net::Root) && !fileops::is_home(&dir);
        let mut entries = vec![item("Open", "", Act::Side(Side::Open), true)];
        // A picker has no tabs.
        if self.pick.is_none() {
            entries.push(item("Open in new tab", "", Act::Side(Side::Tab), true));
        }
        entries.extend([item("Open in new window", "", Act::Side(Side::Window), true), Entry::Separator]);
        if folder {
            entries.push(item("Copy path", "", Act::Side(Side::CopyPath), true));
            entries.push(item("Open in Terminal", "", Act::Side(Side::Terminal), true));
        }
        entries.push(item("Open in File Explorer", "", Act::Side(Side::Explorer), true));
        if let Hit::Pin(i) = hit {
            entries.push(Entry::Separator);
            entries.push(item("Unpin from sidebar", "", Act::Unpin(i), true));
        }
        if folder {
            entries.push(Entry::Separator);
            entries.push(item("Properties", "", Act::Side(Side::Properties), true));
        }
        let mut pt = POINT::default();
        unsafe {
            match self.hits.iter().find(|(_, h)| *h == hit).filter(|_| at_row) {
                Some(&(r, _)) => {
                    pt = POINT { x: (r.left + 40.0 * self.scale()) as i32, y: ((r.top + r.bottom) / 2.0) as i32 };
                    let _ = ClientToScreen(self.hwnd, &mut pt);
                }
                None => {
                    let _ = GetCursorPos(&mut pt);
                }
            }
        }
        self.side_menu = Some(dir);
        self.pick_prune(&mut entries);
        self.popup(&entries, pt.x, pt.y, false, false);
    }

    /// The middle button: a folder into a tab behind this one, or a tab closed.
    fn on_middle_click(&mut self, x: f32, y: f32) {
        if self.edit.is_some() {
            return;
        }
        let dir = match self.hit(x, y) {
            Some(Hit::Tab(i) | Hit::TabClose(i)) => return self.close_tab(i),
            Some(Hit::Row(row)) => self.rows.get(row).map(|&i| &self.items[i]).filter(|it| it.dir).map(|it| it.path.clone()),
            Some(Hit::Place(i)) => self.places.get(i).map(|p| p.path.clone()),
            Some(Hit::Pin(i)) => self.pins().get(i).cloned(),
            Some(Hit::Open(i)) => self.open_folders().into_iter().nth(i),
            Some(Hit::Drive(i)) => self.drives.get(i).map(|d| d.root.clone()),
            Some(Hit::Network) => Some(PathBuf::from(fileops::NETWORK)),
            Some(Hit::Crumb(i)) => self.crumbs().into_iter().nth(i).map(|(_, path)| path),
            _ => None,
        };
        if let Some(dir) = dir {
            self.new_tab(dir, false);
        }
    }

    // ---- Going places ----

    fn visit(&self) -> Visit {
        Visit { dir: self.dir.clone(), focus: self.focus.map(|i| self.items[i].name.clone()), scroll: self.scroll }
    }

    /// Go to a folder, remembering this one to come back to.
    fn go(&mut self, to: PathBuf) {
        if to == self.dir {
            return self.list();
        }
        self.back.push(self.visit());
        if self.back.len() > 100 {
            self.back.remove(0);
        }
        self.forward.clear();
        self.heading = 1.0;
        self.visiting = true;
        self.enter(to, None, 0.0);
    }

    /// Select a file in the folder that's just been gone to, now or when it's been read.
    fn pick_out(&mut self, name: &str) {
        let lower = name.to_lowercase();
        match self.items.iter().position(|it| it.name.to_lowercase() == lower).and_then(|i| self.row_of(i)) {
            Some(row) => {
                self.select_only(row);
                self.reveal(row);
            }
            None => self.select_after = Some(name.to_string()),
        }
        self.invalidate();
    }

    // ---- Other View windows ----

    /// Something from another View window. What there is to do waits for a message of its own:
    /// the other is held up until this returns.
    fn linked(&mut self, what: usize, text: String) -> isize {
        use crate::link;
        match what {
            link::SHOW => {
                // Not in the middle of something, and not with nowhere to put it: the folder
                // gets a window of its own then.
                let full = self.tabs.len() + self.link_waiting.len() >= self.tabs_fit() && !text.is_empty();
                if self.closing || self.pick.is_some() || full || self.sheet == Some(Sheet::Rename) || !unsafe { IsWindowEnabled(self.hwnd) }.as_bool() {
                    return 0;
                }
                self.link_waiting.push(text);
                unsafe {
                    let _ = PostMessageW(Some(self.hwnd), WM_LINKED, WPARAM(0), LPARAM(0));
                }
                1
            }
            link::ASK => link::from_window(&text).is_some_and(|(viewer, file)| self.lead(viewer, PathBuf::from(file))) as isize,
            link::LEFT => {
                if let Some((viewer, file)) = link::from_window(&text) {
                    self.viewer_left(viewer, PathBuf::from(file));
                }
                1
            }
            link::OPEN => {
                let Some((picker, _)) = link::from_window(&text).filter(|_| !self.closing) else { return 0 };
                // The tab that's showing first, then the rest as they stand.
                let shown = (!self.prefs.up).then_some(&self.dir);
                let rest = self.tabs.iter().enumerate().filter(|(i, t)| *i != self.tab && !t.settings).map(|(_, t)| &t.dir);
                let mut answer = (self.hwnd.0 as isize).to_string();
                answer.push('\n');
                for dir in shown.into_iter().chain(rest).filter(|d| fileops::net(d).is_none() && !fileops::is_home(d)) {
                    answer.push_str(&dir.to_string_lossy());
                    answer.push('\n');
                }
                let _ = std::thread::Builder::new().name("folders".into()).spawn(move || link::send(HWND(picker as *mut _), link::FOLDERS, &answer, 3000));
                1
            }
            // Only ever an answer to a picker's question.
            link::FOLDERS if self.pick.is_some() => {
                let Some((window, dirs)) = link::from_window(&text) else { return 0 };
                let order: Vec<isize> = link::browsers().iter().map(|b| b.0 as isize).collect();
                if !order.contains(&window) {
                    return 0;
                }
                // Told from the row, not its number: the rows are about to change.
                let keyboard = self.side_focus.and_then(|at| self.side_targets().into_iter().nth(at)).map(|(_, dir)| dir);
                self.open_dirs.retain(|(b, _)| *b != window && order.contains(b));
                self.open_dirs.push((window, dirs.split('\n').filter(|d| !d.is_empty() && !d.contains('\0')).map(PathBuf::from).filter(|d| d.is_absolute()).collect()));
                self.open_dirs.sort_by_key(|(b, _)| order.iter().position(|o| o == b));
                self.side_focus = keyboard.and_then(|dir| self.side_targets().iter().position(|(_, d)| *d == dir));
                self.invalidate();
                1
            }
            _ => 0,
        }
    }

    /// Show the folders that have been handed over, each in a tab.
    fn take_linked(&mut self) {
        for text in std::mem::take(&mut self.link_waiting) {
            let Some(path) = text.get(1..).filter(|p| !p.is_empty()).map(PathBuf::from) else { continue };
            let (dir, name) = match (text.starts_with('F'), path.parent()) {
                (true, Some(parent)) => (parent.to_path_buf(), path.file_name().map(|n| n.to_string_lossy().into_owned())),
                _ => (path, None),
            };
            self.leave_fields();
            if self.sheet.is_some() {
                self.show_sheet(None);
            }
            let same = |a: &Path| a.to_string_lossy().trim_end_matches('\\').eq_ignore_ascii_case(dir.to_string_lossy().trim_end_matches('\\'));
            if self.prefs.up || !same(&self.dir) {
                // A program that asked Windows for this folder is waiting for a window on it
                // to turn up, and only sees one join the list, not one that was on it go
                // somewhere else.
                self.shell = None;
                self.visiting = true;
                match (0..self.tabs.len()).find(|&i| i != self.tab && !self.tabs[i].settings && same(&self.tabs[i].dir)) {
                    Some(at) => self.switch_tab(at),
                    None => self.new_tab(dir, true),
                }
            }
            if let Some(name) = name {
                // A search left in the tab could be hiding it.
                self.clear_filter();
                self.pick_out(&name);
            }
        }
        self.invalidate();
    }

    /// A viewer has a file open, and asks whether it came from here. If it did, it's sent this
    /// folder's files in the order they're listed, to go through them the same way.
    fn lead(&mut self, viewer: isize, file: PathBuf) -> bool {
        self.just_opened.retain(|(_, at)| at.elapsed() < Duration::from_secs(20));
        let same = |p: &Path| p.to_string_lossy().eq_ignore_ascii_case(&file.to_string_lossy());
        let opened = self.just_opened.iter().any(|(p, _)| same(p));
        let following = self.followers.iter().any(|(v, _)| *v == viewer);
        if self.closing || self.virtual_dir() || !(opened || following) || !self.rows.iter().any(|&i| same(&self.items[i].path)) {
            return false;
        }
        // The one selected here is the one it was opened on, however far through it has got.
        let first = self.followers.iter().find(|(v, _)| *v == viewer).map(|(_, f)| f.clone()).filter(|_| !opened);
        self.followers.retain(|(v, _)| *v != viewer && unsafe { IsWindow(Some(HWND(*v as *mut _))) }.as_bool());
        self.followers.push((viewer, first.unwrap_or(file)));
        let mut text = format!("{}\n{}", self.hwnd.0 as isize, if self.filter.is_empty() { "all" } else { "some" });
        for &i in self.rows.iter().filter(|&&i| !self.items[i].dir) {
            text.push('\n');
            text.push_str(&self.items[i].path.to_string_lossy());
        }
        let _ = std::thread::Builder::new().name("lead".into()).spawn(move || crate::link::send(HWND(viewer as *mut _), crate::link::LIST, &text, 3000));
        true
    }

    /// A viewer that was going through this window's files has closed, on this one: it's
    /// selected here, unless something else has been since.
    fn viewer_left(&mut self, viewer: isize, file: PathBuf) {
        let Some(at) = self.followers.iter().position(|(v, _)| *v == viewer) else { return };
        let (_, from) = self.followers.remove(at);
        let Some(name) = file.file_name().map(|n| n.to_string_lossy().into_owned()) else { return };
        let same = |a: &Path, b: &Path| a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy());
        if self.prefs.up || !from.parent().is_some_and(|d| same(d, &self.dir)) {
            // Its folder is in another tab: it'll be the one selected there.
            let here = self.tab;
            if let (Some(dir), Some(started)) = (file.parent(), from.file_name()) {
                let started = started.to_string_lossy();
                if let Some((_, tab)) = self.tabs.iter_mut().enumerate().find(|(i, t)| *i != here && same(&t.dir, dir) && t.focus.as_deref() == Some(&*started)) {
                    tab.focus = Some(name);
                }
            }
            return;
        }
        let still = self.selected.len() == 1 && self.selected.iter().all(|&i| same(&self.items[i].path, &from));
        if still && self.edit.is_none() && self.press.is_none() {
            if let Some(row) = self.rows.iter().position(|&i| same(&self.items[i].path, &file)) {
                self.select_only(row);
                self.reveal(row);
                self.invalidate();
            }
        }
    }

    /// Whether this is one of the network's lists, which aren't folders: nothing can be made,
    /// pasted or renamed there.
    fn virtual_dir(&self) -> bool {
        self.prefs.up || fileops::net(&self.dir).is_some() || fileops::is_home(&self.dir)
    }

    /// Whether Home is showing: the page of folders, drives and what was opened lately.
    pub(super) fn home(&self) -> bool {
        !self.prefs.up && fileops::is_home(&self.dir)
    }

    /// Read Home again, because what it lists has changed. A reading still on its way from
    /// before is out of date, and is ignored when it lands.
    pub(super) fn relist_home(&mut self) {
        if self.home() {
            self.generation += 1;
            self.list();
        }
    }

    /// Home's folders and drives, in the order the sidebar has them. What was opened lately
    /// is added where the rest of a folder is read, off this thread.
    fn home_items(&self) -> Vec<Item> {
        let place = |name: String, path: PathBuf, special: Option<&'static str>| Item { name, path, dir: true, size: 0, modified: None, hidden: false, ext: String::new(), special, date: std::cell::OnceCell::new(), day: std::cell::OnceCell::new() };
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for p in self.places.iter().filter(|p| !fileops::is_home(&p.path)) {
            if seen.insert(p.path.to_string_lossy().to_lowercase()) {
                out.push(place(p.name.to_string(), p.path.clone(), None));
            }
        }
        for pin in self.pins() {
            if seen.insert(pin.to_string_lossy().to_lowercase()) {
                out.push(place(place_name(&pin), pin, None));
            }
        }
        out.extend(self.drives.iter().map(|d| place(d.label.clone(), d.root.clone(), Some(fileops::KIND_DRIVE))));
        out
    }

    fn jump(&mut self) {
        self.scroll_shown = self.scroll;
    }

    /// Give the folder being read this long to arrive, and take it if it does.
    fn await_listing(&mut self, ms: u64) {
        let deadline = Instant::now() + Duration::from_millis(ms);
        let slot = self.listed.clone();
        while self.loading {
            let guard = slot.0.lock().unwrap();
            let left = deadline.saturating_duration_since(Instant::now());
            let (guard, _) = slot.1.wait_timeout_while(guard, left, |l| l.is_none()).unwrap();
            let ready = guard.is_some();
            drop(guard);
            if !ready {
                break;
            }
            self.on_listed();
        }
    }

    fn enter(&mut self, dir: PathBuf, select: Option<String>, scroll: f32) {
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
        self.select_after = select;
        self.scroll_after = Some(scroll);
        // A box was over the files that were here.
        if matches!(self.press, Some(Press::Box(_))) {
            self.press = None;
        }
        self.rename_after = false;
        self.file_icons.clear();
        self.icon_asked.clear();
        self.loading = true;
        self.loading_shown = false;
        self.searching = false;
        self.here = 0;
        self.search.cancel();
        // What the search read is kept while it could still be of use: in the folders below
        // where it was read.
        if self.search.holding() && !dir.starts_with(&self.dir) {
            self.search.forget();
        }
        self.finding = None;
        self.sought.clear();
        self.found_fresh.clear();
        self.found_total = 0;
        self.own_engine = false;
        self.arriving = true;
        self.side_focus = None;
        self.search_lit = false;
        if dir != self.dir {
            self.forget_sizes();
        }
        self.watcher = None;
        self.watcher = watch(self.hwnd, &dir, self.generation);
        self.dir = dir;
        self.shell_sync();
        self.apply_look();
        // A picker is called what the program that asked calls it, wherever it's looking.
        let name = match &self.pick {
            Some(pick) => pick.req.title(),
            None if util::admin_window() => format!("Administrator: {} - View", place_name(&self.dir)),
            None => format!("{} - View", place_name(&self.dir)),
        };
        unsafe {
            let _ = SetWindowTextW(self.hwnd, Wide::new(&name).pcwstr());
            // Only a slow folder (a network share, a sleeping disk) gets to say it's loading.
            SetTimer(Some(self.hwnd), TIMER_LOADING, 150, None);
        }
        util::trace("files: enter");
        self.list();
        // A folder on this PC is read in a few milliseconds. Waiting that long goes straight
        // from one folder to the next, with no empty frame between them.
        if !self.dir.to_string_lossy().starts_with("\\\\") {
            self.await_listing(30);
        }
    }

    /// Read the folder, off this thread. `on_listed` takes it from there.
    fn list(&mut self) {
        // Closed: nobody's looking.
        if self.closing {
            return;
        }
        // The settings are showing: there's no folder to read.
        if self.prefs.up {
            return;
        }
        let (slot, dir, generation, hwnd) = (self.listed.clone(), self.dir.clone(), self.generation, self.hwnd.0 as isize);
        // Home: its folders and drives, what's been opened from here with when, and how far
        // back to go.
        let secs = |s: u64| std::time::UNIX_EPOCH + Duration::from_secs(s);
        if self.home() {
            // Another window may have opened things since.
            if let Some(saved) = Settings::saved(&util::settings_file()) {
                self.settings.files.merge_recent(&saved.files);
            }
        }
        let files = &self.settings.files;
        let mut home = self.home().then(|| (self.home_items(), files.recent.iter().map(|o| (PathBuf::from(&o.path), secs(o.at))).collect::<Vec<_>>(), secs(files.recent_since), files.hidden));
        let _ = std::thread::Builder::new().name("list".into()).spawn(move || {
            // Windows can take many seconds to look round the network: the computers it knows
            // of already are shown first, and the rest when they've been found.
            let stages: &[bool] = if fileops::net(&dir) == Some(fileops::Net::Root) { &[false, true] } else { &[true] };
            for &search in stages {
                let mut result = match home.take() {
                    Some((mut items, ours, since, hidden)) => {
                        unsafe {
                            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
                        }
                        // A folder's card says how much is in it. Kept in its size, one more
                        // than the count, so that nothing still means not counted: a folder
                        // on another computer isn't asked.
                        for it in items.iter_mut().filter(|it| it.special.is_none() && !fileops::remote(&it.path)) {
                            it.size = fileops::count_in(&it.path, hidden, 1000).map_or(0, |n| n as u64 + 1);
                        }
                        items.extend(fileops::recent(20, ours, since).into_iter().map(|r| {
                            let name = r.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                            let ext = r.path.extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
                            Item { name, path: r.path, dir: false, size: r.size, modified: r.modified, hidden: false, ext, special: None, date: std::cell::OnceCell::new(), day: std::cell::OnceCell::new() }
                        }));
                        Ok(items)
                    }
                    None => read_folder(&dir, search),
                };
                let mut leads = None;
                if result.is_err() {
                    match leads_to(&dir) {
                        Some(Ok(real)) => leads = Some(real),
                        Some(Err(e)) => result = Err(e),
                        None => {}
                    }
                }
                *slot.0.lock().unwrap() = Some(Listing { generation, result, leads, more: !search });
                slot.1.notify_all();
                unsafe {
                    let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_LISTED, WPARAM(0), LPARAM(0));
                }
            }
        });
    }

    fn on_listed(&mut self) {
        let Some(l) = self.listed.0.lock().unwrap().take() else { return };
        if l.generation != self.generation {
            return;
        }
        util::trace("files: listed");
        // Where it leads is no link itself, so this happens once at most.
        if let Some(real) = l.leads {
            let (select, scroll) = (self.select_after.take(), self.scroll_after.take().unwrap_or(0.0));
            return self.enter(real, select, scroll);
        }
        self.searching = l.more;
        // The same files stay selected through a refresh, and a press that's still down stays
        // on the file it was made on, wherever that is in the list now.
        let held = self.held();
        let pressed = self.pressed_on();
        if matches!(self.edit, Some(Edit::Rename { .. })) {
            self.edit = None;
        }
        // What the search found below stays on the end.
        let below = self.items.split_off(self.here.min(self.items.len()));
        match l.result {
            Ok(mut items) => {
                if !self.going.is_empty() {
                    items.retain(|it| !self.is_going(&it.path));
                }
                self.items = items;
                self.here = self.items.len();
                self.items.extend(below);
                self.error = None;
            }
            Err(e) => {
                self.items.clear();
                self.here = 0;
                self.error = Some(e);
            }
        }
        self.loading = false;
        self.hold(held);
        if self.arriving && !l.more {
            self.look_by_content();
        }
        self.size_folders();
        self.rebuild_rows();
        self.press_follow(pressed);
        if let Some(s) = self.scroll_after.take() {
            self.scroll = s;
        }
        if let Some(name) = self.select_after.take().map(|n| n.to_lowercase()) {
            if let Some(i) = self.items.iter().position(|it| it.name.to_lowercase() == name) {
                self.selected = HashSet::from([i]);
                self.focus = Some(i);
                self.anchor = Some(i);
                if let Some(row) = self.row_of(i) {
                    self.reveal(row);
                }
            }
        }
        if !self.select_many.is_empty() && self.error.is_none() {
            let many = std::mem::take(&mut self.select_many);
            let rows: Vec<usize> = (0..self.rows.len()).filter(|&r| many.contains(&self.items[self.rows[r]].path)).collect();
            if let Some(&first) = rows.first() {
                self.select_only(first);
                self.selected = rows.iter().map(|&r| self.rows[r]).collect();
                self.reveal(first);
            }
        }
        // Been to, and there: the Ctrl+K box will know it.
        if !l.more && std::mem::take(&mut self.visiting) && self.error.is_none() && self.pick.is_none() && !self.virtual_dir() {
            self.settings.files.went(&self.dir.to_string_lossy(), more::now());
        }
        if std::mem::take(&mut self.rename_after) {
            self.start_rename();
        }
        if std::mem::take(&mut self.arriving) {
            self.jump();
            self.arrive = Some((Instant::now(), std::mem::take(&mut self.heading)));
        }
        // Their icons can be on their way before the first frame is drawn.
        let g = self.geo();
        self.ensure_icons(g.visible(self.scroll));
        self.invalidate();
    }

    /// Which files are selected and where the keyboard is, by path: to put back with `hold`
    /// after the list has changed under them.
    fn held(&self) -> (HashSet<PathBuf>, Option<PathBuf>, Option<PathBuf>) {
        let path = |i: usize| self.items.get(i).map(|it| it.path.clone());
        (self.selected.iter().filter_map(|&i| path(i)).collect(), self.focus.and_then(path), self.anchor.and_then(path))
    }

    fn hold(&mut self, (selected, focus, anchor): (HashSet<PathBuf>, Option<PathBuf>, Option<PathBuf>)) {
        let find = |path: &Option<PathBuf>| path.as_ref().and_then(|p| self.items.iter().position(|it| it.path == *p));
        self.focus = find(&focus);
        self.anchor = find(&anchor);
        self.selected = if selected.is_empty() { HashSet::new() } else { self.items.iter().enumerate().filter(|(_, it)| selected.contains(&it.path)).map(|(i, _)| i).collect() };
    }

    /// Take some of what the search found off the list.
    fn keep_found(&mut self, keep: impl Fn(&Item) -> bool) {
        if self.items[self.here..].iter().all(&keep) {
            return;
        }
        let held = self.held();
        if matches!(self.edit, Some(Edit::Rename { .. })) {
            self.edit = None;
        }
        let mut at = 0;
        let here = self.here;
        self.items.retain(|it| {
            at += 1;
            at <= here || keep(it)
        });
        self.hold(held);
    }

    /// Look through the folders below for what's typed, once there's enough of it to go on.
    /// `again` reads them afresh, as a new search does by itself.
    fn seek(&mut self, again: bool) {
        let text = self.filter.text();
        if text.trim().chars().count() < 2 || self.virtual_dir() || self.error.is_some() {
            self.search.cancel();
            self.finding = None;
            self.sought.clear();
            self.found_total = 0;
            return self.keep_found(|_| false);
        }
        // What's found already and still matches stays put while the new search runs.
        let needle = crate::search::Needle::new(&text);
        self.keep_found(|it| needle.matches(&it.name));
        let again = again || self.sought.is_empty();
        self.sought = text;
        self.found_fresh.clear();
        self.found_total = self.items.len() - self.here;
        util::trace("files: search asked");
        self.finding = Some(self.search.start(&self.dir, &self.sought, self.settings.files.hidden, again, self.settings.files.everything && !self.own_engine));
        unsafe {
            SetTimer(Some(self.hwnd), TIMER_FORGET, 60_000, None);
        }
    }

    /// Files below may have been moved, renamed or deleted: if a search is showing, run it
    /// again on the folders as they are now.
    fn seek_afresh(&mut self) {
        if !self.sought.is_empty() {
            self.search.outdate();
            self.seek(true);
            self.rebuild_rows();
        }
    }

    /// The search has more to show.
    /// The file a press that's still down was made on, if it was made on a row: to keep the
    /// press on that file with `press_follow` when the rows are worked out afresh under it.
    fn pressed_on(&self) -> Option<Option<PathBuf>> {
        match self.press {
            Some(Press::Row { row, .. }) => Some(self.rows.get(row).map(|&i| self.items[i].path.clone())),
            _ => None,
        }
    }

    fn press_follow(&mut self, pressed: Option<Option<PathBuf>>) {
        let Some(on) = pressed else { return };
        let now = on.and_then(|path| self.rows.iter().position(|&i| self.items[i].path == path));
        match (&mut self.press, now) {
            (Some(Press::Row { row, .. }), Some(now)) => *row = now,
            // The file's gone: letting go does nothing.
            _ => self.press = None,
        }
    }

    fn on_found(&mut self) {
        let pressed = self.pressed_on();
        let mut changed = false;
        for batch in self.search.take() {
            if Some(batch.generation) != self.finding {
                continue;
            }
            if batch.unknown {
                // Everything doesn't keep track of this folder: View looks itself.
                self.own_engine = true;
                self.finding = Some(self.search.start(&self.dir, &self.sought, self.settings.files.hidden, true, false));
                continue;
            }
            changed = true;
            util::trace("files: found some");
            self.by_everything = batch.everything;
            self.found_total = batch.total;
            let have: HashMap<PathBuf, usize> = self.items.iter().enumerate().skip(self.here).map(|(i, it)| (it.path.clone(), i)).collect();
            for f in batch.found {
                if self.is_going(&f.path) {
                    continue;
                }
                if batch.fresh {
                    self.found_fresh.insert(f.path.clone());
                }
                let ext = if f.dir { String::new() } else { f.path.extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default() };
                let modified = f.modified.checked_sub(116_444_736_000_000_000).filter(|_| f.modified != 0).map(|t| std::time::UNIX_EPOCH + Duration::new(t / 10_000_000, (t % 10_000_000) as u32 * 100));
                // Listed already, from an older reading: it's as it is now that counts.
                if let Some(it) = have.get(&f.path).map(|&i| &mut self.items[i]) {
                    if batch.fresh && (it.size, it.modified, it.hidden) != (f.size, modified, f.hidden) {
                        (it.size, it.modified, it.hidden) = (f.size, modified, f.hidden);
                        (it.date, it.day) = Default::default();
                    }
                    continue;
                }
                self.items.push(Item { name: f.name, path: f.path, dir: f.dir, size: f.size, modified, hidden: f.hidden, ext, special: None, date: std::cell::OnceCell::new(), day: std::cell::OnceCell::new() });
            }
            if batch.done {
                // What an older reading of the folders had that isn't there now goes.
                let fresh = std::mem::take(&mut self.found_fresh);
                self.keep_found(|it| fresh.contains(&it.path));
                self.finding = None;
                util::trace("files: search done");
            }
        }
        if changed {
            let ours = match (self.selected.len(), self.selected.iter().next(), &self.first_pick) {
                (0, ..) => true,
                (1, Some(&i), Some(pick)) => self.items[i].path == *pick,
                _ => false,
            };
            self.rebuild_rows();
            self.press_follow(pressed);
            if ours && !self.rows.is_empty() {
                // Without scrolling back up to it, if the list has been scrolled meanwhile.
                let scroll = self.scroll;
                self.select_only(0);
                self.scroll = scroll;
                self.first_pick = Some(self.items[self.rows[0]].path.clone());
            }
            let g = self.geo();
            self.scroll = self.scroll.min(g.max_scroll());
            self.ensure_icons(g.visible(self.scroll));
            self.invalidate();
        }
    }

    /// Where a file the search found is, from the open folder down.
    fn whereabouts(&self, item: usize) -> Option<String> {
        // On Home, a file opened lately says which folder it's in.
        if self.home() {
            let it = &self.items[item];
            return if it.dir { None } else { it.path.parent().map(|p| p.to_string_lossy().into_owned()) };
        }
        if item < self.here {
            return None;
        }
        let parent = self.items[item].path.parent()?;
        Some(parent.strip_prefix(&self.dir).unwrap_or(parent).to_string_lossy().into_owned())
    }

    /// Work out which items show, and in what order: the folder's own first, then what was
    /// found below it.
    fn rebuild_rows(&mut self) {
        let needle = crate::search::Needle::new(&self.filter.text());
        // Home stays in the order it was put together in: folders, drives, then files by how
        // lately they were opened. Each has its heading.
        if self.home() {
            let part = |it: &Item| if it.special == Some(fileops::KIND_DRIVE) { 1 } else if it.dir { 0 } else { 2 };
            let rows: Vec<usize> = (0..self.items.len()).filter(|&i| (needle.is_empty() || needle.matches(&self.items[i].name)) && self.pick.as_ref().is_none_or(|p| p.shows(&self.items[i]))).collect();
            let mut groups: Vec<Group> = Vec::new();
            let mut last = None;
            for &i in &rows {
                let at = part(&self.items[i]);
                if last != Some(at) {
                    groups.push(Group { len: 0, label: ["Quick access", "Drives", "Recent"][at].to_string(), cards: at < 2 });
                    last = Some(at);
                }
                if let Some(group) = groups.last_mut() {
                    group.len += 1;
                }
            }
            return self.show_rows(rows, groups);
        }
        let f = &self.settings.files;
        let (hidden, sort, descending) = (f.hidden, f.sort, f.descending);
        let (items, here) = (&self.items, self.here);
        // Folders ahead of files, where that's wanted for this order; otherwise each takes its
        // place among the files.
        let folders_first = f.folders_first.applies(sort);
        // Sorted by date, the list can be split under headings. Then a heading's files stay
        // together whatever else is asked: folders come first under each, not ahead of them all.
        let grouping = f.group_dates;
        let today = (grouping.applies(sort) && !self.virtual_dir() && items.iter().any(|it| it.modified.is_some())).then(group::today);
        let filed = |it: &Item| today.as_ref().map_or(0, |today| group::key(grouping, it.day(), today));
        // A folder's size is what's been counted of it, where folders are counted: one not
        // counted yet comes before the smallest. Where they aren't, folders have none, and
        // stay together in the order of their names.
        let counted = f.folder_sizes.then_some(&self.sizes.known);
        let size = |it: &Item| if it.dir { counted.and_then(|known| known.get(&it.path).copied()) } else { Some(it.size) };
        // A picker shows the kind of file the program wants, and folders to find them in.
        let pick = self.pick.as_deref();
        let mut rows: Vec<usize> = (0..items.len()).filter(|&i| (hidden || !items[i].hidden) && (i >= here || needle.is_empty() || needle.matches(&items[i].name)) && pick.is_none_or(|p| p.shows(&items[i]))).collect();
        rows.sort_by(|&a, &b| {
            if (a < here) != (b < here) {
                return b.cmp(&a).reverse();
            }
            let (x, y) = (&items[a], &items[b]);
            let by_name = || view_core::natural::compare(&x.name, &y.name);
            let folders = if folders_first { y.dir.cmp(&x.dir) } else { std::cmp::Ordering::Equal };
            let groups = if descending { filed(y).cmp(&filed(x)) } else { filed(x).cmp(&filed(y)) };
            groups.then(folders).then_with(|| {
                let order = match sort {
                    FilesSort::Name => by_name(),
                    FilesSort::Modified => x.modified.cmp(&y.modified).then_with(by_name),
                    FilesSort::Kind => x.ext.cmp(&y.ext).then_with(by_name),
                    FilesSort::Size => size(x).cmp(&size(y)).then_with(by_name),
                };
                if descending { order.reverse() } else { order }
            })
        });
        // Nothing stays selected out of sight, where Delete would take it unseen.
        let mut groups: Vec<Group> = Vec::new();
        if let Some(today) = &today {
            // What a search found below starts its own headings, under the folder's own files.
            let mut last = None;
            for &i in &rows {
                let at = (i < here, filed(&items[i]));
                if last != Some(at) {
                    groups.push(Group { len: 0, label: group::label(grouping, at.1, today, group::long_date), cards: false });
                    last = Some(at);
                }
                if let Some(group) = groups.last_mut() {
                    group.len += 1;
                }
            }
        }
        self.show_rows(rows, groups);
    }

    /// These are the rows now, under these headings. Nothing stays selected out of sight.
    fn show_rows(&mut self, rows: Vec<usize>, groups: Vec<Group>) {
        self.groups = groups;
        let shown: HashSet<usize> = rows.iter().copied().collect();
        self.selected.retain(|i| shown.contains(i));
        self.focus = self.focus.filter(|i| shown.contains(i));
        self.anchor = self.anchor.filter(|i| shown.contains(i));
        self.rows = rows;
    }

    fn row_of(&self, item: usize) -> Option<usize> {
        self.rows.iter().position(|&i| i == item)
    }

    /// Scroll just far enough that a row is in view.
    fn reveal(&mut self, row: usize) {
        let g = self.geo();
        let c = g.cell(row, 0.0);
        // The first of a group brings its heading with it.
        let (top, bottom) = (c.top - g.lead(row) - g.list.top - g.pad_top, c.bottom - g.list.top + g.pad_top);
        if top < self.scroll {
            self.scroll = top;
        } else if bottom > self.scroll + g.view_h() {
            self.scroll = bottom - g.view_h();
        }
        self.scroll = self.scroll.clamp(0.0, g.max_scroll());
    }

    /// The address bar's steps: each folder on the way down to this one, with what it's called.
    fn crumbs(&self) -> Vec<(String, PathBuf)> {
        if fileops::is_home(&self.dir) {
            return vec![("Home".to_string(), self.dir.clone())];
        }
        // On the network the way down starts at "Network", then the computer, then its share.
        let whole = self.dir.to_string_lossy();
        if let Some(rest) = whole.strip_prefix("\\\\").filter(|r| !r.starts_with(['?', '.'])) {
            let mut out = vec![("Network".to_string(), PathBuf::from(fileops::NETWORK))];
            let mut path = String::from("\\");
            for part in rest.split('\\').filter(|p| !p.is_empty()) {
                path.push('\\');
                path.push_str(part);
                out.push((part.to_string(), PathBuf::from(&path)));
            }
            return out;
        }
        let mut out: Vec<(String, PathBuf)> = self
            .dir
            .ancestors()
            .map(|a| {
                let name = a.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| a.to_string_lossy().trim_end_matches('\\').to_string());
                (name, a.to_path_buf())
            })
            .filter(|(name, _)| !name.is_empty())
            .collect();
        out.reverse();
        out
    }

    // ---- The selection ----

    /// The selected files, in the order they're shown.
    fn selection(&self) -> Vec<PathBuf> {
        self.rows.iter().filter(|i| self.selected.contains(i)).map(|&i| self.items[i].path.clone()).collect()
    }

    fn select_only(&mut self, row: usize) {
        let Some(&item) = self.rows.get(row) else { return };
        self.selected = HashSet::from([item]);
        self.focus = Some(item);
        self.anchor = Some(item);
    }

    /// Put the keyboard on a row: alone, or with Shift, everything from the anchor to it.
    fn move_to(&mut self, row: usize, extend: bool) {
        let Some(&item) = self.rows.get(row) else { return };
        if extend {
            let from = self.anchor.and_then(|a| self.row_of(a)).unwrap_or(row);
            self.selected = self.rows[from.min(row)..=from.max(row)].iter().copied().collect();
            if self.anchor.is_none() {
                self.anchor = Some(item);
            }
        } else {
            self.selected = HashSet::from([item]);
            self.anchor = Some(item);
        }
        self.focus = Some(item);
        self.reveal(row);
    }

    // ---- Doing things ----

    pub fn act(&mut self, a: Act) {
        // With the settings showing there's no folder for any of the rest to be done to.
        if self.prefs.up && !matches!(a, Act::Jump | Act::NewTab | Act::ReopenTab | Act::CloseTab(_) | Act::CloseOthers(_) | Act::NextTab(_) | Act::GoTab(_) | Act::NewWindow | Act::Options | Act::Choose(..) | Act::Keys) {
            return;
        }
        if self.pick.is_some() && picking::no_use(a) {
            return;
        }
        if util::admin_window() && not_as_admin(a) {
            return self.say("That's for an ordinary View window, not an administrator's");
        }
        // A list of computers or shares has nothing in it to copy, rename or delete.
        let files_only = matches!(
            a,
            Act::Preview
                | Act::OpenWith
                | Act::OpenWithApp(_)
                | Act::Cut
                | Act::Copy
                | Act::Paste
                | Act::Rename
                | Act::Delete(_)
                | Act::Properties
                | Act::NewFolder
                | Act::NewText
                | Act::Terminal
                | Act::Zip
                | Act::Unzip(_)
                | Act::Shortcut
                | Act::Wallpaper
                | Act::Rotate(_)
                | Act::ShellMenu
                | Act::Duplicate
                | Act::SendTo(..)
                | Act::SendElsewhere(_)
        );
        // Home's files are real ones, to look at and open; its folders and drives stay put.
        let chosen = !self.selected.is_empty();
        let plain = chosen && self.selected.iter().all(|&i| self.items[i].special.is_none());
        let on_home = self.home()
            && match a {
                Act::Preview | Act::OpenWith | Act::OpenWithApp(_) => chosen,
                Act::Copy | Act::Properties => plain,
                _ => false,
            };
        if self.virtual_dir() && files_only && !on_home {
            return;
        }
        // Home is laid out its own way: it isn't sorted, grouped or shown as a grid.
        if self.home() && matches!(a, Act::Sort(_) | Act::Groups(_) | Act::Layout(_)) {
            return;
        }
        match a {
            Act::Open => self.open_selected(),
            Act::PickKind(kind) => self.pick_kind(kind),
            Act::Preview => {
                if let Some(it) = self.focus.or_else(|| self.selected.iter().next().copied()).map(|i| &self.items[i]) {
                    if !it.dir {
                        let path = it.path.clone();
                        if util::admin_window() {
                            self.open_ordinarily(&[path.clone()], true);
                        } else if let Ok(exe) = std::env::current_exe() {
                            let _ = std::process::Command::new(exe).arg(&path).spawn();
                        }
                        self.note_opened(&[path]);
                    }
                }
            }
            Act::OpenWith => {
                if let Some(p) = self.selection().first() {
                    shell::open_with(self.hwnd, p);
                }
            }
            Act::Cut | Act::Copy => {
                let paths = self.selection();
                if paths.is_empty() {
                    return;
                }
                if !shell::copy_files(self.hwnd, &paths, a == Act::Cut) {
                    self.say("The clipboard is busy. Try again in a moment");
                } else {
                    let what = if paths.len() == 1 { "1 item".to_string() } else { format!("{} items", paths.len()) };
                    self.say(&if a == Act::Cut { format!("{what} ready to move: paste where they should go") } else { format!("Copied {what}") });
                }
            }
            Act::Paste => {
                match shell::paste_files(self.hwnd) {
                    Ok(c) if !c.cut => {
                        self.transfer(c.paths, self.dir.clone(), false);
                    }
                    Ok(c) if self.cut_pasted.values().any(|moving| *moving == c.paths) => self.say("Those files are being moved already"),
                    Ok(c) => {
                        if let Some(token) = self.transfer_cut(c.paths.clone(), self.dir.clone(), true, true) {
                            self.cut_pasted.insert(token, c.paths);
                        }
                    }
                    Err(shell::NoFiles::Empty) => self.paste_as_file(),
                    Err(shell::NoFiles::Busy) => self.say("The clipboard is busy. Try again in a moment"),
                    Err(shell::NoFiles::Unreadable) => self.say("The files on the clipboard can't be read. Copy or cut them again"),
                }
            }
            Act::Jump => self.jump_open(going::Purpose::Go, Vec::new()),
            Act::SendTo(moving, to) => {
                if let Some(to) = self.destinations.get(to).cloned() {
                    self.send(self.selection(), to, moving);
                }
            }
            Act::SendElsewhere(moving) => {
                let files = self.selection();
                if !files.is_empty() {
                    self.jump_open(if moving { going::Purpose::Move } else { going::Purpose::Copy }, files);
                }
            }
            Act::CopyPath => {
                let paths = self.selection();
                let text = if paths.is_empty() { self.dir.to_string_lossy().into_owned() } else { paths.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>().join("\r\n") };
                if shell::copy_text(self.hwnd, &text) {
                    self.say("Copied the path");
                }
            }
            Act::Rename if self.selected.len() > 1 => self.batch_open(),
            Act::Rename => self.start_rename(),
            Act::Delete(forever) => self.bin(forever),
            Act::Properties => {
                let target = self.selection().into_iter().next().unwrap_or_else(|| self.dir.clone());
                shell::properties(self.hwnd, &target);
            }
            Act::NewFolder | Act::NewText => match if a == Act::NewFolder { fileops::new_folder(&self.dir) } else { fileops::new_text(&self.dir) } {
                Ok((path, id)) => {
                    self.clear_filter();
                    self.select_after = path.file_name().map(|n| n.to_string_lossy().into_owned());
                    self.rename_after = true;
                    if let Some(id) = id {
                        self.did(Undo::Made(path, id));
                    }
                    self.list();
                }
                Err(e) => self.say(&format!("Windows wouldn't make it here: {e}")),
            },
            Act::Refresh => {
                // Folders are counted afresh too.
                self.forget_sizes();
                self.list();
                self.refresh_drives();
                // Asked for by hand: however fresh what was read is, it's read again.
                self.search.outdate();
                self.seek(true);
            }
            Act::Sort(key) => {
                let f = &mut self.settings.files;
                if f.sort == key {
                    f.descending = !f.descending;
                } else {
                    f.sort = key;
                    // Newest and biggest first is what those two are sorted for.
                    f.descending = matches!(key, FilesSort::Modified | FilesSort::Size);
                }
                self.rebuild_rows();
                self.arrive = Some((Instant::now(), 0.0));
                self.look_changed();
            }
            Act::Groups(groups) => {
                self.settings.files.group_dates = groups;
                // Only dates make groups, so asking for them asks for that order too.
                if groups != DateGroups::Off && self.settings.files.sort != FilesSort::Modified && !self.virtual_dir() {
                    return self.act(Act::Sort(FilesSort::Modified));
                }
                self.rebuild_rows();
                self.arrive = Some((Instant::now(), 0.0));
                if let Some(row) = self.focus.and_then(|i| self.row_of(i)) {
                    self.reveal(row);
                }
            }
            Act::Layout(view) => {
                if self.settings.files.view != view {
                    self.arrive = Some((Instant::now(), 0.0));
                }
                self.settings.files.view = view;
                self.look_changed();
                self.scroll = 0.0;
                if let Some(row) = self.focus.and_then(|i| self.row_of(i)) {
                    self.reveal(row);
                }
                self.jump();
            }
            Act::Hidden => {
                self.settings.files.hidden = !self.settings.files.hidden;
                self.seek(false);
                self.rebuild_rows();
            }
            Act::Terminal => fileops::terminal(&self.dir),
            Act::Explorer => in_explorer(&self.dir),
            Act::NewWindow => {
                if let Ok(exe) = std::env::current_exe() {
                    let _ = std::process::Command::new(exe).args(["--new-window", "--files"]).arg(if self.prefs.up { PathBuf::from(fileops::HOME) } else { self.dir.clone() }).spawn();
                }
            }
            Act::SelectAll => self.selected = self.rows.iter().copied().collect(),
            Act::Back => {
                if let Some(v) = self.back.pop() {
                    self.forward.push(self.visit());
                    self.heading = -1.0;
                    self.enter(v.dir, v.focus, v.scroll);
                }
            }
            Act::Forward => {
                if let Some(v) = self.forward.pop() {
                    self.back.push(self.visit());
                    self.heading = 1.0;
                    self.enter(v.dir, v.focus, v.scroll);
                }
            }
            Act::Up => {
                if let Some(parent) = fileops::parent(&self.dir) {
                    // Arrive with the folder just left selected, to see where you were.
                    let from = self.crumbs().pop().map(|(name, _)| name);
                    self.back.push(self.visit());
                    self.forward.clear();
                    self.heading = -1.0;
                    self.enter(parent, from, 0.0);
                }
            }
            Act::EditPath => {
                let shown = if self.home() { "Home".to_string() } else { self.dir.to_string_lossy().into_owned() };
                self.edit = Some(Edit::Path(Field::with_text(&shown, 2048)));
                self.field_scroll = 0.0;
            }
            Act::ClearFilter => self.clear_filter(),
            Act::NewTab => self.new_tab(if self.settings.files.new_tab_home || self.prefs.up { PathBuf::from(fileops::HOME) } else { self.dir.clone() }, true),
            Act::GoTab(tab) => self.switch_tab(tab.min(self.tabs.len() - 1)),
            Act::ReopenTab => match self.closed.pop() {
                Some(tab) if self.tabs.len() < self.tabs_fit() => {
                    let at = self.tab + 1;
                    self.tabs.insert(at, tab);
                    self.switch_tab(at);
                }
                Some(tab) => {
                    self.closed.push(tab);
                    self.say("There's no room for another tab");
                }
                None => self.say("No closed tab to reopen"),
            },
            Act::OpenWithApp(app) => {
                if let (Some(handler), Some(path)) = (self.handlers.get(app), self.selection().first()) {
                    handler.open(path);
                    self.note_opened(&[path.clone()]);
                }
            }
            Act::Zip => self.zip_selected(),
            Act::Unzip(own_folder) => self.unzip_selected(own_folder),
            Act::CopyName => {
                let names: Vec<String> = self.rows.iter().filter(|i| self.selected.contains(i)).map(|&i| self.items[i].name.clone()).collect();
                if !names.is_empty() && shell::copy_text(self.hwnd, &names.join("\r\n")) {
                    self.say(if names.len() == 1 { "Copied the name" } else { "Copied the names" });
                }
            }
            Act::Shortcut => self.make_shortcuts(),
            Act::Pin => {
                let dirs: Vec<PathBuf> = self.rows.iter().filter(|i| self.selected.contains(i)).map(|&i| &self.items[i]).filter(|it| it.dir).map(|it| it.path.clone()).collect();
                self.pin(if dirs.is_empty() { vec![self.dir.clone()] } else { dirs });
            }
            Act::Unpin(pin) => {
                if let Some(dir) = self.pins().get(pin).cloned() {
                    self.unpin(&dir);
                }
            }
            Act::UnpinSelected => {
                for dir in self.selection() {
                    self.unpin(&dir);
                }
            }
            Act::ClearRecent => {
                self.clear_recent();
                self.relist_home();
            }
            Act::Side(what) => {
                let Some(dir) = self.side_menu.clone() else { return };
                match what {
                    Side::Open => self.go(dir),
                    Side::Tab => self.new_tab(dir, true),
                    Side::Window => {
                        if let Ok(exe) = std::env::current_exe() {
                            let _ = std::process::Command::new(exe).args(["--new-window", "--files"]).arg(dir).spawn();
                        }
                    }
                    Side::CopyPath => {
                        if shell::copy_text(self.hwnd, &dir.to_string_lossy()) {
                            self.say("Copied the path");
                        }
                    }
                    Side::Terminal => fileops::terminal(&dir),
                    Side::Explorer => in_explorer(&dir),
                    Side::Properties => shell::properties(self.hwnd, &dir),
                }
            }
            Act::Wallpaper => {
                if let Some(path) = self.selection().first() {
                    match shell::set_wallpaper(path) {
                        Ok(()) => self.say("Set as the desktop background"),
                        Err(e) => self.say(&e),
                    }
                }
            }
            Act::Rotate(clockwise) => self.rotate_selected(clockwise),
            Act::ShellMenu => {
                let paths = self.selection();
                let mut pt = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut pt);
                }
                if !shell::shell_menu(self.hwnd, &self.dir, &paths, pt.x, pt.y) {
                    self.say("Windows has no menu of its own for this");
                }
            }
            Act::Undo => self.undo(),
            Act::Duplicate => {
                // Beside the originals. A search's finds from several folders aren't half done.
                let paths = self.selection();
                if let Some(dir) = paths.first().and_then(|p| p.parent()).map(Path::to_path_buf) {
                    if paths.iter().any(|p| p.parent() != Some(dir.as_path())) {
                        return self.say("These are in different folders: duplicate one folder's at a time");
                    }
                    self.transfer(paths, dir, false);
                }
            }
            Act::Invert => self.selected = self.rows.iter().copied().filter(|i| !self.selected.contains(i)).collect(),
            Act::ThumbSize(size) => {
                self.settings.files.thumb = size;
                if self.settings.files.view != FilesView::Grid {
                    return self.act(Act::Layout(FilesView::Grid));
                }
                if let Some(row) = self.focus.and_then(|i| self.row_of(i)) {
                    self.reveal(row);
                }
                self.jump();
            }
            Act::Column(column) => {
                let f = &mut self.settings.files;
                match column {
                    0 => f.show_date = !f.show_date,
                    1 => f.show_type = !f.show_type,
                    _ => f.show_size = !f.show_size,
                }
            }
            Act::Compact => self.flip(Opt::Compact),
            Act::Everywhere => {
                self.look = self.look_now();
                self.settings.files.folders.clear();
                // A grid for folders of pictures would be a folder not opening this way.
                self.settings.files.auto_grid = false;
                self.save();
                self.say("Every folder opens this way now");
            }
            Act::Pane => {
                self.settings.files.preview = !self.settings.files.preview;
                // Asked for where it can't go, it says why nothing came.
                if self.settings.files.preview && self.home() {
                    self.say("The preview shows once you open a folder");
                } else if self.settings.files.preview && self.geo().pane <= 0.0 {
                    self.say("The window's too narrow for the preview");
                }
            }
            Act::Options => self.open_settings(),
            Act::Choose(choice, picked) => self.choose(choice, picked as usize),
            Act::Keys => self.show_sheet(Some(Sheet::Keys)),
            Act::FocusSearch => {
                self.search_lit = true;
                self.filter.select_all();
            }
            Act::OpenInTab => {
                let dirs: Vec<PathBuf> = self.rows.iter().filter(|i| self.selected.contains(i)).map(|&i| &self.items[i]).filter(|it| it.dir).map(|it| it.path.clone()).take(12).collect();
                // The first is gone to; the rest wait behind it, in the order they're listed.
                let first = self.tabs.len();
                for dir in dirs {
                    self.new_tab(dir, false);
                }
                self.switch_tab(first);
            }
            Act::CloseTab(tab) => self.close_tab(tab),
            Act::CloseOthers(tab) => {
                if tab < self.tabs.len() {
                    self.switch_tab(tab);
                    self.tabs.swap(0, tab);
                    self.tabs.truncate(1);
                    self.tab = 0;
                }
            }
            Act::NextTab(on) => {
                let n = self.tabs.len();
                self.switch_tab(if on { (self.tab + 1) % n } else { (self.tab + n - 1) % n });
            }
            Act::Reveal => {
                let found = self.focus.filter(|i| self.selected.contains(i)).or_else(|| self.selected.iter().next().copied()).map(|i| self.items[i].path.clone());
                if let Some((parent, name)) = found.as_ref().and_then(|p| Some((p.parent()?, p.file_name()?))) {
                    self.back.push(self.visit());
                    self.forward.clear();
                    self.heading = 1.0;
                    self.enter(parent.to_path_buf(), Some(name.to_string_lossy().into_owned()), 0.0);
                }
            }
        }
        self.invalidate();
    }

    fn clear_filter(&mut self) {
        if !self.filter.is_empty() {
            self.filter = Field::new(200);
            self.seek(false);
            self.rebuild_rows();
            if let Some(row) = self.focus.and_then(|i| self.row_of(i)) {
                self.reveal(row);
            }
            self.jump();
        }
    }

    /// Enter or a double click: into a folder, or the files with whatever Windows opens them with.
    fn open_selected(&mut self) {
        // In a picker that's picking them, not opening them.
        if self.pick.is_some() {
            return self.pick_accept(true);
        }
        let picked: Vec<usize> = self.rows.iter().copied().filter(|i| self.selected.contains(i)).collect();
        if let [one] = picked[..] {
            if self.items[one].dir {
                return self.go(self.items[one].path.clone());
            }
        }
        // A slip with a whole folder selected shouldn't open hundreds of windows.
        let files: Vec<PathBuf> = picked.iter().filter(|&&i| !self.items[i].dir).take(16).map(|&i| self.items[i].path.clone()).collect();
        if util::admin_window() {
            self.open_ordinarily(&files, false);
        } else {
            for path in &files {
                shell::open_default(path);
            }
        }
        self.note_opened(&files);
    }

    /// From an administrator's window: open files the way the desktop would, so that nothing
    /// they start has an administrator's rights.
    fn open_ordinarily(&mut self, files: &[PathBuf], viewer: bool) {
        if files.is_empty() {
            return;
        }
        let mut ok = true;
        for path in files {
            ok &= match std::env::current_exe() {
                Ok(exe) if viewer => crate::explorer::open_from_desktop(&exe, Some(path)),
                _ => crate::explorer::open_from_desktop(path, None),
            };
        }
        self.say(if ok { "Opened with ordinary rights. If it's refused, copy it out first" } else { "Windows couldn't open this without administrator rights" });
    }

    fn start_rename(&mut self) {
        let Some(item) = self.focus.filter(|i| self.selected.contains(i)).or_else(|| self.selected.iter().next().copied()) else { return };
        let it = &self.items[item];
        let mut field = Field::with_text(&it.name, 255);
        // Only the name is selected, so typing leaves the extension be.
        if !it.dir {
            if let Some(dot) = it.name.rfind('.').filter(|&d| d > 0) {
                field.anchor = 0;
                field.caret = it.name[..dot].chars().count();
            }
        }
        self.selected = HashSet::from([item]);
        self.focus = Some(item);
        if let Some(row) = self.row_of(item) {
            self.reveal(row);
        }
        self.edit = Some(Edit::Rename { item, field });
        self.field_scroll = 0.0;
        self.invalidate();
    }

    /// Enter in a text box: go to the path typed, or give the file its new name.
    fn commit_edit(&mut self) {
        match self.edit.take() {
            Some(Edit::Path(field)) => {
                if field.text().trim().eq_ignore_ascii_case("home") {
                    return self.go(PathBuf::from(fileops::HOME));
                }
                let typed = fileops::typed_path(&field.text());
                let target = if typed.is_relative() { self.dir.join(&typed) } else { typed };
                // A computer's name alone, or "Network": one of the network's lists.
                let place = if field.text().trim().eq_ignore_ascii_case("network") { Some(fileops::Net::Root) } else { fileops::net(&target) };
                if let Some(place) = place {
                    self.go(PathBuf::from(match place {
                        fileops::Net::Root => fileops::NETWORK.to_string(),
                        fileops::Net::Server(name) => format!("\\\\{name}"),
                    }));
                } else if target.is_dir() {
                    self.go(target);
                } else if target.is_file() {
                    let name = target.file_name().map(|n| n.to_string_lossy().into_owned());
                    if let Some(parent) = target.parent() {
                        self.go(parent.to_path_buf());
                        self.select_after = name;
                    }
                } else {
                    self.say("Windows can't find that folder");
                    self.edit = Some(Edit::Path(field));
                }
            }
            Some(Edit::Rename { item, field }) => {
                let Some(it) = self.items.get(item) else { return };
                let name = field.text().trim().trim_end_matches('.').to_string();
                // Left as it was, nothing is renamed.
                if name.is_empty() || name == it.name || field.text() == it.name {
                    return self.invalidate();
                }
                if name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) {
                    self.say("A name can't have any of these in it: \\ / : * ? \" < > |");
                    self.edit = Some(Edit::Rename { item, field });
                    return;
                }
                let to = it.path.with_file_name(&name);
                // Windows won't put it in place of something else, even something that turned
                // up this instant. A change of capitals only is the same file, and goes through.
                match fileops::rename_new(&it.path, &to) {
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                        self.say("There's already something with that name here");
                        self.edit = Some(Edit::Rename { item, field });
                        return;
                    }
                    Ok(()) => {
                        let was = it.path.clone();
                        if let Some(stamp) = Stamp::of(&to) {
                            self.did(Undo::Renamed(vec![(was, to, stamp)]));
                        }
                        self.select_after = Some(name);
                        self.list();
                        self.seek_afresh();
                    }
                    Err(e) => {
                        let path = it.path.clone();
                        if !self.rename_failed(path, &e) {
                            self.say(&format!("Windows wouldn't rename it: {e}"));
                        }
                    }
                }
            }
            None => {}
        }
        self.invalidate();
    }

    fn refresh_drives(&self) {
        let (slot, hwnd) = (self.drives_slot.clone(), self.hwnd.0 as isize);
        let _ = std::thread::Builder::new().name("drives".into()).spawn(move || {
            *slot.lock().unwrap() = Some(fileops::drives());
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_DRIVES, WPARAM(0), LPARAM(0));
            }
        });
    }

    // ---- Icons ----

    /// Have the icons for these rows asked for, and what their kinds are called known.
    fn ensure_icons(&mut self, rows: std::ops::Range<usize>) {
        let home = self.home();
        for row in rows {
            let Some(it) = self.rows.get(row).map(|&i| &self.items[i]) else { break };
            let kind = it.kind_key();
            if !self.kinds.contains_key(kind) {
                self.kinds.insert(kind.to_string(), Kind { type_name: fileops::kind_name(kind), icon: None, born: None });
                let _ = self.icon_tx.send(Ask::Kind(kind.to_string()));
            }
            // Home's folders and drives have pictures of their own: Downloads', a disk's.
            if ((home && it.dir) || (!it.dir && fileops::own_icon(&it.ext))) && self.icon_asked.insert(it.path.clone()) {
                let _ = self.icon_tx.send(Ask::File(it.path.clone()));
            }
        }
    }

    fn take_icons(&mut self) {
        let done = std::mem::take(&mut *self.icon_done.lock().unwrap());
        let Some(gpu) = &self.gpu else { return };
        let now = Instant::now();
        for got in done {
            match got {
                Got::Kind(kind, bitmap) => {
                    if let Some(k) = self.kinds.get_mut(&kind) {
                        k.icon = bitmap.and_then(|b| gpu.upload(&b));
                        k.born = Some(now);
                    }
                }
                // Only for the folder that's showing: the rest were asked for somewhere since left.
                Got::File(path, bitmap) => {
                    if self.icon_asked.contains(&path) {
                        self.file_icons.insert(path, bitmap.and_then(|b| gpu.upload(&b)).map(|t| (t, now)));
                    }
                }
            }
        }
        self.invalidate();
    }

    // ---- Drawing ----

    fn paint(&mut self) {
        let Some(gpu) = self.gpu.take() else { return };
        let now = Instant::now();
        // A frame that follows another moves by the time between them; the first, by one frame.
        let dt = self.last_frame.map_or(1.0 / 60.0, |t| (now - t).as_secs_f32()).clamp(0.001, 0.05);
        // The list sliding under a still mouse changes what the mouse is on.
        if self.scroll_shown != self.scroll && self.tracking && self.press.is_none() {
            let mut pt = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut pt);
                let _ = ScreenToClient(self.hwnd, &mut pt);
            }
            self.hover = self.hit(pt.x as f32, pt.y as f32);
        }
        let mut moving = self.box_scroll(dt);
        self.box_select();
        let mut fades = std::mem::take(&mut self.fades);
        fades.begin(dt, self.motion);
        let scrolled = self.scroll_shown;
        moving |= draw::paint(self, &gpu, &mut fades, dt);
        // What the box touches is worked out from where the list had got to: once more, then.
        moving |= self.scroll_shown != scrolled && self.boxed().is_some();
        moving |= fades.end();
        // A menu the wheel put away goes with the list, and is gone in a twentieth of a second.
        let (ms, at) = (self.fade_ms(), self.scroll_shown.round());
        if let Some((fading, from)) = &mut self.fading {
            let dy = from.map_or(0, |from| (from - at) as i32);
            if fading.step(dy, ms) {
                moving = true;
            } else {
                self.fading = None;
            }
        }
        self.fades = fades;
        let shown = gpu.end();
        self.gpu = Some(gpu);
        // Where the screen doesn't set the pace itself, frames still don't come faster than
        // anyone could see.
        if moving {
            std::thread::sleep(Duration::from_millis(6).saturating_sub(now.elapsed()));
        }
        if util::tracing() {
            util::trace(&format!("files: drawn in {:.2} ms, {} files{}", now.elapsed().as_secs_f64() * 1000.0, self.rows.len(), if moving { ", moving" } else { "" }));
        }
        match shown {
            Err(_) => self.lost_device(),
            // Something is still on its way: draw again, at the screen's own pace. Not while
            // the window is covered, when there's no pace to keep and nobody to see it.
            Ok(visible) => {
                self.last_frame = (moving && visible).then_some(now);
                if moving && visible {
                    self.invalidate();
                }
            }
        }
    }

    /// The GPU went away (a driver update, a remote session): start over with a new one.
    fn lost_device(&mut self) {
        self.gpu = None;
        self.kinds.clear();
        self.file_icons.clear();
        self.icon_asked.clear();
        self.thumbs.reset();
        self.d3d = crate::gfx::create_d3d();
        let (w, h) = self.client_size();
        if let Some(d3d) = &self.d3d {
            self.gpu = Gpu::new(self.hwnd, d3d, w as u32, h as u32).ok();
        }
        self.invalidate();
    }

    // ---- The mouse ----

    fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        if self.edit.is_some() && self.field_hit.as_ref().is_some_and(|(_, _, area)| inside(area, x, y)) {
            return Some(Hit::Field);
        }
        if let Some(&(_, hit)) = self.hits.iter().rev().find(|(r, _)| inside(r, x, y)) {
            return Some(hit);
        }
        // The settings have no list of files under the rest.
        if self.prefs.up {
            return None;
        }
        let g = self.geo();
        match g.row_at(x, y, self.scroll_shown.round()) {
            Some(row) => Some(Hit::Row(row)),
            None if inside(&g.list, x, y) => Some(Hit::List),
            None => None,
        }
    }

    /// Put the caret where the text box was clicked; with `extend`, select up to there.
    fn field_click(&mut self, x: f32, extend: bool) {
        let Some((layout, ox, _)) = &self.field_hit else { return };
        let units = units_at(layout, x - ox);
        if let Some(Edit::Path(f) | Edit::Rename { field: f, .. }) = &mut self.edit {
            f.place(f.from_units(units), extend);
        }
        self.invalidate();
    }

    /// Tell Windows which folder this window shows, while folders are View's to open, so a
    /// "Show in folder" elsewhere comes here. Home, the network and the settings aren't
    /// folders Windows could ask for.
    pub(super) fn shell_sync(&mut self) {
        // A picker isn't a folder window: nothing is shown in it from elsewhere.
        let dir = (self.folders_ours && !util::admin_window() && self.pick.is_none() && !self.virtual_dir()).then(|| self.dir.clone());
        match (dir, &mut self.shell) {
            (None, _) => self.shell = None,
            (Some(dir), Some(there)) => there.navigate(&dir),
            (Some(dir), None) => self.shell = crate::shellwin::register(self.hwnd, WM_SHELLSELECT, &dir),
        }
    }

    /// Another program asked for a file to be picked out here. It asked of the folder that
    /// was showing then, which may have been left since.
    fn shell_select(&mut self, path: PathBuf, flags: u32) {
        let here = path.parent().is_some_and(|p| p.to_string_lossy().eq_ignore_ascii_case(&self.dir.to_string_lossy()));
        let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()).filter(|_| here && !self.virtual_dir()) else { return };
        self.leave_fields();
        // A search would hide it.
        if !self.filter.is_empty() {
            self.clear_filter();
        }
        let lower = name.to_lowercase();
        match self.items.iter().position(|it| it.name.to_lowercase() == lower) {
            Some(i) => {
                if flags & crate::shellwin::DESELECT_OTHERS != 0 || flags & crate::shellwin::SELECT == 0 {
                    self.selected.clear();
                }
                self.selected.insert(i);
                self.focus = Some(i);
                self.anchor = Some(i);
                if let Some(row) = self.row_of(i) {
                    self.reveal(row);
                }
            }
            // Not read yet, or too new to have been: it's picked out when the folder arrives.
            None => {
                self.select_after = Some(name);
                if !self.loading {
                    self.list();
                }
            }
        }
        unsafe {
            if IsIconic(self.hwnd).as_bool() {
                let _ = ShowWindow(self.hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(self.hwnd);
        }
        self.invalidate();
    }

    /// Done with whichever text box was being typed in: a new name is kept, a path dropped,
    /// and the search box is no longer the one lit.
    fn leave_fields(&mut self) {
        if self.edit.is_none() && !self.search_lit {
            return;
        }
        match self.edit {
            Some(Edit::Rename { .. }) => self.commit_edit(),
            Some(Edit::Path(_)) => self.edit = None,
            None => {}
        }
        self.search_lit = false;
        self.invalidate();
    }

    fn on_mouse_down(&mut self, x: f32, y: f32, double: bool) {
        let hit = self.hit(x, y);
        let ctrl = self.held_key(VK_CONTROL);
        let shift = self.held_key(VK_SHIFT);
        // A click anywhere else is done with the text box: a new name is kept, a path dropped.
        if hit != Some(Hit::Field) {
            match self.edit {
                Some(Edit::Rename { .. }) => self.commit_edit(),
                Some(Edit::Path(_)) => self.edit = None,
                None => {}
            }
        }
        self.side_focus = None;
        if hit != Some(Hit::FilterBox) {
            self.search_lit = false;
        }
        if let Some(pick) = self.pick.as_mut().filter(|_| hit != Some(Hit::Name)) {
            pick.typing = false;
        }
        self.prefs.keys = false;
        // With a sheet up, a picker's bar under it is as much outside it as the rest.
        if self.sheet.is_some() && matches!(hit, Some(Hit::Name | Hit::Kind | Hit::Accept | Hit::Cancel | Hit::Foot)) {
            return self.show_sheet(None);
        }
        match hit {
            Some(Hit::SheetField(which)) => {
                match self.sheet {
                    Some(Sheet::Rename) => self.batch_mouse(which, x, shift, double),
                    _ => self.jump_mouse(x, shift, double),
                }
                if !double {
                    self.press = Some(Press::SheetField(which));
                    unsafe { SetCapture(self.hwnd) };
                }
            }
            Some(Hit::GoRow(row)) => {
                self.jump.at = row;
                self.jump_enter(ctrl);
            }
            Some(Hit::Way(way)) => self.batch_way(way),
            Some(Hit::Case) => self.batch_case(),
            Some(Hit::SheetOk) => self.batch_apply(),
            Some(Hit::SheetCancel) => self.show_sheet(None),
            Some(Hit::Name) => self.pick_name_click(x, shift, double),
            Some(Hit::Kind) => self.pick_kind_menu(),
            Some(Hit::Accept) => self.pick_accept(false),
            Some(Hit::Cancel) => self.pick_cancel(),
            Some(Hit::Foot) => {}
            Some(Hit::SheetOut | Hit::SheetClose) => self.show_sheet(None),
            Some(Hit::SheetIn | Hit::Pane) => {}
            Some(Hit::Opt(opt)) => self.flip(opt),
            Some(Hit::Nav(page)) => {
                if page != self.prefs.page {
                    self.prefs = more::Prefs { up: true, page, ..more::Prefs::default() };
                }
            }
            Some(Hit::Choice(choice)) => self.choice_menu(choice),
            Some(Hit::Push(push)) => self.push(push),
            Some(Hit::PaneToggle) => self.act(Act::Pane),
            Some(Hit::Divider) => {
                self.press = Some(Press::Divider);
                unsafe { SetCapture(self.hwnd) };
            }
            Some(Hit::Pin(i)) => {
                if let Some(dir) = self.pins().get(i).cloned() {
                    self.go(dir);
                }
            }
            Some(Hit::Open(i)) => {
                if let Some(dir) = self.open_folders().into_iter().nth(i) {
                    self.go(dir);
                }
            }
            Some(Hit::Field) => {
                if double {
                    if let Some(Edit::Path(f) | Edit::Rename { field: f, .. }) = &mut self.edit {
                        f.select_all();
                    }
                } else {
                    self.field_click(x, shift);
                    self.press = Some(Press::Field);
                    unsafe { SetCapture(self.hwnd) };
                }
            }
            Some(Hit::Back) => self.act(Act::Back),
            Some(Hit::Forward) => self.act(Act::Forward),
            Some(Hit::Up) => self.act(Act::Up),
            Some(Hit::Refresh) => self.act(Act::Refresh),
            Some(Hit::Crumb(i)) => {
                if let Some((_, path)) = self.crumbs().into_iter().nth(i) {
                    self.go(path);
                }
            }
            Some(Hit::PathBox) => self.act(Act::EditPath),
            Some(Hit::ClearFilter) => self.act(Act::ClearFilter),
            Some(Hit::StopCopy) => self.stop_copies(),
            Some(Hit::Admin) => self.open_as_admin(),
            Some(Hit::FilterBox) => self.act(Act::FocusSearch),
            Some(Hit::ViewToggle) => self.act(Act::Layout(if self.settings.files.view == FilesView::Grid { FilesView::Details } else { FilesView::Grid })),
            Some(Hit::More) => self.more_menu(),
            Some(Hit::Place(i)) => {
                if let Some(p) = self.places.get(i) {
                    self.go(p.path.clone());
                }
            }
            Some(Hit::Drive(i)) => {
                if let Some(d) = self.drives.get(i) {
                    self.go(d.root.clone());
                }
            }
            Some(Hit::Network) => self.go(PathBuf::from(fileops::NETWORK)),
            Some(Hit::Tab(i)) => self.switch_tab(i),
            Some(Hit::TabClose(i)) => self.close_tab(i),
            Some(Hit::NewTab) => self.act(Act::NewTab),
            Some(Hit::Header(key)) => self.act(Act::Sort(key)),
            Some(Hit::Scroll) => {
                let g = self.geo();
                if let Some((track, thumb)) = g.scroll_bar(self.scroll_shown) {
                    let thumb_h = thumb.bottom - thumb.top;
                    // On the thumb, it's held where it was caught; off it, it jumps to the mouse.
                    let grab = if inside(&thumb, x, y) { y - thumb.top } else { thumb_h / 2.0 };
                    self.press = Some(Press::Thumb { grab });
                    self.drag_thumb(&g, track, thumb_h, y, grab);
                    unsafe { SetCapture(self.hwnd) };
                }
            }
            Some(Hit::Row(row)) => {
                let item = self.rows[row];
                if double && !ctrl && !shift {
                    // With one click to open, the first of the two has opened it already.
                    if !self.settings.files.single_click {
                        self.open_selected();
                    }
                    return;
                }
                // Beside a file's name there's nothing of the file to take hold of, so dragging
                // from there draws a box, unless it's selected already. In a list of places,
                // which can't be dragged out, it does wherever it starts.
                let toggle = ctrl;
                let around = (self.virtual_dir() || (!self.on_file(row, x, y) && (ctrl || !self.selected.contains(&item)))).then(|| Around { before: if ctrl || shift { self.selection().into_iter().collect() } else { HashSet::new() }, toggle });
                let mut collapse = false;
                if ctrl {
                    if !self.selected.remove(&item) {
                        self.selected.insert(item);
                    }
                    self.focus = Some(item);
                    self.anchor = Some(item);
                } else if shift {
                    self.move_to(row, true);
                } else if self.selected.contains(&item) && self.selected.len() > 1 {
                    self.focus = Some(item);
                    collapse = true;
                } else {
                    self.select_only(row);
                }
                self.press = Some(Press::Row { row, x, y, collapse, plain: !ctrl && !shift, around });
                unsafe { SetCapture(self.hwnd) };
            }
            Some(Hit::List) => {
                if !ctrl && !shift {
                    self.selected.clear();
                }
                let around = Around { before: self.selection().into_iter().collect(), toggle: ctrl };
                self.press = Some(Press::Box(Boxed { from: (x, y + self.scroll_shown), to: (x, y), drawn: false, around }));
                unsafe { SetCapture(self.hwnd) };
            }
            None => {
                if !ctrl && !shift {
                    self.selected.clear();
                }
            }
        }
        self.invalidate();
    }

    /// Whether a point in a row is on the file itself, its icon or its name, and not on the
    /// empty space beside them.
    fn on_file(&self, row: usize, x: f32, y: f32) -> bool {
        let g = self.geo();
        let px = |d: f32| (d * g.s).round();
        let b = g.band(row);
        if b.cards {
            return true;
        }
        let c = g.cell(row, self.scroll_shown.round());
        let wide = |size: f32| {
            let name = self.shown_name(&self.items[self.rows[row]]);
            self.text.format(px(size), 400, Align::Left, false).and_then(|f| self.text.layout(name, &f, 10_000.0, 100.0)).map_or(0.0, |l| Text::size(&l).0)
        };
        if g.grid {
            let mid = (c.left + c.right) / 2.0;
            let picture = c.top + px(10.0) + g.thumb;
            let half = if y < picture + px(3.0) { g.thumb / 2.0 } else { (wide(12.0) / 2.0 + px(4.0)).min(g.cell_w / 2.0 - px(8.0)) };
            return y >= c.top + px(10.0) && y < picture + px(28.0) && (x - mid).abs() <= half;
        }
        let left = c.left + if g.row_h < px(30.0) { px(36.0) } else { px(42.0) };
        x < (left + wide(13.0) + px(6.0)).min(g.name_right())
    }

    /// The box being drawn, if there is one: where it is in the window.
    fn boxed(&self) -> Option<D2D_RECT_F> {
        let Some(Press::Box(Boxed { from, to, drawn: true, .. })) = &self.press else { return None };
        let l = self.geo().list;
        // Held to the list, though the mouse can be dragged off it.
        let (x, y) = (to.0.clamp(l.left, l.right), to.1.clamp(l.top, l.bottom));
        let (x0, y0) = (from.0, from.1 - self.scroll_shown);
        Some(D2D_RECT_F { left: x0.min(x), top: y0.min(y), right: x0.max(x), bottom: y0.max(y) })
    }

    /// Select what the box touches, with what was selected before it. What was is kept by path,
    /// since the files can be read again while it's being drawn.
    fn box_select(&mut self) {
        let Some(mut r) = self.boxed() else { return };
        r.top += self.scroll_shown;
        r.bottom += self.scroll_shown;
        let inside = self.geo().within(&r);
        let Some(Press::Box(Boxed { from, to, around, .. })) = &self.press else { return };
        let mut now: HashSet<usize> = if around.before.is_empty() { HashSet::new() } else { self.rows.iter().copied().filter(|&i| around.before.contains(&self.items[i].path)).collect() };
        for row in inside.iter().cloned().flatten() {
            let Some(&item) = self.rows.get(row) else { continue };
            if !now.insert(item) && around.toggle {
                now.remove(&item);
            }
        }
        // The keyboard is left at the end the mouse is at, so Shift and the arrows go on from it.
        if let (Some(first), Some(last)) = (inside.first().map(|r| r.start), inside.last().map(|r| r.end - 1)) {
            let (start, end) = if to.1 + self.scroll_shown < from.1 { (last, first) } else { (first, last) };
            self.anchor = self.rows.get(start).copied();
            self.focus = self.rows.get(end).copied();
        }
        self.selected = now;
    }

    /// With the mouse held above or below the list, the list scrolls, faster the further off it
    /// is. True if it did.
    fn box_scroll(&mut self, dt: f32) -> bool {
        let Some(Press::Box(Boxed { to, drawn: true, .. })) = &self.press else { return false };
        let g = self.geo();
        let off = if to.1 < g.list.top { to.1 - g.list.top } else { (to.1 - g.list.bottom).max(0.0) };
        if off == 0.0 {
            return false;
        }
        let speed = (off.abs() * 14.0).clamp(160.0 * g.s, 2600.0 * g.s) * off.signum();
        let was = self.scroll;
        self.scroll = (self.scroll + speed * dt).clamp(0.0, g.max_scroll());
        self.scroll != was
    }

    /// Put the box away and the selection back to what it was. False if there wasn't one.
    fn box_drop(&mut self) -> bool {
        if !matches!(self.press, Some(Press::Box(Boxed { drawn: true, .. }))) {
            return false;
        }
        if let Some(Press::Box(b)) = self.press.take() {
            self.selected = self.rows.iter().copied().filter(|&i| b.around.before.contains(&self.items[i].path)).collect();
        }
        unsafe {
            let _ = ReleaseCapture();
        }
        true
    }

    fn drag_thumb(&mut self, g: &Geo, track: D2D_RECT_F, thumb_h: f32, y: f32, grab: f32) {
        let room = (track.bottom - track.top - thumb_h).max(1.0);
        self.scroll = ((y - grab - track.top) / room).clamp(0.0, 1.0) * g.max_scroll();
        self.jump();
        self.invalidate();
    }

    fn on_mouse_move(&mut self, x: f32, y: f32) {
        if !self.tracking {
            let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.hwnd, dwHoverTime: 0 };
            unsafe {
                let _ = TrackMouseEvent(&mut t);
            }
            self.tracking = true;
        }
        match self.press {
            Some(Press::Thumb { grab }) => {
                let g = self.geo();
                if let Some((track, thumb)) = g.scroll_bar(self.scroll) {
                    self.drag_thumb(&g, track, thumb.bottom - thumb.top, y, grab);
                }
                return;
            }
            Some(Press::Field) => return self.field_click(x, true),
            Some(Press::Name) => return self.pick_name_drag(x, true),
            Some(Press::SheetField(which)) => {
                return match self.sheet {
                    Some(Sheet::Rename) => self.batch_mouse(which, x, true, false),
                    Some(Sheet::Go) => self.jump_mouse(x, true, false),
                    _ => {}
                };
            }
            Some(Press::Divider) => {
                // The pane's edge follows the mouse, between a sliver and most of the window.
                let g = self.geo();
                let width = ((g.w - x) / g.s).clamp(220.0, 1200.0);
                self.settings.files.preview_width = width as u32;
                return self.invalidate();
            }
            Some(Press::Box(_)) => {
                let far = 4.0 * self.scale();
                let scroll = self.scroll_shown;
                if let Some(Press::Box(b)) = &mut self.press {
                    b.to = (x, y);
                    b.drawn |= (x - b.from.0).abs() > far || (y + scroll - b.from.1).abs() > far;
                }
                self.hover = None;
                return self.invalidate();
            }
            Some(Press::Row { x: x0, y: y0, around: Some(_), .. }) => {
                let far = 4.0 * self.scale();
                if (x - x0).abs() > far || (y - y0).abs() > far {
                    let from = (x0, y0 + self.scroll_shown);
                    if let Some(Press::Row { around: Some(around), .. }) = self.press.take() {
                        self.press = Some(Press::Box(Boxed { from, to: (x, y), drawn: true, around }));
                    }
                    self.hover = None;
                    self.invalidate();
                }
                return;
            }
            Some(Press::Row { x: x0, y: y0, .. }) => {
                let far = 6.0 * self.scale();
                if ((x - x0).abs() > far || (y - y0).abs() > far) && !self.virtual_dir() {
                    self.press = None;
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    let paths = self.selection();
                    // A test's mouse has no button down: a real drag would drop the files at
                    // once, wherever the actual pointer happened to be.
                    #[cfg(debug_assertions)]
                    if unsafe { GetKeyState(VK_LBUTTON.0 as i32) } >= 0 {
                        return self.say(&format!("Would drag {}", paths.len()));
                    }
                    self.dragging = true;
                    fileops::drag(&paths);
                    self.dragging = false;
                    self.dragged = Some((paths, Instant::now()));
                    self.invalidate();
                }
                return;
            }
            None => {}
        }
        let hit = self.hit(x, y);
        if hit != self.hover {
            // The folder under the mouse is the one chosen, once the mouse has been moved to it.
            if let Some(Hit::GoRow(row)) = hit {
                self.jump.at = row;
            }
            self.hover = hit;
            self.invalidate();
        }
    }

    fn on_mouse_up(&mut self) {
        // Where the mouse was let go counts, whether or not it's been drawn yet.
        self.box_select();
        // Taken first: letting the mouse go tells this window it's lost it, there and then,
        // which forgets the press.
        let press = self.press.take();
        unsafe {
            let _ = ReleaseCapture();
        }
        if matches!(press, Some(Press::Box(_))) {
            self.invalidate();
        }
        if let Some(Press::Row { row, collapse, plain, .. }) = press {
            if collapse {
                self.select_only(row);
            }
            // Let go without dragging, where one click is all it takes to open.
            if plain && self.settings.files.single_click && self.rows.get(row).is_some_and(|i| self.selected.contains(i)) {
                self.open_selected();
            }
            self.invalidate();
        }
    }

    fn on_right_click(&mut self, x: f32, y: f32) {
        if self.edit.is_some() {
            return;
        }
        match self.hit(x, y) {
            Some(Hit::Row(row)) => {
                if !self.selected.contains(&self.rows[row]) {
                    self.select_only(row);
                }
            }
            Some(Hit::List) => self.selected.clear(),
            Some(Hit::Tab(i) | Hit::TabClose(i)) => return self.tab_menu(i),
            Some(hit @ (Hit::Place(_) | Hit::Pin(_) | Hit::Open(_) | Hit::Drive(_) | Hit::Network)) => return self.side_menu(hit, false),
            _ => return,
        }
        self.paint();
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        self.context_menu(pt.x, pt.y);
    }

    fn on_wheel(&mut self, wp: WPARAM, lp: LPARAM) {
        let delta = ((wp.0 >> 16) & 0xFFFF) as i16 as f32;
        let ctrl = wp.0 & 0x8 != 0;
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
            let _ = ScreenToClient(self.hwnd, &mut pt);
        }
        if self.sheet.is_some() {
            self.sheet_scroll = (self.sheet_scroll - delta / 120.0 * 60.0 * self.scale()).clamp(0.0, self.sheet_max);
            return self.invalidate();
        }
        if self.prefs.up {
            self.prefs.scroll = (self.prefs.scroll - delta / 120.0 * 80.0 * self.scale()).clamp(0.0, self.prefs.max);
            return self.invalidate();
        }
        if self.pane_wheel(pt.x, pt.y, wp, lp) {
            return;
        }
        if ctrl {
            // Bigger and smaller thumbnails; past the smallest, the details view.
            let (view, thumb) = (self.settings.files.view, self.settings.files.thumb as i32);
            let to = thumb + if delta > 0.0 { 16 } else { -16 };
            return match (view, delta > 0.0) {
                (FilesView::Details, true) => self.act(Act::Layout(FilesView::Grid)),
                (FilesView::Details, false) => {}
                (FilesView::Grid, false) if to < 48 => self.act(Act::Layout(FilesView::Details)),
                (FilesView::Grid, _) => self.act(Act::ThumbSize(to.clamp(48, 224) as u32)),
            };
        }
        let g = self.geo();
        // Over the sidebar it's the sidebar that turns, when there's more of it than fits.
        if self.side_max > 0.0 && (pt.x as f32) < g.side && pt.y as f32 >= g.top && (pt.y as f32) < g.h {
            self.side_scroll = (self.side_scroll - delta / 120.0 * 68.0 * self.scale()).clamp(0.0, self.side_max);
            self.hover = None;
            return self.invalidate();
        }
        let step = if g.grid { g.row_h * 0.75 } else { g.row_h * 3.0 };
        self.scroll = (self.scroll - delta / 120.0 * step).clamp(0.0, g.max_scroll());
        self.hover = self.hit(pt.x as f32, pt.y as f32);
        self.invalidate();
    }

    // ---- Menus ----

    /// Show a menu and do what's picked from it. With `hang_right` its right edge is at `x`,
    /// not its left. Turning the wheel puts it away, fading, and scrolls the window; with
    /// `follow` it goes with the list as it fades, being about something in the list.
    fn popup(&mut self, entries: &[Entry], x: i32, y: i32, hang_right: bool, follow: bool) {
        use crate::popup::Shown;
        let Some(d3d) = self.d3d.clone() else { return };
        self.fading = None;
        // The menu in the browser's own greys.
        let c = self.colors;
        let palette = Palette { panel: c.field, text: c.text, dim: c.dim, hover: c.edge, edge: c.edge, ..self.palette };
        self.hover = None;
        // The menu's lines are about what was selected when it went up. The window goes on
        // living under it (a search finding more, a folder read again), and if that has
        // changed what's selected, the line picked isn't done to something else instead.
        let targets: HashSet<PathBuf> = self.selection().into_iter().collect();
        let undoing = self.undo_serial;
        let shown = crate::popup::show_for(self.hwnd, &d3d, &self.text, palette, self.scale(), entries, x, y, hang_right);
        if let Shown::Wheel(wp, lp, fading) = shown {
            // Without animations it's simply gone.
            if self.motion {
                self.fading = Some((fading, follow.then_some(self.scroll_shown.round())));
            }
            self.on_wheel(wp, lp);
        } else if let Shown::Picked(Cmd::Files(act)) = shown {
            if act.on_selection() && self.selection().into_iter().collect::<HashSet<PathBuf>>() != targets {
                self.say("The files changed while the menu was open, so nothing was done");
            } else if matches!(act, Act::Undo) && self.undo_serial != undoing {
                // The menu said what it would undo; something has finished since, and that
                // would be undone in its place.
                self.say("Something else finished while the menu was open, so nothing was undone");
            } else {
                self.act(act);
            }
        }
        self.invalidate();
    }

    fn view_entries(&self) -> Vec<Entry> {
        let f = &self.settings.files;
        let dot = |on: bool| if on { Mark::Dot } else { Mark::None };
        let tick = |on: bool| if on { Mark::Tick } else { Mark::None };
        let entry = |label: &str, key: &'static str, act: Act, mark: Mark| Entry::Item { label: label.into(), key, cmd: Cmd::Files(act), mark, enabled: true };
        let arrow = |key: FilesSort| if f.sort != key { "" } else if f.descending { "  ↓" } else { "  ↑" };
        let grid = f.view == FilesView::Grid;
        let mut entries = vec![
            Entry::Sub {
                label: "Sort by".into(),
                entries: vec![
                    entry(&format!("Name{}", arrow(FilesSort::Name)), "", Act::Sort(FilesSort::Name), dot(f.sort == FilesSort::Name)),
                    entry(&format!("Date modified{}", arrow(FilesSort::Modified)), "", Act::Sort(FilesSort::Modified), dot(f.sort == FilesSort::Modified)),
                    entry(&format!("Type{}", arrow(FilesSort::Kind)), "", Act::Sort(FilesSort::Kind), dot(f.sort == FilesSort::Kind)),
                    entry(&format!("Size{}", arrow(FilesSort::Size)), "", Act::Sort(FilesSort::Size), dot(f.sort == FilesSort::Size)),
                ],
            },
            Entry::Sub {
                label: "Group by date".into(),
                entries: vec![
                    entry("Off", "", Act::Groups(DateGroups::Off), dot(f.group_dates == DateGroups::Off)),
                    entry("Today, yesterday, last week…", "", Act::Groups(DateGroups::Periods), dot(f.group_dates == DateGroups::Periods)),
                    entry("Each day", "", Act::Groups(DateGroups::Days), dot(f.group_dates == DateGroups::Days)),
                ],
            },
            entry("Details", "Ctrl+Shift+1", Act::Layout(FilesView::Details), dot(!grid)),
            entry("Grid", "Ctrl+Shift+2", Act::Layout(FilesView::Grid), dot(grid)),
            Entry::Sub {
                label: "Thumbnail size".into(),
                entries: [("Small", 64), ("Medium", 96), ("Large", 144), ("Extra large", 208)].into_iter().map(|(name, size)| entry(name, "", Act::ThumbSize(size), dot(grid && f.thumb == size))).collect(),
            },
            Entry::Sub {
                label: "Columns".into(),
                entries: vec![entry("Date modified", "", Act::Column(0), tick(f.show_date)), entry("Type", "", Act::Column(1), tick(f.show_type)), entry("Size", "", Act::Column(2), tick(f.show_size)), Entry::Separator, entry("Compact rows", "", Act::Compact, tick(f.compact))],
            },
            entry("Show hidden files", "Ctrl+H", Act::Hidden, tick(f.hidden)),
            entry("Preview pane", "Alt+P", Act::Pane, tick(f.preview)),
        ];
        if f.per_folder && !self.virtual_dir() {
            entries.push(entry("Use this view for every folder", "", Act::Everywhere, Mark::None));
        }
        entries
    }

    fn context_menu(&mut self, x: i32, y: i32) {
        let item = |label: &str, key: &'static str, act: Act, enabled: bool| Entry::Item { label: label.into(), key, cmd: Cmd::Files(act), mark: Mark::None, enabled };
        let picked: Vec<usize> = self.rows.iter().copied().filter(|i| self.selected.contains(i)).collect();
        let n = picked.len();
        let can_paste = shell::has_files();
        let undo = self.undo_name();
        let mut entries = Vec::new();
        let folders = n > 0 && picked.iter().all(|&i| self.items[i].dir);
        let tabs = if n == 1 { "Open in new tab" } else { "Open in new tabs" };
        if self.virtual_dir() {
            if n > 0 {
                let home = self.home();
                let plain = picked.iter().all(|&i| self.items[i].special.is_none());
                entries.push(item("Open", "Enter", Act::Open, true));
                if folders {
                    entries.push(item(tabs, "", Act::OpenInTab, true));
                }
                // One of Home's files: it can be looked at here, or gone to where it is.
                if home && n == 1 && !folders {
                    entries.push(item("Open in viewer", "", Act::Preview, true));
                    entries.push(item("Go to its folder", "", Act::Reveal, true));
                }
                entries.push(item(if n == 1 { "Copy path" } else { "Copy paths" }, "Ctrl+Shift+C", Act::CopyPath, true));
                if home && folders && picked.iter().all(|&i| self.is_pinned(&self.items[i].path)) {
                    entries.push(item("Unpin from sidebar", "", Act::UnpinSelected, true));
                }
                if home && plain && n == 1 {
                    entries.push(item("Properties", "Alt+Enter", Act::Properties, true));
                }
                entries.push(Entry::Separator);
            }
            entries.push(item("Refresh", "F5", Act::Refresh, true));
            if self.home() && self.items.iter().any(|it| !it.dir) {
                entries.push(item("Clear recent files", "", Act::ClearRecent, true));
            }
            entries.push(item("Open in File Explorer", "", Act::Explorer, true));
        } else if n > 0 {
            // One long list, in the order things are reached for: opening, the clipboard,
            // changing the file, what's made from it, and Windows' own menu last.
            let one_file = match picked[..] {
                [i] if !self.items[i].dir => Some((self.items[i].path.clone(), self.items[i].ext.clone())),
                _ => None,
            };
            let found = matches!(picked[..], [i] if i >= self.here);
            let photos = picked.iter().all(|&i| !self.items[i].dir && shell::can_save_orientation(&self.items[i].path));
            let pinned = folders && picked.iter().all(|&i| self.is_pinned(&self.items[i].path));
            entries.push(item("Open", "Enter", Act::Open, true));
            if folders {
                entries.push(item(tabs, "", Act::OpenInTab, true));
            }
            if found {
                entries.push(item("Go to its folder", "", Act::Reveal, true));
            }
            if let Some((path, _)) = &one_file {
                entries.push(item("Open in viewer", "", Act::Preview, true));
                // The apps Windows suggests for it, listed here rather than behind a dialog.
                self.handlers = shell::handlers(path);
                let size = (crate::popup::PICTURE * self.scale()).round() as u32;
                let mut apps: Vec<Entry> = Vec::new();
                for (i, h) in self.handlers.iter().enumerate() {
                    let (app, icons) = (h.clone(), self.app_icons.clone());
                    let icon = move || {
                        let since = Instant::now();
                        let at = app.icon_at()?;
                        let icon = icons.borrow_mut().entry((at, size)).or_insert_with_key(|(at, size)| app.icon(at, *size).map(Rc::new)).clone();
                        util::trace(&format!("files: {}'s icon in {:.2} ms", app.name, since.elapsed().as_secs_f64() * 1000.0));
                        icon
                    };
                    apps.push(Entry::Item { label: h.name.clone(), key: "", cmd: Cmd::Files(Act::OpenWithApp(i)), mark: Mark::Picture(Box::new(icon)), enabled: true });
                }
                if !apps.is_empty() {
                    apps.push(Entry::Separator);
                }
                apps.push(item("Choose another app…", "", Act::OpenWith, true));
                if !util::admin_window() {
                    entries.push(Entry::Sub { label: "Open with".into(), entries: apps });
                }
            }
            entries.push(Entry::Separator);
            entries.push(item("Cut", "Ctrl+X", Act::Cut, true));
            entries.push(item("Copy", "Ctrl+C", Act::Copy, true));
            if can_paste {
                entries.push(item("Paste", "Ctrl+V", Act::Paste, true));
            }
            entries.push(item("Duplicate", "Ctrl+D", Act::Duplicate, true));
            entries.push(self.send_entry(false));
            entries.push(self.send_entry(true));
            entries.push(item(if n == 1 { "Copy path" } else { "Copy paths" }, "Ctrl+Shift+C", Act::CopyPath, true));
            entries.push(item(if n == 1 { "Copy name" } else { "Copy names" }, "", Act::CopyName, true));
            entries.push(Entry::Separator);
            entries.push(item(if n == 1 { "Rename" } else { "Rename all…" }, "F2", Act::Rename, true));
            entries.push(item("Delete", "Del", Act::Delete(false), true));
            entries.push(Entry::Separator);
            entries.push(item("Compress to zip", "", Act::Zip, true));
            if let Some((path, ext)) = &one_file {
                if fileops::is_archive(ext) {
                    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                    entries.push(item("Extract here", "", Act::Unzip(false), true));
                    entries.push(item(&format!("Extract to “{stem}”"), "", Act::Unzip(true), true));
                }
            }
            entries.push(item(if n == 1 { "Create shortcut" } else { "Create shortcuts" }, "", Act::Shortcut, true));
            if folders {
                entries.push(if pinned { item("Unpin from sidebar", "", Act::UnpinSelected, true) } else { item("Pin to sidebar", "", Act::Pin, true) });
            }
            if one_file.as_ref().is_some_and(|(_, ext)| crate::search::is_kind(ext, "image")) {
                entries.push(item("Set as desktop background", "", Act::Wallpaper, true));
            }
            if photos {
                entries.push(item("Rotate right", "", Act::Rotate(true), true));
                entries.push(item("Rotate left", "", Act::Rotate(false), true));
            }
            entries.push(Entry::Separator);
            entries.push(item("More options…", "", Act::ShellMenu, true));
            entries.push(item("Properties", "Alt+Enter", Act::Properties, true));
        } else {
            entries.push(Entry::Sub { label: "New".into(), entries: vec![item("Folder", "Ctrl+Shift+N", Act::NewFolder, true), item("Text document", "", Act::NewText, true)] });
            entries.push(match shell::clip_kind().filter(|_| !can_paste) {
                Some(kind) => item(&format!("Paste {kind} as a file"), "Ctrl+V", Act::Paste, true),
                None => item("Paste", "Ctrl+V", Act::Paste, can_paste),
            });
            if let Some(undo) = undo {
                entries.push(item(undo, "Ctrl+Z", Act::Undo, true));
            }
            entries.push(Entry::Separator);
            entries.extend(self.view_entries());
            entries.push(Entry::Separator);
            entries.push(item("Refresh", "F5", Act::Refresh, true));
            entries.push(item("Copy path", "Ctrl+Shift+C", Act::CopyPath, true));
            if !self.is_pinned(&self.dir) {
                entries.push(item("Pin this folder to the sidebar", "", Act::Pin, true));
            }
            entries.push(item("Open in Terminal", "", Act::Terminal, true));
            entries.push(item("Open in File Explorer", "", Act::Explorer, true));
            entries.push(Entry::Separator);
            entries.push(item("More options…", "", Act::ShellMenu, true));
            entries.push(item("Properties", "Alt+Enter", Act::Properties, true));
        }
        self.pick_prune(&mut entries);
        self.popup(&entries, x, y, false, true);
    }

    /// The menu under the toolbar's last button.
    fn more_menu(&mut self) {
        let item = |label: &str, key: &'static str, act: Act, enabled: bool| Entry::Item { label: label.into(), key, cmd: Cmd::Files(act), mark: Mark::None, enabled };
        let mut entries = vec![item("New tab", "Ctrl+T", Act::NewTab, true), item("New window", "Ctrl+N", Act::NewWindow, true), item("New folder", "Ctrl+Shift+N", Act::NewFolder, !self.virtual_dir()), item("Go to folder…", "Ctrl+K", Act::Jump, true), Entry::Separator];
        entries.extend(self.view_entries());
        entries.push(Entry::Separator);
        entries.push(item("Select all", "Ctrl+A", Act::SelectAll, true));
        entries.push(item("Invert selection", "Ctrl+I", Act::Invert, true));
        entries.push(item(self.undo_name().unwrap_or("Undo"), "Ctrl+Z", Act::Undo, self.undo_name().is_some()));
        entries.push(Entry::Separator);
        entries.push(item("Open in Terminal", "", Act::Terminal, !self.virtual_dir()));
        entries.push(item("Open in File Explorer", "", Act::Explorer, true));
        entries.push(Entry::Separator);
        entries.push(item("Settings", "Ctrl+,", Act::Options, true));
        entries.push(item("Keyboard shortcuts", "F1", Act::Keys, true));
        self.pick_prune(&mut entries);
        // Under the button, its right edge in line with the button's.
        let Some(&(r, _)) = self.hits.iter().find(|(_, h)| *h == Hit::More) else { return };
        let mut pt = POINT { x: r.right as i32, y: r.bottom as i32 + (4.0 * self.scale()) as i32 };
        unsafe {
            let _ = ClientToScreen(self.hwnd, &mut pt);
        }
        self.popup(&entries, pt.x, pt.y, true, false);
    }

    // ---- The keyboard ----

    /// A key in the text box. Everything is swallowed, so nothing typed there acts on the files.
    fn field_key(&mut self, key: VIRTUAL_KEY, ctrl: bool, shift: bool) {
        match key {
            VK_ESCAPE => self.edit = None,
            VK_RETURN => return self.commit_edit(),
            _ => {
                let hwnd = self.hwnd;
                let Some(Edit::Path(f) | Edit::Rename { field: f, .. }) = &mut self.edit else { return };
                edit_key(hwnd, f, key, ctrl, shift);
            }
        }
        self.invalidate();
    }

    /// True if the key was the browser's.
    fn on_key(&mut self, key: VIRTUAL_KEY, alt: bool) -> bool {
        let ctrl = self.held_key(VK_CONTROL);
        let shift = self.held_key(VK_SHIFT);
        self.eat_char = false;
        if let Some(which @ (Sheet::Go | Sheet::Rename)) = self.sheet {
            if alt {
                return false;
            }
            if which == Sheet::Go {
                self.jump_key(key, ctrl, shift);
            } else {
                self.batch_key(key, ctrl, shift);
            }
            // The key that put it away isn't then typed into what's under it.
            self.eat_char = self.sheet.is_none() || matches!(key, VK_RETURN | VK_TAB | VK_ESCAPE | VK_BACK);
            return true;
        }
        if self.sheet.is_some() {
            if alt {
                return false;
            }
            // A sheet has the keyboard to itself: Esc or its own key puts it away.
            let step = 60.0 * self.scale();
            match key {
                VK_ESCAPE | VK_F1 | VK_RETURN => self.show_sheet(None),
                VK_DOWN => self.sheet_scroll = (self.sheet_scroll + step).min(self.sheet_max),
                VK_UP => self.sheet_scroll = (self.sheet_scroll - step).max(0.0),
                VK_NEXT | VK_END => self.sheet_scroll = self.sheet_max,
                VK_PRIOR | VK_HOME => self.sheet_scroll = 0.0,
                _ => {}
            }
            self.eat_char = true;
            self.invalidate();
            return true;
        }
        if self.prefs.up {
            return !alt && self.prefs_key(key, ctrl, shift);
        }
        // A picker's name box takes the keys while it's being typed in.
        if let Some(taken) = self.pick_key(key, ctrl, shift, alt) {
            return taken;
        }
        if self.edit.is_some() {
            if alt {
                return false;
            }
            self.field_key(key, ctrl, shift);
            return true;
        }
        if alt {
            match key {
                VK_LEFT => self.act(Act::Back),
                VK_RIGHT => self.act(Act::Forward),
                VK_UP => self.act(Act::Up),
                VK_D => self.act(Act::EditPath),
                VK_P => self.act(Act::Pane),
                VK_RETURN => self.act(Act::Properties),
                _ => return false,
            }
            // These also type a character, which is nobody's.
            self.eat_char = matches!(key, VK_D | VK_P | VK_RETURN);
            return true;
        }
        // The sidebar may have gone since the keys went to it (the window made narrow): they
        // aren't left somewhere that can't be seen.
        if self.side_focus.is_some() && self.geo().side <= 0.0 {
            self.side_focus = None;
        }
        // In the sidebar, the arrows go from place to place and Enter goes there.
        if let Some(at) = self.side_focus {
            let places = self.side_targets();
            self.side_reveal = true;
            match key {
                VK_DOWN => self.side_focus = Some((at + 1).min(places.len() - 1)),
                VK_UP => self.side_focus = Some(at.saturating_sub(1)),
                VK_HOME => self.side_focus = Some(0),
                VK_END => self.side_focus = Some(places.len() - 1),
                VK_RETURN | VK_SPACE => {
                    if let Some((_, dir)) = places.into_iter().nth(at) {
                        self.go(dir);
                    }
                    self.eat_char = true;
                    self.side_focus = Some(at);
                }
                VK_ESCAPE | VK_F6 | VK_TAB | VK_RIGHT => self.side_focus = None,
                VK_APPS | VK_F10 if key == VK_APPS || shift => {
                    if let Some((hit, _)) = places.into_iter().nth(at) {
                        self.invalidate();
                        self.paint();
                        self.side_menu(hit, true);
                    }
                }
                _ => return false,
            }
            self.invalidate();
            return true;
        }
        let g = self.geo();
        let count = self.rows.len();
        let at = self.focus.and_then(|i| self.row_of(i));
        let page = (g.view_h() / g.row_h).floor().max(1.0) as isize;
        let to = |row: usize| row.min(count.saturating_sub(1));
        match key {
            VK_DOWN if count > 0 => self.move_to(at.map_or(0, |r| g.step(r, 1)), shift),
            VK_UP if count > 0 => self.move_to(at.map_or(count - 1, |r| g.step(r, -1)), shift),
            VK_RIGHT if count > 0 && (g.grid || at.is_some_and(|r| g.band(r).cards)) => self.move_to(at.map_or(0, |r| to(r + 1)), shift),
            VK_LEFT if count > 0 && (g.grid || at.is_some_and(|r| g.band(r).cards)) => self.move_to(at.map_or(0, |r| r.saturating_sub(1)), shift),
            VK_NEXT if count > 0 => self.move_to(at.map_or(0, |r| g.step(r, page)), shift),
            VK_PRIOR if count > 0 => self.move_to(at.map_or(0, |r| g.step(r, -page)), shift),
            VK_HOME if count > 0 => self.move_to(0, shift),
            VK_END if count > 0 => self.move_to(count - 1, shift),
            VK_RETURN if self.needs_admin() => self.open_as_admin(),
            VK_RETURN => self.act(Act::Open),
            // Space is for a look at the file, as it is in File Explorer: the preview window
            // comes up over this one, and goes with the next press.
            VK_SPACE if self.filter.is_empty() && !ctrl => {
                self.eat_char = true;
                self.peek_toggle();
            }
            VK_BACK => {
                if self.filter.is_empty() {
                    self.act(Act::Back);
                } else {
                    self.filter.delete_back(ctrl);
                    self.filter_changed();
                }
            }
            VK_ESCAPE => {
                if self.box_drop() {
                    // Let go of the box, not of what was selected before it.
                } else if self.peek_close() {
                    // The preview was what Esc was for.
                } else if !self.filter.is_empty() {
                    self.clear_filter();
                } else if self.search_lit {
                    self.search_lit = false;
                } else if self.pick.is_some() {
                    // With nothing else for it to put away, Esc is Cancel.
                    self.pick_cancel();
                } else {
                    self.selected.clear();
                }
            }
            VK_F1 => self.act(Act::Keys),
            // Onto the sidebar, at the place the window is showing if it's there. Not when the
            // window's too narrow to have one: the keys would go somewhere that can't be seen.
            VK_F6 if self.geo().side > 0.0 => {
                let places = self.side_targets();
                self.side_reveal = true;
                self.side_focus = Some(places.iter().position(|(_, dir)| *dir == self.dir).unwrap_or(0));
            }
            VK_F | VK_E if ctrl => self.act(Act::FocusSearch),
            // Straight after typing a search it's the typing that's taken back, not a file put
            // back in the Recycle Bin behind it.
            VK_Z if ctrl && self.typed && !self.filter.is_empty() => self.clear_filter(),
            VK_Z if ctrl => self.act(Act::Undo),
            VK_D if ctrl => self.act(Act::Duplicate),
            VK_I if ctrl => self.act(Act::Invert),
            VK_T if ctrl && shift => self.act(Act::ReopenTab),
            VK_OEM_COMMA if ctrl => self.act(Act::Options),
            VK_DELETE => self.act(Act::Delete(shift)),
            VK_F2 => self.act(Act::Rename),
            VK_F5 => self.act(Act::Refresh),
            VK_F4 => self.act(Act::EditPath),
            VK_APPS => self.keyboard_menu(),
            VK_F10 if shift => self.keyboard_menu(),
            VK_A if ctrl => self.act(Act::SelectAll),
            VK_C if ctrl && shift => self.act(Act::CopyPath),
            VK_C if ctrl => self.act(Act::Copy),
            VK_X if ctrl => self.act(Act::Cut),
            // Words copied from somewhere, pasted while searching, are what to search for.
            VK_V if ctrl && (self.search_lit || !self.filter.is_empty()) && !shell::has_files() => {
                if let Some(line) = shell::paste_text(self.hwnd).as_deref().and_then(|t| t.trim().lines().next()) {
                    self.filter.insert(line);
                    self.filter_changed();
                }
            }
            VK_V if ctrl => self.act(Act::Paste),
            VK_K if ctrl => self.act(Act::Jump),
            VK_N if ctrl && shift => self.act(Act::NewFolder),
            VK_N if ctrl => self.act(Act::NewWindow),
            VK_L if ctrl => self.act(Act::EditPath),
            VK_H if ctrl => self.act(Act::Hidden),
            VK_R if ctrl => self.act(Act::Refresh),
            VK_T if ctrl => self.act(Act::NewTab),
            VK_W if ctrl => self.act(Act::CloseTab(self.tab)),
            VK_TAB if ctrl => self.act(Act::NextTab(!shift)),
            VK_1 if ctrl && shift => self.act(Act::Layout(FilesView::Details)),
            VK_2 if ctrl && shift => self.act(Act::Layout(FilesView::Grid)),
            // Ctrl and a number: that tab along the strip, with 9 for the last.
            VIRTUAL_KEY(n @ 0x31..=0x39) if ctrl && !shift => self.act(Act::GoTab(if n == 0x39 { usize::MAX } else { (n - 0x31) as usize })),
            _ => return false,
        }
        self.invalidate();
        true
    }

    /// The right-click menu from the keyboard, at the file the keyboard is on.
    fn keyboard_menu(&mut self) {
        let g = self.geo();
        let c = match self.focus.filter(|i| self.selected.contains(i)).and_then(|i| self.row_of(i)) {
            Some(row) => g.cell(row, self.scroll_shown.round()),
            None => g.list,
        };
        let mut pt = POINT { x: (c.left + 40.0 * g.s) as i32, y: (c.top.max(g.list.top) + g.row_h.min(c.bottom - c.top) / 2.0) as i32 };
        unsafe {
            let _ = ClientToScreen(self.hwnd, &mut pt);
        }
        self.context_menu(pt.x, pt.y);
    }

    /// The filter was typed in: show what matches, with the first of it ready to open.
    fn filter_changed(&mut self) {
        self.typed = !self.filter.is_empty();
        self.seek(false);
        self.rebuild_rows();
        self.scroll = 0.0;
        self.jump();
        self.first_pick = None;
        if !self.filter.is_empty() && !self.rows.is_empty() {
            self.select_only(0);
            self.first_pick = Some(self.items[self.rows[0]].path.clone());
        }
        self.invalidate();
    }

    fn on_char(&mut self, unit: u16) {
        if std::mem::take(&mut self.eat_char) {
            return;
        }
        // A test that says Ctrl is held posts plain keys, which Windows turns into letters:
        // with Ctrl really down they'd be control characters, dropped further on.
        #[cfg(debug_assertions)]
        if unsafe { GetPropW(self.hwnd, windows::core::w!("View.TestKeys")) }.0 as usize & 1 != 0 {
            return;
        }
        // Characters outside the basic plane come as two halves.
        let text = match (self.high_surrogate.take(), unit) {
            (_, 0xD800..=0xDBFF) => {
                self.high_surrogate = Some(unit);
                return;
            }
            (Some(high), 0xDC00..=0xDFFF) => String::from_utf16_lossy(&[high, unit]),
            _ => String::from_utf16_lossy(&[unit]),
        };
        if text.chars().any(|c| c.is_control()) {
            return;
        }
        match self.sheet {
            Some(Sheet::Go) => return self.jump_char(&text),
            Some(Sheet::Rename) => return self.batch_char(&text),
            Some(Sheet::Keys) => return,
            None if self.prefs.up => return,
            None => {}
        }
        if self.pick_char(&text) {
            return;
        }
        match &mut self.edit {
            Some(Edit::Path(f) | Edit::Rename { field: f, .. }) => {
                f.insert(&text);
                self.invalidate();
            }
            None => {
                // After Ctrl+F what's typed takes the place of what was there.
                if !(self.search_lit && self.filter.has_selection()) {
                    self.filter.to_end(true, false);
                }
                self.side_focus = None;
                self.filter.insert(&text);
                self.filter_changed();
            }
        }
    }

    fn on_drop(&mut self, drop: HDROP) {
        let n = unsafe { DragQueryFileW(drop, u32::MAX, None) };
        let mut paths = Vec::new();
        for i in 0..n {
            let len = unsafe { DragQueryFileW(drop, i, None) } as usize;
            let mut buf = vec![0u16; len + 1];
            unsafe { DragQueryFileW(drop, i, Some(&mut buf)) };
            paths.push(PathBuf::from(util::from_wide(&buf)));
        }
        let mut pt = POINT::default();
        unsafe {
            let _ = windows::Win32::UI::Shell::DragQueryPoint(drop, &mut pt);
            DragFinish(drop);
        }
        // Whether they were dragged from this window: Windows may only say they've landed
        // once the drag is over.
        let ours = self.dragging || self.dragged.take().is_some_and(|(from, at)| from == paths && at.elapsed() < Duration::from_secs(2));
        // The settings aren't somewhere to put files.
        if self.prefs.up {
            return;
        }
        let g = self.geo();
        let (x, y) = (pt.x as f32, pt.y as f32);
        // On the sidebar, folders are pinned there.
        if g.side > 0.0 && x < g.side && y > g.top {
            let dirs: Vec<PathBuf> = paths.into_iter().filter(|p| p.is_dir()).collect();
            if dirs.is_empty() {
                return self.say("Only folders can be pinned to the sidebar");
            }
            return self.pin(dirs);
        }
        // On a folder or a tab they go into it. This window's own are moved or copied as
        // Windows would have it (see `drop_moves`); what came from another program is always
        // copied, since all that's known of it here is that it may be. Anywhere else they're
        // copied here, unless here is where they came from.
        let into = match self.hit(x, y) {
            Some(Hit::Row(row)) => self.rows.get(row).map(|&i| &self.items[i]).filter(|it| it.dir && it.special.is_none() && !paths.contains(&it.path)).map(|it| it.path.clone()),
            Some(Hit::Tab(tab)) if tab != self.tab => self.tabs.get(tab).filter(|t| !t.settings).map(|t| t.dir.clone()).filter(|dir| fileops::net(dir).is_none() && !fileops::is_home(dir)),
            _ => None,
        };
        match into {
            Some(dir) => {
                let moving = ours && more::drop_moves(&paths, &dir, self.held_key(VK_CONTROL), self.held_key(VK_SHIFT));
                self.transfer(paths, dir, moving);
            }
            None if !ours && !self.virtual_dir() => {
                self.transfer(paths, self.dir.clone(), false);
            }
            None => {}
        }
    }

    /// Keep the browser's own choices, without disturbing what a View window may have saved
    /// since this one started.
    fn save(&mut self) {
        // A picker is the browser on loan: where it was put and what was changed in it for
        // one pick aren't the browser's to keep. Nor does an administrator's window write over
        // what an ordinary one has changed since.
        if self.pick.is_some() || util::admin_window() {
            return;
        }
        let mut wp = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        if unsafe { GetWindowPlacement(self.hwnd, &mut wp) }.is_ok() {
            let r = wp.rcNormalPosition;
            self.settings.files.placement = Some(Placement { x: r.left, y: r.top, width: r.right - r.left, height: r.bottom - r.top, maximized: wp.showCmd == SW_SHOWMAXIMIZED.0 as u32 });
        }
        let file = util::settings_file();
        // If it can't be read just now, nothing is saved: writing would put every other
        // setting of View's back to how it started.
        let Some(mut saved) = Settings::saved(&file) else { return };
        self.settings.files.merge_recent(&saved.files);
        // What's kept as every folder's layout is the usual one, not that of the folder showing.
        let mut ours = self.settings.files.clone();
        (ours.view, ours.sort, ours.descending) = (self.look.view, self.look.sort, self.look.descending);
        if saved.files != ours {
            saved.files = ours;
            let _ = saved.save(&file);
        }
    }

    fn handle(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        let point = || ((lp.0 & 0xFFFF) as i16 as f32, ((lp.0 >> 16) & 0xFFFF) as i16 as f32);
        match msg {
            // Windows' own menu, while it's open, builds and draws its submenus through these.
            WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR => return shell::menu_message(msg, wp, lp),
            WM_SETCURSOR if (lp.0 & 0xFFFF) as u32 == HTCLIENT && (self.hover == Some(Hit::Divider) || matches!(self.press, Some(Press::Divider))) => {
                unsafe {
                    SetCursor(LoadCursorW(None, IDC_SIZEWE).ok());
                }
                return Some(LRESULT(1));
            }
            WM_PANE => self.pane_ready(wp.0 as isize),
            WM_PANEINFO => self.pane_info(),
            WM_SIZES => self.take_sizes(),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                unsafe {
                    BeginPaint(self.hwnd, &mut ps);
                    let _ = EndPaint(self.hwnd, &ps);
                }
                self.paint();
            }
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_SIZE => {
                if wp.0 as u32 != SIZE_MINIMIZED {
                    let (w, h) = self.client_size();
                    if self.gpu.as_mut().is_some_and(|g| g.resize(w as u32, h as u32).is_err()) {
                        self.lost_device();
                    }
                    self.paint();
                }
            }
            WM_DPICHANGED => {
                self.dpi = (wp.0 & 0xFFFF) as u32;
                self.text.reset();
                let r = unsafe { &*(lp.0 as *const RECT) };
                unsafe {
                    let _ = SetWindowPos(self.hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                }
                self.invalidate();
            }
            WM_GETMINMAXINFO => {
                let info = unsafe { &mut *(lp.0 as *mut MINMAXINFO) };
                let s = self.scale();
                // A picker needs room for its bar: the name, the kinds and the buttons.
                let (w, h) = if self.pick.is_some() { (560.0, 380.0) } else { (420.0, 300.0) };
                info.ptMinTrackSize = POINT { x: (w * s) as i32, y: (h * s) as i32 };
            }
            WM_MOUSEMOVE => {
                let (x, y) = point();
                self.on_mouse_move(x, y);
            }
            WM_MOUSELEAVE => {
                self.tracking = false;
                if self.hover.take().is_some() {
                    self.invalidate();
                }
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                let (x, y) = point();
                self.on_mouse_down(x, y, msg == WM_LBUTTONDBLCLK);
            }
            // A click on the title bar or the window's edge is a click away from a text box
            // too. Windows still does what the click was for.
            WM_NCLBUTTONDOWN | WM_NCRBUTTONDOWN => {
                self.leave_fields();
                return None;
            }
            WM_SHELLSELECT => {
                let path = unsafe { Box::from_raw(lp.0 as *mut PathBuf) };
                self.shell_select(*path, wp.0 as u32);
            }
            WM_LBUTTONUP => self.on_mouse_up(),
            WM_CAPTURECHANGED => {
                if self.press.take().is_some() {
                    self.invalidate();
                }
            }
            WM_RBUTTONUP => {
                let (x, y) = point();
                self.on_right_click(x, y);
            }
            WM_MBUTTONUP => {
                let (x, y) = point();
                self.on_middle_click(x, y);
            }
            WM_MOUSEWHEEL => self.on_wheel(wp, lp),
            // Not to another folder behind a sheet that's about this one.
            WM_XBUTTONUP if self.sheet.is_some() => return Some(LRESULT(1)),
            WM_XBUTTONUP => {
                self.act(if (wp.0 >> 16) & 0xFFFF == 1 { Act::Back } else { Act::Forward });
                return Some(LRESULT(1));
            }
            WM_KEYDOWN => {
                if !self.on_key(VIRTUAL_KEY(wp.0 as u16), false) {
                    return None;
                }
            }
            WM_SYSKEYDOWN => {
                // F10 comes this way without Alt too, and bit 29 says whether Alt was down.
                if !self.on_key(VIRTUAL_KEY(wp.0 as u16), wp.0 as u16 != VK_F10.0 || lp.0 & (1 << 29) != 0) {
                    return None;
                }
            }
            WM_CHAR => self.on_char(wp.0 as u16),
            // Alt with a letter beeps unless it's taken; Alt+Space is still Windows' menu.
            WM_SYSCHAR => {
                if wp.0 == 0x20 || !std::mem::take(&mut self.eat_char) {
                    return None;
                }
            }
            // Closed, and only finishing its work: nothing there is to show or keep up to date.
            WM_TIMER if self.closing => {}
            WM_TIMER => match wp.0 {
                TIMER_PANE => {
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd), TIMER_PANE);
                    }
                    self.pane_send();
                }
                TIMER_WATCH => self.pane_watch(),
                TIMER_PEEK => self.peek_follow(),
                TIMER_UPDATE => {
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd), TIMER_UPDATE);
                    }
                    self.settings.check_updates = crate::update::wanted(self.settings.check_updates);
                    self.update.start(self.hwnd, self.settings.check_updates);
                    self.invalidate();
                }
                TIMER_THUMBS => {
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd), TIMER_THUMBS);
                    }
                    self.invalidate();
                }
                TIMER_RELIST => {
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd), TIMER_RELIST);
                    }
                    // Not while a name is being typed: the file would move from under it.
                    if !matches!(self.edit, Some(Edit::Rename { .. })) {
                        self.list();
                    }
                }
                TIMER_COPY => {
                    if !self.ticking() {
                        unsafe {
                            let _ = KillTimer(Some(self.hwnd), TIMER_COPY);
                        }
                    }
                    self.show_going();
                    self.invalidate();
                }
                TIMER_LOADING => {
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd), TIMER_LOADING);
                    }
                    if self.loading {
                        self.loading_shown = true;
                        self.invalidate();
                    }
                }
                TIMER_FORGET => {
                    // The names of a whole drive's files aren't held on to for nothing.
                    if self.finding.is_none() && self.search.idle(Duration::from_secs(if self.filter.is_empty() { 120 } else { 600 })) {
                        self.search.forget();
                    }
                    if !self.search.holding() {
                        unsafe {
                            let _ = KillTimer(Some(self.hwnd), TIMER_FORGET);
                        }
                    }
                }
                TIMER_TOAST => {
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd), TIMER_TOAST);
                    }
                    self.toast = None;
                    self.invalidate();
                }
                _ => {}
            },
            crate::update::WM_UPDATE => self.update_news(wp.0),
            WM_DROPFILES => self.on_drop(HDROP(wp.0 as *mut _)),
            WM_SETTINGCHANGE => {
                self.motion = motion_wanted();
                return None;
            }
            WM_DEVICECHANGE => {
                self.refresh_drives();
                return None;
            }
            WM_CLIPBOARDUPDATE => self.clip_changed(),
            WM_CUT => self.cut_read(),
            WM_LISTED => self.on_listed(),
            WM_ADMIN => {
                self.admin_asked = false;
                // A no isn't a failure: the folder is as it was.
                if wp.0 != 0 && wp.0 as u32 != ERROR_CANCELLED.0 {
                    self.say("Windows couldn't open a window as administrator");
                }
            }
            WM_FOUND => self.on_found(),
            WM_LINKED => self.take_linked(),
            WM_JUMP => self.jump_learnt(),
            WM_COPYDATA => {
                return Some(LRESULT(match crate::link::read(lp) {
                    // A picker is nobody's to open folders in or follow.
                    Some((what, text)) if (what == crate::link::FOLDERS) == self.pick.is_some() => self.linked(what, text),
                    Some(_) => 0,
                    None => self.search.copied(lp) as isize,
                }));
            }
            // Folders may have been opened or closed while it was behind.
            WM_ACTIVATE => {
                if wp.0 & 0xFFFF != 0 && self.pick.is_some() {
                    let there = crate::link::browsers();
                    self.open_dirs.retain(|(b, _)| there.iter().any(|w| w.0 as isize == *b));
                    crate::link::ask_folders(self.hwnd);
                }
                return None;
            }
            WM_CHANGED => {
                if wp.0 as u64 == self.generation {
                    unsafe {
                        SetTimer(Some(self.hwnd), TIMER_RELIST, 120, None);
                    }
                }
            }
            WM_OPDONE => {
                self.op_done(wp.0);
                if self.closing {
                    return Some(LRESULT(0));
                }
                self.list();
                self.refresh_drives();
                self.seek_afresh();
            }
            WM_ICONS => self.take_icons(),
            WM_DRIVES => {
                let arrived = self.drives_slot.lock().unwrap().take();
                if let Some(d) = arrived {
                    // Home lists the drives: one that's come or gone is one to read it again for.
                    let changed = d != self.drives;
                    self.drives = d;
                    if changed {
                        self.relist_home();
                    }
                    self.invalidate();
                }
            }
            crate::thumbs::WM_THUMB => {
                if self.thumbs.take(self.gpu.as_ref()) {
                    self.invalidate();
                }
            }
            WM_CLOSE => {
                if !self.closing {
                    self.save();
                    self.pick_closing();
                    self.peek_close();
                }
                crate::link::mark(self.hwnd, false);
                if self.finishing() {
                    return Some(LRESULT(0));
                }
                // A new version that's downloaded goes in as the last View window closes.
                if self.pick.is_none() && !util::admin_window() && crate::update::wanted(self.settings.check_updates) {
                    self.update.install_on_close(self.hwnd);
                }
                if !self.pane_end() {
                    // A viewer is still there, and taking this window away would wait on its
                    // window inside this one. Everything is saved: the process just ends, and
                    // the viewer follows it when it can.
                    std::process::exit(self.pick.as_ref().map_or(0, |p| p.code()));
                }
                self.pane_stop();
                self.watcher = None;
                unsafe {
                    let _ = DestroyWindow(self.hwnd);
                }
            }
            WM_DESTROY => unsafe {
                let _ = windows::Win32::System::DataExchange::RemoveClipboardFormatListener(self.hwnd);
                if self.pick.is_none() {
                    util::taskbar_identity(self.hwnd, util::Taskbar::Files, false);
                }
                self.shell = None;
                PostQuitMessage(0)
            },
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

// ---- The window ----

static BROWSER: AtomicPtr<Browser> = AtomicPtr::new(std::ptr::null_mut());

/// Whether Windows is set to animate things inside windows (Settings > Accessibility > Visual
/// effects > Animation effects).
impl Act {
    /// Whether it's done to the files that are selected, rather than to the window.
    fn on_selection(&self) -> bool {
        use Act::*;
        matches!(self, Open | Preview | OpenWith | OpenWithApp(_) | Cut | Copy | CopyPath | CopyName | Rename | Delete(_) | Properties | Reveal | OpenInTab | Zip | Unzip(_) | Shortcut | Pin | UnpinSelected | Wallpaper | Rotate(_) | ShellMenu | Duplicate | SendTo(..) | SendElsewhere(_))
    }
}

/// Where in a line of text a point this far along it is, as the caret would go.
fn units_at(layout: &IDWriteTextLayout, x: f32) -> u32 {
    let (mut trailing, mut within) = (windows::core::BOOL(0), windows::core::BOOL(0));
    let mut m = windows::Win32::Graphics::DirectWrite::DWRITE_HIT_TEST_METRICS::default();
    unsafe {
        let _ = layout.HitTestPoint(x, 1.0, &mut trailing, &mut within, &mut m);
    }
    m.textPosition + if trailing.as_bool() { m.length } else { 0 }
}

/// A key in a text box, whichever it is. True if what's in it may have changed.
fn edit_key(hwnd: HWND, f: &mut Field, key: VIRTUAL_KEY, ctrl: bool, shift: bool) -> bool {
    match key {
        VK_LEFT | VK_RIGHT => f.step(key == VK_RIGHT, ctrl, shift),
        VK_HOME | VK_END => f.to_end(key == VK_END, shift),
        VK_A if ctrl => f.select_all(),
        VK_C if ctrl => {
            if f.has_selection() {
                shell::copy_text(hwnd, &f.selected());
            }
        }
        VK_BACK => {
            f.delete_back(ctrl);
            return true;
        }
        VK_DELETE => {
            f.delete_forward(ctrl);
            return true;
        }
        VK_X if ctrl => {
            if f.has_selection() && shell::copy_text(hwnd, &f.selected()) {
                f.insert("");
                return true;
            }
        }
        VK_V if ctrl => {
            f.insert(&shell::paste_text(hwnd).unwrap_or_default());
            return true;
        }
        _ => {}
    }
    false
}

pub(crate) fn motion_wanted() -> bool {
    let mut on = windows::core::BOOL(1);
    unsafe {
        let _ = SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&mut on as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    }
    on.as_bool()
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let p = BROWSER.load(Ordering::Acquire);
    if !p.is_null() {
        let b = unsafe { &mut *p };
        if b.hwnd == hwnd {
            if let Some(r) = b.handle(msg, wp, lp) {
                return r;
            }
        }
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// Whether any browser window is open, in this process or another.
pub fn any_open() -> bool {
    unsafe { FindWindowW(Wide::new(CLASS).pcwstr(), None) }.is_ok()
}

/// Whether a browser that's been closed is still finishing its work: its window is there, and
/// hidden.
pub fn any_finishing() -> bool {
    let class = Wide::new(CLASS);
    let mut after = None;
    while let Ok(found) = unsafe { FindWindowExW(None, after, class.pcwstr(), None) } {
        if !unsafe { IsWindowVisible(found) }.as_bool() {
            return true;
        }
        after = Some(found);
    }
    false
}

/// Whether a window is a file browser's.
pub fn is_browser(hwnd: HWND) -> bool {
    let mut name = [0u16; 32];
    let n = unsafe { GetClassNameW(hwnd, &mut name) } as usize;
    String::from_utf16_lossy(&name[..n]) == CLASS
}

/// The Direct3D device, on its way.
pub type Device = std::thread::JoinHandle<Option<windows::Win32::Graphics::Direct3D11::ID3D11Device>>;

/// The slow part of starting, for `run`: begun before anything else and done alongside it.
pub fn begin_device() -> Device {
    std::thread::Builder::new().name("gpu".into()).spawn(crate::gfx::create_d3d).expect("thread")
}

/// Open the browser on `start` (a folder, or a file to show in its folder) and run until it's
/// closed. Returns the process's exit code.
pub fn run(start: Option<PathBuf>, settings: Settings, device: Device) -> i32 {
    open(start, settings, None, device, Default::default())
}

/// The window "Open as administrator" brings up, from what's after `--admin` on the command
/// line (see `admin_args`).
pub fn run_admin(mut args: impl Iterator<Item = std::ffi::OsString>, settings: Settings, device: Device) -> i32 {
    let start = args.next().map(PathBuf::from);
    open(start, settings, None, device, carried(args))
}

/// Stand in for another program's Open or Save dialog: what it wants is in `request`, and so
/// is where to put the answer. Returns 0 if something was picked, 1 if nothing was, and 2 if
/// the request can't be made sense of, which sends the program to Windows' own dialog.
pub fn pick(request: &Path, mut settings: Settings) -> i32 {
    let Some(req) = picking::Request::read(request) else { return 2 };
    let device = begin_device();
    // One folder at a time, and a click selects: it's the button that picks.
    settings.files.single_click = false;
    settings.files.hide_single_tab = true;
    let (dir, name) = req.start();
    // A file named to begin with (the one a program turned down, asking again) is picked out.
    let named = Some(dir.join(&name)).filter(|file| req.mode == picking::Mode::Open && !name.is_empty() && file.is_file());
    let pick = picking::Pick::new(req, if named.is_some() { "" } else { &name });
    open(Some(named.unwrap_or(dir)), settings, Some(Box::new(pick)), device, Default::default())
}

fn open(start: Option<PathBuf>, settings: Settings, pick: Option<Box<picking::Pick>>, device: Device, (back, forward): (Vec<Visit>, Vec<Visit>)) -> i32 {
    util::taskbar_process(util::Taskbar::Files);
    unsafe {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx};
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let _ = windows::Win32::System::Ole::OleInitialize(None);
    }
    // The helper that catches folders File Explorer opened anyway should be running whenever
    // View opens folders. If it isn't (it ended, or the switch is older than the helper), it
    // starts here.
    if pick.is_none() && !util::admin_window() && crate::filetypes::folders_ours() && !crate::folderwatch::running() {
        crate::filetypes::watch_folders(true);
    }
    util::trace("files: com ready");
    let palette = theme::palette(&settings);
    let colors = Colors::new(&palette);
    crate::menu::set_dark(palette.dark);

    let class = Wide::new(CLASS);
    let Ok(instance) = (unsafe { windows::Win32::System::LibraryLoader::GetModuleHandleW(None) }) else { return 1 };
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_DBLCLKS,
        lpfnWndProc: Some(wndproc),
        hInstance: instance.into(),
        // The folder, not the viewer's eye: resource 2 in app.rc.
        hIcon: unsafe { LoadIconW(Some(instance.into()), PCWSTR(2 as _)) }.unwrap_or_default(),
        hIconSm: unsafe { LoadImageW(Some(instance.into()), PCWSTR(2 as _), IMAGE_ICON, GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON), LR_DEFAULTCOLOR) }.map(|h| HICON(h.0)).unwrap_or_default(),
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
        hbrBackground: unsafe { CreateSolidBrush(COLORREF(colors.chrome.colorref())) },
        lpszClassName: class.pcwstr(),
        ..Default::default()
    };
    unsafe { RegisterClassExW(&wc) };
    util::trace("files: class ready");
    // Where the browser was last time, not where a photo was.
    let (r, maximized) = match &pick {
        // A picker belongs to the window of the program that asked, as its own dialog would:
        // over it, and with no button of its own on the taskbar.
        Some(pick) => (pick.req.place(), false),
        None => crate::app::initial_rect(&Settings { placement: settings.files.placement, ..settings.clone() }),
    };
    let owner = pick.as_ref().map(|p| HWND(p.req.owner as *mut _)).filter(|&o| !o.is_invalid() && unsafe { IsWindow(Some(o)) }.as_bool());
    let style = if pick.is_some() { WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_THICKFRAME } else { WS_OVERLAPPEDWINDOW };
    let Ok(hwnd) = (unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), class.pcwstr(), Wide::new("View").pcwstr(), style | WS_CLIPCHILDREN, r.left, r.top, r.right - r.left, r.bottom - r.top, owner, None, Some(instance.into()), None) }) else { return if pick.is_some() { 2 } else { 1 } };
    if pick.is_none() {
        util::taskbar_identity(hwnd, util::Taskbar::Files, true);
    }
    // The title bar in the toolbar's colour, so the two read as one.
    crate::app::style_frame(hwnd, &Palette { chrome: colors.chrome, text: colors.text, ..palette });
    unsafe { DragAcceptFiles(hwnd, true) };
    // Another program's Open or Save dialog has nothing to do with what's been cut.
    if pick.is_none() {
        unsafe {
            let _ = windows::Win32::System::DataExchange::AddClipboardFormatListener(hwnd);
            // What was cut before there was a window to hear of it.
            let _ = PostMessageW(Some(hwnd), WM_CLIPBOARDUPDATE, WPARAM(0), LPARAM(0));
        }
    }
    let Some(text) = Text::new() else { return 1 };

    util::trace("files: text ready");
    // Icons that have to be read from their files come from a thread of their own.
    let (icon_tx, icon_rx) = mpsc::channel::<Ask>();
    let icon_done: Arc<Mutex<Vec<Got>>> = Arc::default();
    {
        let (done, owner) = (icon_done.clone(), hwnd.0 as isize);
        let _ = std::thread::Builder::new().name("icons".into()).spawn(move || {
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
            }
            while let Ok(ask) = icon_rx.recv() {
                let got = match ask {
                    Ask::Kind(kind) => {
                        let icon = fileops::kind_icon(&kind);
                        Got::Kind(kind, icon)
                    }
                    Ask::File(path) => {
                        let icon = fileops::icon_of(&path);
                        Got::File(path, icon)
                    }
                };
                done.lock().unwrap().push(got);
                unsafe {
                    let _ = PostMessageW(Some(HWND(owner as *mut _)), WM_ICONS, WPARAM(0), LPARAM(0));
                }
            }
        });
    }

    let look = view_core::settings::FolderView { view: settings.files.view, sort: settings.files.sort, descending: settings.files.descending, used: 0 };
    let b = Box::new(Browser {
        hwnd,
        dpi: unsafe { GetDpiForWindow(hwnd) }.max(96),
        settings,
        closed: Vec::new(),
        look,
        look_open: false,
        undo: Vec::new(),
        undo_serial: 0,
        inflight: HashMap::new(),
        outcomes: Arc::default(),
        copies: HashMap::new(),
        going: HashMap::new(),
        binned: None,
        back_after: None,
        closing: false,
        telling: false,
        busy: HashMap::new(),
        next_op: 0,
        typed: false,
        select_many: HashSet::new(),
        cut: HashSet::new(),
        cut_read: Arc::default(),
        cut_round: 0,
        cut_pasted: HashMap::new(),
        jump: going::Jump::default(),
        batch: None,
        sheet_fields: Vec::new(),
        visiting: false,
        destinations: Vec::new(),
        sent: HashMap::new(),
        pasted: Arc::default(),
        making_since: None,
        button: taskbar::Button::default(),
        link_waiting: Vec::new(),
        just_opened: Vec::new(),
        followers: Vec::new(),
        handlers: Vec::new(),
        app_icons: AppIcons::default(),
        prefs: more::Prefs::default(),
        update: crate::update::Updater::new(),
        fading: None,
        sheet: None,
        sheet_scroll: 0.0,
        sheet_max: 0.0,
        side_focus: None,
        side_scroll: 0.0,
        side_max: 0.0,
        side_reveal: false,
        open_dirs: Vec::new(),
        side_menu: None,
        search_lit: false,
        folders_ours: crate::filetypes::folders_ours(),
        win_e_ours: crate::filetypes::win_e_ours(),
        space_on: crate::spacebar::enabled(),
        dialogs_ours: crate::filetypes::dialogs_ours(),
        shell: None,
        pane: pane::Pane::default(),
        peeked: None,
        peek_child: None,
        peek_seen: true,
        peek_unheard: None,
        sizes: more::Sizes::default(),
        dragged: None,
        palette,
        colors,
        d3d: None,
        gpu: None,
        text,
        tabs: vec![Tab::default()],
        tab: 0,
        dir: PathBuf::new(),
        items: Vec::new(),
        here: 0,
        rows: Vec::new(),
        groups: Vec::new(),
        selected: HashSet::new(),
        focus: None,
        anchor: None,
        loading: false,
        loading_shown: false,
        searching: false,
        error: None,
        generation: 0,
        listed: Arc::default(),
        back,
        forward,
        select_after: None,
        scroll_after: None,
        rename_after: false,
        scroll: 0.0,
        scroll_shown: 0.0,
        motion: motion_wanted(),
        fades: Fades::default(),
        arriving: false,
        heading: 0.0,
        arrive: None,
        side_mark: None,
        last_frame: None,
        filter: Field::new(200),
        search: crate::search::Search::new(hwnd, WM_FOUND),
        finding: None,
        sought: String::new(),
        found_fresh: HashSet::new(),
        found_total: 0,
        by_everything: false,
        own_engine: false,
        first_pick: None,
        edit: None,
        field_scroll: 0.0,
        field_hit: None,
        eat_char: false,
        high_surrogate: None,
        places: fileops::places(),
        drives: Vec::new(),
        drives_slot: Arc::default(),
        kinds: HashMap::new(),
        file_icons: HashMap::new(),
        icon_asked: HashSet::new(),
        icon_tx,
        icon_done,
        // A grid asks for a screenful at a time, so more hands than the viewer's filmstrip has.
        thumbs: crate::thumbs::Thumbs::with_threads(crate::thumbs::grid_threads()),
        hits: Vec::new(),
        hover: None,
        tracking: false,
        press: None,
        dragging: false,
        watcher: None,
        toast: None,
        admin_asked: false,
        pick,
    });
    BROWSER.store(Box::into_raw(b), Ordering::Release);
    let b = unsafe { &mut *BROWSER.load(Ordering::Acquire) };
    b.search.remember(b.settings.files.keep_names);
    if b.pick.is_some() {
        crate::link::ask_folders(hwnd);
    }

    // A file means its folder, with the file picked out. The network and a computer on it
    // aren't folders on a disk, and are gone to as they're named.
    let start = start.map(|p| if fileops::net(&p).is_some() || fileops::is_home(&p) { p } else { std::path::absolute(&p).unwrap_or(p) });
    let (dir, select) = match start {
        Some(p) if fileops::net(&p).is_some() || fileops::is_home(&p) || p.is_dir() => (p, None),
        Some(p) if p.is_file() => (p.parent().map(Path::to_path_buf).unwrap_or_else(fileops::home), p.file_name().map(|n| n.to_string_lossy().into_owned())),
        _ => (PathBuf::from(fileops::HOME), None),
    };
    // Folders are in every folder: their icon can be fetched while the window is being made.
    b.kinds.insert(fileops::KIND_FOLDER.to_string(), Kind { type_name: fileops::kind_name(fileops::KIND_FOLDER), icon: None, born: None });
    let _ = b.icon_tx.send(Ask::Kind(fileops::KIND_FOLDER.to_string()));
    b.visiting = true;
    b.enter(dir, select, 0.0);
    b.refresh_drives();

    // What can be done while the device is still loading, rather than in the first frame: the
    // preview's viewer started, and the fonts loaded.
    if b.geo().pane > 0.0 {
        b.pane_start();
    }
    b.text.warm(b.scale());
    crate::gfx::warm();
    util::trace("files: waiting for the device");
    b.d3d = device.join().ok().flatten();
    let (w, h) = b.client_size();
    if let Some(d3d) = &b.d3d {
        b.gpu = Gpu::new(hwnd, d3d, w as u32, h as u32).ok();
    }
    // Worth a little longer still for the window to open with its files in it, rather than
    // fill in a frame later. Nothing eases in on the way: the window itself is what's arriving.
    b.await_listing(40);
    b.arrive = None;
    unsafe {
        // What other windows have sent by now, a picker's open folders above all, is in the
        // first frame rather than pushing rows aside in the second.
        let _ = PeekMessageW(&mut MSG::default(), None, 0, 0, PM_NOREMOVE);
        let _ = ShowWindow(hwnd, if maximized { SW_SHOWMAXIMIZED } else { SW_SHOW });
        let _ = UpdateWindow(hwnd);
        // The program that asked has let this one come to the front.
        if b.pick.is_some() {
            let _ = SetForegroundWindow(hwnd);
        }
    }
    util::trace("files: window shown");
    if util::admin_window() {
        // Folders opened elsewhere go to an ordinary window. An ordinary View can still ask
        // this one to close, as the installer has it do.
        unsafe {
            let _ = ChangeWindowMessageFilterEx(hwnd, WM_CLOSE, MSGFLT_ALLOW, None);
        }
    } else if b.pick.is_none() {
        // From here on other View windows can hand it folders.
        crate::link::mark(hwnd, true);
        if std::env::args().any(|a| a == crate::update::UPDATED_ARG) {
            b.say(&format!("View is updated to {}", crate::update::CURRENT));
        }
        // Well after the window and its files are up, so looking costs the start nothing.
        unsafe {
            SetTimer(Some(hwnd), TIMER_UPDATE, 3000, None);
        }
    }

    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    // A picker says how it went: the program that asked is waiting to hear.
    b.pick.as_ref().map_or(0, |p| p.code())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What Windows makes of a command line's arguments.
    fn split(line: &[u16]) -> Vec<std::ffi::OsString> {
        use std::os::windows::ffi::OsStringExt;
        let line: Vec<u16> = "view.exe ".encode_utf16().chain(line.iter().copied()).chain([0]).collect();
        let mut count = 0;
        unsafe {
            let args = windows::Win32::UI::Shell::CommandLineToArgvW(PCWSTR(line.as_ptr()), &mut count);
            let out = (1..count as usize).map(|i| std::ffi::OsString::from_wide((*args.add(i)).as_wide())).collect();
            let _ = LocalFree(Some(HLOCAL(args as *mut _)));
            out
        }
    }

    #[test]
    fn back_and_forward_carry_over_to_the_administrators_window() {
        let paths = |places: &[&str]| places.iter().map(PathBuf::from).collect::<Vec<_>>();
        let dirs = |visits: Vec<Visit>| visits.into_iter().map(|v| v.dir).collect::<Vec<_>>();
        let back = paths(&[fileops::HOME, "\\\\", "\\\\pc", "\\\\pc\\share\\a b", "C:\\", "C:\\it's & 100% [x]", "C:\\ends\\", "C:\\--forward"]);
        let forward = paths(&["\\\\?\\C:\\dot.", "D:\\"]);
        let mut args = split(&admin_args(Path::new("C:\\here\\"), &back, &forward)).into_iter();
        assert_eq!((args.next().unwrap(), args.next().unwrap()), ("--admin".into(), "C:\\here\\".into()));
        let (b, f) = carried(args);
        assert_eq!((dirs(b), dirs(f)), (back, forward));

        // Only so many, and only so long: the nearest are the ones kept.
        let many: Vec<PathBuf> = (0..100).map(|i| PathBuf::from(format!("C:\\{i}"))).collect();
        let (b, f) = carried(split(&admin_args(Path::new("C:\\"), &many, &many)).into_iter().skip(2));
        assert_eq!((dirs(b), dirs(f)), (many[100 - CARRIED..].to_vec(), many[100 - CARRIED..].to_vec()));
        let long: Vec<PathBuf> = (0..9).map(|i| PathBuf::from(format!("C:\\{i}{}", "x".repeat(2500)))).collect();
        let args = admin_args(Path::new("C:\\"), &long, &long);
        assert!(args.len() < CARRIED_LEN + 100);
        assert_eq!(admin_args(&long[0].join("y".repeat(9000)), &long, &long).len(), 8 + 2 + 2504 + 1 + 9000 + 7 + 10);
        assert_eq!(dirs(carried(split(&args).into_iter().skip(2)).0), long[6..].to_vec());
    }

    #[test]
    fn only_folders_are_taken_from_the_command_line() {
        let given = ["C:\\early", "--back", "", "notes", "C:", "C:here", "\\here", "C:\\a\\..\\b", "\\\\.\\pipe\\x", "\\\\pc\\PIPE\\x", "\\\\?\\GLOBALROOT\\x", "--quit", "https://x.y", "shell:startup", "C:\\good"];
        let (back, forward) = carried(given.iter().map(std::ffi::OsString::from));
        assert_eq!(back.iter().map(|v| v.dir.as_path()).collect::<Vec<_>>(), [Path::new("C:\\good")]);
        assert!(forward.is_empty());
        assert_eq!(carried((0..500).map(|_| "--back".into()).chain(["C:\\late".into()])).0.len(), 0);
    }

    #[test]
    fn windows_own_folder_is_known_by_name() {
        for yes in ["C:\\System Volume Information", "d:\\system volume information\\", "\\\\?\\C:\\System Volume Information"] {
            assert!(kept_by_windows(Path::new(yes)), "{yes}");
        }
        for no in ["C:\\", "C:\\x\\System Volume Information", "C:\\System Volume Information\\x", "\\\\pc\\c\\System Volume Information"] {
            assert!(!kept_by_windows(Path::new(no)), "{no}");
        }
    }

    #[test]
    fn a_link_is_followed_to_the_folder_it_leads_to() {
        let dir = std::fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("view-links-{}", std::process::id()));
        let dir = PathBuf::from(dir.to_string_lossy().trim_start_matches("\\\\?\\"));
        let real = dir.join("the real one");
        std::fs::create_dir_all(&real).unwrap();
        let link = |name: &str, to: &Path| {
            let link = dir.join(name);
            assert!(std::process::Command::new("cmd").args(["/c", "mklink", "/j"]).arg(&link).arg(to).output().unwrap().status.success());
            link
        };
        let one = link("one", &real);
        let two = link("two", &one);
        assert_eq!(leads_to(&one), Some(Ok(real.clone())));
        assert_eq!(leads_to(&two), Some(Ok(real.clone())));
        assert_eq!(leads_to(&two.join("")), Some(Ok(real.clone())));
        assert_eq!(leads_to(&real), None);
        // A name only the long form can say is kept in it.
        let dot = PathBuf::from(format!("\\\\?\\{}", dir.join("dot.").display()));
        std::fs::create_dir(&dot).unwrap();
        let odd = dir.join("odd");
        std::os::windows::fs::symlink_dir(&dot, &odd).map(|()| {
            assert_eq!(leads_to(&odd), Some(Ok(dot.clone())));
            std::fs::remove_dir(&odd).unwrap();
        }).ok();
        std::fs::remove_dir(&dot).unwrap();
        // To a folder that's gone, and round in a ring.
        assert!(matches!(leads_to(&link("gone", &dir.join("nowhere"))), Some(Err(_))));
        let ring = link("ring", &dir.join("round"));
        link("round", &ring);
        assert!(matches!(leads_to(&ring), Some(Err(_))));
        for name in ["one", "two", "gone", "ring", "round"] {
            std::fs::remove_dir(dir.join(name)).unwrap();
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A list 400 wide and 300 tall, of cells 100 by 50, with its rows in runs this long.
    fn laid_out(lens: &[usize], cols: usize, head: f32) -> Geo {
        let list = D2D_RECT_F { left: 0.0, top: 100.0, right: 400.0, bottom: 400.0 };
        let none = D2D_RECT_F::default();
        Geo { s: 1.0, w: 400.0, h: 400.0, side: 0.0, strip: 0.0, top: 0.0, header: none, list, status: none, grid: cols > 1, cols, cell_w: 100.0, row_h: 50.0, pad_x: 10.0, pad_top: 10.0, count: lens.iter().sum(), pane: 0.0, thumb: 0.0, show: (true, true, true), head, bands: banded(&lens.iter().map(|&len| Run { len, cols, cell_w: 100.0, row_h: 50.0, cards: false }).collect::<Vec<_>>(), head), foot: 0.0 }
    }

    #[test]
    fn cards_over_rows_each_keep_their_own_size() {
        // Home: five cards two across, then three rows, each under a heading.
        let mut g = laid_out(&[8], 1, 30.0);
        g.bands = banded(&[Run { len: 5, cols: 2, cell_w: 150.0, row_h: 60.0, cards: true }, Run { len: 3, cols: 1, cell_w: 380.0, row_h: 20.0, cards: false }], 30.0);
        assert_eq!(g.content_h(), 20.0 + 30.0 + 3.0 * 60.0 + 30.0 + 3.0 * 20.0);
        let card = g.cell(3, 0.0);
        assert_eq!((card.left, card.top, card.right, card.bottom), (160.0, 200.0, 310.0, 260.0));
        let row = g.cell(6, 0.0);
        assert_eq!((row.left, row.top, row.right, row.bottom), (10.0, 370.0, 390.0, 390.0));
        assert_eq!(g.row_at(170.0, 205.0, 0.0), Some(3));
        assert_eq!(g.row_at(15.0, 375.0, 0.0), Some(6));
        // The rows' heading, and the room beside the cards, are nothing.
        assert_eq!(g.row_at(15.0, 345.0, 0.0), None);
        assert_eq!(g.row_at(315.0, 145.0, 0.0), None);
        // Down off the cards is the first row; up from it, the last line of cards.
        assert_eq!((g.step(3, 1), g.step(4, 1), g.step(5, -1), g.step(7, 1)), (4, 5, 4, 7));
        assert_eq!((g.lead(1), g.lead(3), g.lead(5), g.lead(6)), (30.0, 0.0, 30.0, 0.0));
    }

    #[test]
    fn a_box_takes_the_rows_it_touches() {
        let at = |left: f32, top: f32, right: f32, bottom: f32| D2D_RECT_F { left, top, right, bottom };
        // Rows of 50 from 110 down, and nothing under the last.
        let g = laid_out(&[4], 1, 0.0);
        assert_eq!(g.within(&at(20.0, 165.0, 30.0, 215.0)), vec![1..3]);
        assert_eq!(g.within(&at(20.0, 165.0, 20.0, 165.0)), vec![1..2]);
        assert!(g.within(&at(20.0, 320.0, 30.0, 900.0)).is_empty());
        assert_eq!(g.within(&at(20.0, 0.0, 30.0, 900.0)), vec![0..4]);
        assert!(g.within(&at(20.0, 0.0, 30.0, 90.0)).is_empty());
        assert!(g.within(&at(200.0, 0.0, 300.0, 900.0)).is_empty());
        // Tiles 100 by 50, three across: whole lines run together, parts of lines don't, and
        // the space between two tiles is neither's.
        let g = laid_out(&[8], 3, 0.0);
        assert_eq!(g.within(&at(50.0, 130.0, 150.0, 180.0)), vec![0..2, 3..5]);
        assert_eq!(g.within(&at(0.0, 130.0, 400.0, 230.0)), vec![0..8]);
        assert!(g.within(&at(250.0, 230.0, 260.0, 240.0)).is_empty());
        assert!(g.within(&at(105.0, 130.0, 115.0, 140.0)).is_empty());
        // Under headings, a heading takes nothing.
        let g = laid_out(&[2, 3], 1, 30.0);
        assert!(g.within(&at(20.0, 245.0, 30.0, 265.0)).is_empty());
        assert_eq!(g.within(&at(20.0, 195.0, 30.0, 275.0)), vec![1..3]);
    }

    #[test]
    fn a_list_in_one_piece_is_laid_out_in_even_lines() {
        let g = laid_out(&[8], 3, 0.0);
        assert_eq!(g.content_h(), 20.0 + 3.0 * 50.0);
        let c = g.cell(4, 0.0);
        assert_eq!((c.left, c.top), (110.0, 160.0));
        assert_eq!(g.row_at(115.0, 165.0, 0.0), Some(4));
        assert_eq!(g.row_at(215.0, 215.0, 0.0), None);
        assert_eq!(g.visible(0.0), 0..8);
        assert_eq!((g.step(1, 1), g.step(4, -1), g.step(1, -1), g.step(5, 1), g.step(6, 1), g.step(7, -9)), (4, 1, 1, 7, 7, 0));
        assert!(g.heads(0.0).is_empty());
        assert_eq!(g.lead(0), 0.0);
        // Nothing at all is nothing to draw or to land on.
        let empty = laid_out(&[0], 1, 0.0);
        assert_eq!((empty.content_h(), empty.visible(0.0), empty.row_at(15.0, 115.0, 0.0), empty.step(0, 1)), (20.0, 0..0, None, 0));
    }

    #[test]
    fn groups_start_on_lines_of_their_own_under_a_heading() {
        // Four, two and seven, three to a line: the headings are 30 tall.
        let g = laid_out(&[4, 2, 7], 3, 30.0);
        assert_eq!(g.content_h(), 20.0 + 3.0 * 30.0 + 6.0 * 50.0);
        let top = |row: usize| (g.cell(row, 0.0).left, g.cell(row, 0.0).top);
        assert_eq!(top(0), (10.0, 140.0));
        assert_eq!(top(3), (10.0, 190.0));
        assert_eq!(top(4), (10.0, 270.0));
        assert_eq!(top(7), (110.0, 350.0));
        // A heading isn't a row, and nor is the gap a short line leaves.
        assert_eq!(g.row_at(15.0, 115.0, 0.0), None);
        assert_eq!(g.row_at(15.0, 145.0, 0.0), Some(0));
        assert_eq!(g.row_at(15.0, 195.0, 0.0), Some(3));
        assert_eq!(g.row_at(115.0, 195.0, 0.0), None);
        assert_eq!(g.row_at(15.0, 275.0, 0.0), Some(4));
        assert_eq!(g.row_at(15.0, 75.0 + 200.0, 200.0), Some(12));
        // Up and down keep to a column across the headings, as far as the lines reach.
        assert_eq!((g.step(0, 1), g.step(1, 1), g.step(3, 1), g.step(5, 1), g.step(7, -1), g.step(2, 2)), (3, 3, 4, 7, 5, 5));
        assert_eq!((g.step(12, 1), g.step(1, -1), g.step(8, -5), g.step(0, 9)), (12, 1, 0, 12));
        assert_eq!((g.lead(0), g.lead(2), g.lead(3), g.lead(4), g.lead(9)), (30.0, 30.0, 0.0, 30.0, 0.0));
        assert_eq!(g.visible(0.0), 0..13);
        assert_eq!(g.visible(200.0), 4..13);
        assert_eq!(g.heads(0.0).iter().map(|(i, r)| (*i, r.top)).collect::<Vec<_>>(), [(0, 110.0), (1, 240.0), (2, 320.0)]);
        assert_eq!(g.heads(200.0).iter().map(|(i, r)| (*i, r.top)).collect::<Vec<_>>(), [(2, 120.0)]);
    }
}
