//! The browser standing in for Windows' Open and Save dialogs: `view.exe --pick <request>`.
//!
//! Another program asked Windows for a file. Where the user has said View should show those
//! dialogs, the library View put in Windows' place (`platforms/windows-picker`) starts View
//! with what was asked for in a small text file, and waits. The browser opens as a window of
//! that program's, with a bar along its foot: the name, the kinds of file to show, and the
//! two buttons. What's picked is written to the file the request names, and the process ends
//! with 0. Closing the window without picking ends it with 1, and anything else sends the
//! program back to Windows' own dialog.
//!
//! Everything else is the browser as it always is: typing searches, Space previews, and
//! files can be made, renamed and deleted on the way to the one that's wanted.

use super::{Act, Browser, Hit, Item, Press};
use crate::cmd::Cmd;
use crate::fileops;
use crate::popup::{Entry, Mark};
use crate::util::{self, Wide};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use view_core::field::Field;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::DirectWrite::IDWriteTextLayout;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// How tall the bar along the foot is, in DIPs.
pub const FOOT: f32 = 58.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Open,
    Save,
    Folder,
}

/// One of the kinds of file the program offers to show: "Pictures", and the names that are.
#[derive(Debug)]
pub struct Filter {
    pub name: String,
    patterns: Vec<Pattern>,
    all: bool,
}

#[derive(Debug)]
enum Pattern {
    /// `*.jpg`: by far the most there are, and told from the extension alone.
    Ext(String),
    Wild(Vec<char>),
}

impl Filter {
    fn new(name: &str, spec: &str) -> Filter {
        let specs: Vec<String> = spec.split(';').map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).collect();
        let all = specs.is_empty() || specs.iter().any(|s| s == "*.*" || s == "*");
        let patterns = specs
            .iter()
            .map(|s| match s.strip_prefix("*.") {
                Some(ext) if !ext.is_empty() && !ext.contains(['*', '?', '.']) => Pattern::Ext(ext.to_string()),
                _ => Pattern::Wild(s.chars().collect()),
            })
            .collect();
        // Programs mostly say which names they mean in what the kind is called. One that
        // doesn't has them said for it, as Windows does.
        let name = if name.contains('*') || all || spec.trim().is_empty() { name.to_string() } else { format!("{name} ({})", spec.trim()) };
        Filter { name, patterns, all }
    }

    fn takes(&self, it: &Item) -> bool {
        self.all
            || self.patterns.iter().any(|p| match p {
                Pattern::Ext(ext) => it.ext == *ext,
                Pattern::Wild(pattern) => wild(pattern, &it.name.to_lowercase().chars().collect::<Vec<_>>()),
            })
    }

    /// The extensions it names outright, the first being the one a new file is given.
    fn extensions(&self) -> impl Iterator<Item = &str> {
        self.patterns.iter().filter_map(|p| match p {
            Pattern::Ext(ext) => Some(ext.as_str()),
            Pattern::Wild(_) => None,
        })
    }
}

/// Whether a name fits a pattern with `*` (any run of characters) and `?` (any one) in it.
fn wild(pattern: &[char], name: &[char]) -> bool {
    let (mut p, mut n) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == name[n]) {
            p += 1;
            n += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some((p, n));
            p += 1;
        } else if let Some((sp, sn)) = star {
            // The last star takes one more character, and the rest is tried again.
            p = sp + 1;
            n = sn + 1;
            star = Some((sp, sn + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

/// What the program asked for.
#[derive(Debug)]
pub struct Request {
    pub mode: Mode,
    /// More than one may be picked.
    pub multi: bool,
    /// The program's window, which this one belongs to.
    pub owner: isize,
    /// The program's file name, which the folder it last picked from is kept under.
    pub app: String,
    pub title: String,
    /// What the program calls the button, and the name box, where it has names for them.
    pub ok: String,
    pub label: String,
    pub name: String,
    /// The extension a new file gets when none is typed.
    pub ext: String,
    /// Where the program said to start, and where Windows' own dialog would have.
    pub folder: Option<PathBuf>,
    pub fallback: Option<PathBuf>,
    pub filters: Vec<Filter>,
    /// Which of them is chosen to begin with.
    pub kind: usize,
    /// Ask before saving over a file that's there.
    pub overwrite: bool,
    /// A file to open has to be there.
    pub must_exist: bool,
    /// Where the answer goes.
    pub out: PathBuf,
    /// What to set when the program needn't wait any longer, if it's listening for that.
    pub free: String,
}

impl Request {
    pub fn parse(text: &str) -> Option<Request> {
        let mut r = Request { free: String::new(), mode: Mode::Open, multi: false, owner: 0, app: String::new(), title: String::new(), ok: String::new(), label: String::new(), name: String::new(), ext: String::new(), folder: None, fallback: None, filters: Vec::new(), kind: 0, overwrite: false, must_exist: false, out: PathBuf::new() };
        let mut version = 0;
        for line in text.lines() {
            let Some((name, value)) = line.split_once('=') else { continue };
            match name {
                "version" => version = value.parse().unwrap_or(0),
                "mode" => {
                    r.mode = match value {
                        "save" => Mode::Save,
                        "folder" => Mode::Folder,
                        _ => Mode::Open,
                    }
                }
                "multi" => r.multi = value == "1",
                "overwrite" => r.overwrite = value == "1",
                "mustexist" => r.must_exist = value == "1",
                "owner" => r.owner = value.parse().unwrap_or(0),
                "app" => r.app = value.to_string(),
                "title" => r.title = value.to_string(),
                "ok" => r.ok = value.replace('&', ""),
                "label" => r.label = value.replace('&', "").trim_end_matches(':').to_string(),
                "name" => r.name = value.to_string(),
                "ext" => r.ext = value.trim_start_matches('.').to_string(),
                "folder" => r.folder = Some(PathBuf::from(value)),
                "fallback" => r.fallback = Some(PathBuf::from(value)),
                "type" => r.kind = value.parse::<usize>().unwrap_or(1).saturating_sub(1),
                "filter" => {
                    if let Some((name, spec)) = value.split_once('\t') {
                        r.filters.push(Filter::new(name, spec));
                    }
                }
                "out" => r.out = PathBuf::from(value),
                "free" => r.free = value.to_string(),
                _ => {}
            }
        }
        r.kind = r.kind.min(r.filters.len().saturating_sub(1));
        (version == 1 && !r.out.as_os_str().is_empty()).then_some(r)
    }

    pub fn read(file: &Path) -> Option<Request> {
        Request::parse(&std::fs::read_to_string(file).ok()?)
    }

    /// What the window is called.
    pub fn title(&self) -> String {
        if !self.title.is_empty() {
            return self.title.clone();
        }
        match self.mode {
            Mode::Open => "Open",
            Mode::Save => "Save As",
            Mode::Folder => "Select Folder",
        }
        .to_string()
    }

    /// The folder to open in, and the name to start with.
    pub fn start(&self) -> (PathBuf, String) {
        // A whole path for a name: its folder is where to start, if nowhere else was said.
        let named = Path::new(&self.name);
        let (from_name, name) = match (named.parent().filter(|p| p.is_absolute()), named.file_name()) {
            (Some(parent), Some(name)) => (Some(parent.to_path_buf()), name.to_string_lossy().into_owned()),
            _ => (None, self.name.clone()),
        };
        let there = |p: &PathBuf| p.is_dir();
        let dir = self
            .folder
            .clone()
            .filter(there)
            .or_else(|| from_name.filter(there))
            .or_else(|| Stored::load().folder(&self.app).filter(there))
            .or_else(|| self.fallback.clone().filter(there))
            // Home has files to open, but nowhere to save one.
            .unwrap_or_else(|| if self.mode == Mode::Open { PathBuf::from(fileops::HOME) } else { fileops::home() });
        (dir, name)
    }

    /// Where the window goes: over the middle of the program's, the size it was last left.
    pub fn place(&self) -> RECT {
        use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
        let owner = HWND(self.owner as *mut _);
        unsafe {
            let mut over = RECT::default();
            // A program with no window of its own to speak of (some ask from a hidden one) has
            // its picker in the middle of the screen the mouse is on.
            let owned = self.owner != 0 && IsWindowVisible(owner).as_bool() && !IsIconic(owner).as_bool() && GetWindowRect(owner, &mut over).is_ok() && over.right - over.left >= 200 && over.bottom - over.top >= 120;
            let monitor = if owned {
                MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST)
            } else {
                let mut cursor = POINT::default();
                let _ = GetCursorPos(&mut cursor);
                MonitorFromPoint(cursor, MONITOR_DEFAULTTOPRIMARY)
            };
            let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(monitor, &mut mi);
            let work = mi.rcWork;
            if !owned {
                over = work;
            }
            let (mut dx, mut dy) = (96u32, 96u32);
            let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            let s = dx.max(96) as f32 / 96.0;
            let stored = Stored::load();
            let (w, h) = (if stored.width >= 560 { stored.width } else { 980 }, if stored.height >= 380 { stored.height } else { 640 });
            let w = ((w as f32 * s) as i32).min(work.right - work.left - 16).max(200);
            let h = ((h as f32 * s) as i32).min(work.bottom - work.top - 16).max(200);
            let x = ((over.left + over.right - w) / 2).clamp(work.left, (work.right - w).max(work.left));
            let y = ((over.top + over.bottom - h) / 2).clamp(work.top, (work.bottom - h).max(work.top));
            RECT { left: x, top: y, right: x + w, bottom: y + h }
        }
    }
}

/// What a picker remembers from one time to the next: how big its window was, and where each
/// program last picked from.
#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct Stored {
    width: u32,
    height: u32,
    /// By program, the newest last.
    folders: Vec<(String, String)>,
}

impl Stored {
    fn file() -> PathBuf {
        util::settings_dir().join("picker.json")
    }

    fn load() -> Stored {
        std::fs::read_to_string(Stored::file()).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
    }

    fn folder(&self, app: &str) -> Option<PathBuf> {
        self.folders.iter().find(|(a, _)| a.eq_ignore_ascii_case(app)).map(|(_, dir)| PathBuf::from(dir))
    }

    fn save(&self) {
        let file = Stored::file();
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(file, text);
        }
    }
}

/// A picker's own state, beside the browser's.
pub struct Pick {
    pub req: Request,
    /// The name box.
    pub name: Field,
    /// The keyboard is in it.
    pub typing: bool,
    /// What's in it was typed, rather than put there by selecting a file: then it's what
    /// counts, whatever is selected.
    typed: bool,
    /// Which kind of file is showing.
    pub kind: usize,
    /// How far the name box is scrolled sideways, and where it was last drawn, for the mouse.
    pub scroll: f32,
    pub name_hit: Option<(IDWriteTextLayout, f32, D2D_RECT_F)>,
    /// What was selected when the name box last took its name from it: quickly told, and by
    /// the files themselves.
    seen: (u64, u64),
    /// Something was picked, and written where the program will look.
    done: bool,
    /// The answer couldn't be written.
    failed: bool,
}

impl Pick {
    pub fn new(req: Request, name: &str) -> Pick {
        let mut field = Field::with_text(name, 4096);
        let typing = req.mode == Mode::Save;
        // A name to save under is ready to be typed over, all but its extension.
        if typing {
            field.anchor = 0;
            field.caret = name.rfind('.').filter(|&dot| dot > 0).map_or(name.chars().count(), |dot| name[..dot].chars().count());
        }
        Pick { kind: req.kind, req, name: field, typing, typed: !name.is_empty(), scroll: 0.0, name_hit: None, seen: (0, 0), done: false, failed: false }
    }

    /// Whether a file is one of the kind showing. Folders always are: they're the way to the rest.
    pub fn shows(&self, it: &Item) -> bool {
        if it.dir {
            return true;
        }
        self.req.mode != Mode::Folder && self.req.filters.get(self.kind).is_none_or(|f| f.takes(it))
    }

    /// Tell the program the dialog is over while this process stays on to finish its work.
    /// It goes by whether there's an answer.
    pub fn release(&self) {
        use windows::Win32::System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent};
        if self.req.free.is_empty() {
            return;
        }
        unsafe {
            if let Ok(event) = OpenEventW(EVENT_MODIFY_STATE, false, Wide::new(&self.req.free).pcwstr()) {
                let _ = SetEvent(event);
                let _ = windows::Win32::Foundation::CloseHandle(event);
            }
        }
    }

    /// What the process ends with: 0 for something picked, 1 for nothing, 2 for a failure.
    pub fn code(&self) -> i32 {
        if self.failed {
            2
        } else if self.done {
            0
        } else {
            1
        }
    }

    /// What the button says.
    pub fn ok(&self) -> &str {
        if !self.req.ok.is_empty() {
            return &self.req.ok;
        }
        match self.req.mode {
            Mode::Open => "Open",
            Mode::Save => "Save",
            Mode::Folder => "Select Folder",
        }
    }

    /// What the name box is called.
    pub fn label(&self) -> &str {
        if !self.req.label.is_empty() {
            return &self.req.label;
        }
        if self.req.mode == Mode::Folder { "Folder" } else { "File name" }
    }

    /// The kind of file showing, by name, if there are kinds to choose between.
    pub fn kind_name(&self) -> Option<&str> {
        if self.req.mode == Mode::Folder {
            return None;
        }
        self.req.filters.get(self.kind).map(|f| f.name.as_str())
    }

    /// The extension a new file gets when none is typed: the first of the kind showing, where
    /// the program gave one to begin with. Where it didn't, names are left as they're typed.
    fn extension(&self) -> Option<String> {
        if self.req.ext.is_empty() {
            return None;
        }
        Some(self.req.filters.get(self.kind).and_then(|f| f.extensions().next()).unwrap_or(&self.req.ext).to_string())
    }

    /// Whether an extension is one Windows or the kind showing knows: a name that ends in one
    /// is left alone, and one that only has a dot in it ("Notes v1.2") still gets its own.
    fn known(&self, ext: &str) -> bool {
        use windows::Win32::System::Registry::{HKEY, HKEY_CLASSES_ROOT, KEY_READ, RegCloseKey, RegOpenKeyExW};
        let ext = ext.to_lowercase();
        if ext.is_empty() || ext.contains(' ') {
            return false;
        }
        if self.req.ext.eq_ignore_ascii_case(&ext) || self.req.filters.get(self.kind).is_some_and(|f| f.extensions().any(|e| e == ext)) {
            return true;
        }
        let mut key = HKEY::default();
        unsafe {
            if RegOpenKeyExW(HKEY_CLASSES_ROOT, Wide::new(&format!(".{ext}")).pcwstr(), None, KEY_READ, &mut key).is_ok() {
                let _ = RegCloseKey(key);
                return true;
            }
        }
        false
    }
}

/// Several names as the name box holds them: each in quotation marks. One name is itself.
fn names_in(text: &str) -> Vec<String> {
    let text = text.trim();
    if text.matches('"').count() < 2 {
        return vec![text.to_string()];
    }
    text.split('"').enumerate().filter(|(i, part)| i % 2 == 1 && !part.trim().is_empty()).map(|(_, part)| part.trim().to_string()).collect()
}

impl Browser {
    /// What would be picked if the button were pressed now, for the name box of a folder
    /// picker to say.
    pub(super) fn pick_folder(&self) -> Option<PathBuf> {
        let picked: Vec<&Item> = self.rows.iter().filter(|i| self.selected.contains(i)).map(|&i| &self.items[i]).filter(|it| it.dir && it.special != Some(fileops::KIND_SERVER)).collect();
        match picked[..] {
            [one] => Some(one.path.clone()),
            [] if !self.virtual_dir() => Some(self.dir.clone()),
            _ => None,
        }
    }

    /// Whether the button has anything to act on.
    pub(super) fn pick_ready(&self) -> bool {
        let Some(pick) = &self.pick else { return false };
        match pick.req.mode {
            Mode::Folder => !self.selected.is_empty() || !self.virtual_dir(),
            Mode::Save => !pick.name.text().trim().is_empty() || !self.selected.is_empty(),
            Mode::Open => !self.selected.is_empty() || (pick.typed && !pick.name.text().trim().is_empty()),
        }
    }

    /// Put the name of what's selected in the name box, when what's selected has changed.
    pub(super) fn pick_sync(&mut self) {
        let Some(pick) = &self.pick else { return };
        // Told quickly first, every frame: how many, and which places in the list.
        let quick = self.selected.iter().fold(self.selected.len() as u64, |sum, &i| sum.wrapping_add((i as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15))) ^ ((self.items.len() as u64) << 40);
        if quick == pick.seen.0 {
            return;
        }
        // Then by the files themselves: a folder read again moves them about without
        // changing which are selected, and what's been typed since is left alone.
        let files = self.selected.iter().fold(0u64, |sum, &i| {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            self.items[i].path.hash(&mut h);
            sum.wrapping_add(h.finish())
        });
        let changed = files != pick.seen.1;
        let mode = pick.req.mode;
        let names: Vec<String> = if changed && mode != Mode::Folder { self.rows.iter().filter(|i| self.selected.contains(i)).map(|&i| &self.items[i]).filter(|it| !it.dir).take(64).map(|it| it.name.clone()).collect() } else { Vec::new() };
        let Some(pick) = &mut self.pick else { return };
        pick.seen = (quick, files);
        // A folder selected, or nothing: the name stays, for the folder it's saved into.
        let text = match &names[..] {
            [] => return,
            [one] => one.clone(),
            _ if mode == Mode::Save => return,
            many => many.iter().map(|n| format!("\"{n}\"")).collect::<Vec<_>>().join(" "),
        };
        pick.name = Field::with_text(&text, 4096);
        pick.typed = false;
        pick.scroll = 0.0;
    }

    /// A key while picking. None if it's the browser's to deal with as it always does.
    pub(super) fn pick_key(&mut self, key: VIRTUAL_KEY, ctrl: bool, shift: bool, alt: bool) -> Option<bool> {
        if self.edit.is_some() || alt {
            return None;
        }
        let hwnd = self.hwnd;
        let pick = self.pick.as_mut()?;
        if !pick.typing {
            // Tab goes between the files and the name.
            if key == VK_TAB && !ctrl && pick.req.mode != Mode::Folder {
                pick.typing = true;
                pick.name.select_all();
                self.side_focus = None;
                self.invalidate();
                return Some(true);
            }
            return None;
        }
        let before = pick.name.text();
        match key {
            VK_ESCAPE => {
                self.pick_cancel();
                return Some(true);
            }
            VK_RETURN => {
                self.pick_accept(false);
                return Some(true);
            }
            _ => {}
        }
        let f = &mut pick.name;
        match key {
            VK_TAB => pick.typing = false,
            VK_LEFT | VK_RIGHT => f.step(key == VK_RIGHT, ctrl, shift),
            VK_HOME | VK_END => f.to_end(key == VK_END, shift),
            VK_BACK => f.delete_back(ctrl),
            VK_DELETE => f.delete_forward(ctrl),
            VK_A if ctrl => f.select_all(),
            VK_C if ctrl => {
                if f.has_selection() {
                    crate::shell::copy_text(hwnd, &f.selected());
                }
            }
            VK_X if ctrl => {
                if f.has_selection() && crate::shell::copy_text(hwnd, &f.selected()) {
                    f.insert("");
                }
            }
            VK_V if ctrl => f.insert(&crate::shell::paste_text(hwnd).unwrap_or_default().replace(['\r', '\n'], " ")),
            // Up and down are the files': the keyboard goes back to them.
            VK_UP | VK_DOWN | VK_PRIOR | VK_NEXT => {
                pick.typing = false;
                return None;
            }
            // The browser's own keys still work from here.
            VIRTUAL_KEY(k) if ctrl || (VK_F1.0..=VK_F12.0).contains(&k) => return None,
            // Anything else is a character on its way.
            _ => {}
        }
        if let Some(pick) = &mut self.pick {
            if pick.name.text() != before {
                pick.typed = true;
            }
        }
        self.invalidate();
        Some(true)
    }

    /// A character while picking. True if the name box took it.
    pub(super) fn pick_char(&mut self, text: &str) -> bool {
        if self.edit.is_some() {
            return false;
        }
        let Some(pick) = self.pick.as_mut().filter(|p| p.typing) else { return false };
        pick.name.insert(text);
        pick.typed = true;
        self.invalidate();
        true
    }

    /// A click in the name box: the first takes the keyboard there with the whole name
    /// selected, and after that it puts the caret where it lands.
    pub(super) fn pick_name_click(&mut self, x: f32, extend: bool, double: bool) {
        let Some(pick) = &mut self.pick else { return };
        if pick.req.mode == Mode::Folder {
            return;
        }
        if !pick.typing || double {
            pick.typing = true;
            pick.name.select_all();
        } else {
            self.pick_name_drag(x, extend);
            self.press = Some(Press::Name);
            unsafe { SetCapture(self.hwnd) };
        }
        self.side_focus = None;
        self.invalidate();
    }

    /// The caret to where the mouse is; with `extend`, selecting up to there.
    pub(super) fn pick_name_drag(&mut self, x: f32, extend: bool) {
        let Some(pick) = &mut self.pick else { return };
        let Some((layout, ox, area)) = &pick.name_hit else { return };
        let (mut trailing, mut within) = (windows::core::BOOL(0), windows::core::BOOL(0));
        let mut m = windows::Win32::Graphics::DirectWrite::DWRITE_HIT_TEST_METRICS::default();
        unsafe {
            let _ = layout.HitTestPoint(x - ox, (area.bottom - area.top) / 2.0, &mut trailing, &mut within, &mut m);
        }
        let units = m.textPosition + if trailing.as_bool() { m.length } else { 0 };
        let at = pick.name.from_units(units);
        pick.name.place(at, extend);
        self.invalidate();
    }

    /// The kinds of file to choose between, in a menu over their box.
    pub(super) fn pick_kind_menu(&mut self) {
        let Some(pick) = &self.pick else { return };
        let Some(&(r, _)) = self.hits.iter().find(|(_, h)| *h == Hit::Kind) else { return };
        let entries: Vec<Entry> = pick.req.filters.iter().enumerate().map(|(i, f)| Entry::Item { label: f.name.clone(), key: "", cmd: Cmd::Files(Act::PickKind(i)), mark: if i == pick.kind { Mark::Dot } else { Mark::None }, enabled: true }).collect();
        // Over the box rather than under it: under it is the edge of the window.
        let s = self.scale();
        let tall = (entries.len() as f32 * 30.0 + 10.0) * s;
        let mut pt = POINT { x: r.right as i32, y: (r.top - tall - 4.0 * s) as i32 };
        unsafe {
            let _ = ClientToScreen(self.hwnd, &mut pt);
        }
        self.popup(&entries, pt.x, pt.y, true, false);
    }

    /// Show another kind of file. A name being saved under takes that kind's extension, if
    /// it had the old kind's.
    pub(super) fn pick_kind(&mut self, kind: usize) {
        let Some(pick) = &mut self.pick else { return };
        if kind >= pick.req.filters.len() || kind == pick.kind {
            return;
        }
        let was = pick.extension();
        pick.kind = kind;
        if let (Mode::Save, Some(was), Some(now)) = (pick.req.mode, was, pick.extension()) {
            let name = pick.name.text();
            if let Some(stem) = name.strip_suffix(&format!(".{was}")).filter(|stem| !stem.is_empty() && was != now) {
                pick.name = Field::with_text(&format!("{stem}.{now}"), 4096);
                pick.name.anchor = 0;
                pick.name.caret = stem.chars().count();
            }
        }
        // What's selected may not be of the new kind, and nothing stays selected unseen.
        let held = self.held();
        self.rebuild_rows();
        self.hold(held);
        let shown: std::collections::HashSet<usize> = self.rows.iter().copied().collect();
        self.selected.retain(|i| shown.contains(i));
        self.invalidate();
    }

    /// Where a name typed in the name box is: as it stands if it's a whole path, and in the
    /// folder showing if not. None for a bare name where there's no folder (Home, the network).
    fn pick_path(&self, typed: &str) -> Option<PathBuf> {
        let path = fileops::typed_path(typed);
        if path.is_absolute() || path.to_string_lossy().starts_with("\\\\") {
            return Some(path);
        }
        (!self.virtual_dir()).then(|| self.dir.join(path))
    }

    /// The button, Enter in the name box, or with `from_list` Enter or a double click on the
    /// files: pick what's selected or named, or go into the folder that is.
    pub(super) fn pick_accept(&mut self, from_list: bool) {
        let Some(pick) = &self.pick else { return };
        let (mode, multi) = (pick.req.mode, pick.req.multi);
        let picked: Vec<usize> = self.rows.iter().copied().filter(|i| self.selected.contains(i)).collect();
        let one_folder = match picked[..] {
            [one] if self.items[one].dir => Some(self.items[one].path.clone()),
            _ => None,
        };
        let text = pick.name.text().trim().to_string();
        // On the files, a folder is somewhere to go, whatever is being picked.
        if let (true, Some(dir)) = (from_list, &one_folder) {
            return self.go(dir.clone());
        }
        match mode {
            Mode::Folder => {
                let mut dirs: Vec<PathBuf> = picked.iter().map(|&i| &self.items[i]).filter(|it| it.dir && it.special != Some(fileops::KIND_SERVER)).map(|it| it.path.clone()).collect();
                if dirs.is_empty() && picked.is_empty() && !self.virtual_dir() {
                    dirs.push(self.dir.clone());
                }
                match dirs.len() {
                    0 => self.say("Pick a folder first"),
                    1 => self.pick_finish(dirs),
                    _ if multi => self.pick_finish(dirs),
                    _ => self.say("Only one folder can be picked here"),
                }
            }
            Mode::Open => {
                let typed = pick.typed && !text.is_empty();
                let must_exist = pick.req.must_exist;
                if !typed {
                    let files: Vec<PathBuf> = picked.iter().map(|&i| &self.items[i]).filter(|it| !it.dir).map(|it| it.path.clone()).collect();
                    return match (files.len(), one_folder) {
                        (0, Some(dir)) => self.go(dir),
                        (0, None) => self.say("Pick a file first"),
                        (1, _) => self.pick_finish(files),
                        _ if multi => self.pick_finish(files),
                        _ => self.say("Only one file can be picked here"),
                    };
                }
                // A name typed: a folder's is somewhere to go, a file's is the file.
                let names = names_in(&text);
                let mut files = Vec::new();
                for name in &names {
                    let Some(path) = self.pick_path(name) else { return self.say("Windows can't find that file") };
                    if path.is_dir() && names.len() == 1 {
                        if let Some(pick) = &mut self.pick {
                            pick.name = Field::new(4096);
                            pick.typed = false;
                        }
                        return self.go(path);
                    }
                    if !path.is_file() && (must_exist || path.is_dir()) {
                        return self.say(&format!("Windows can't find “{name}”"));
                    }
                    files.push(path);
                }
                match files.len() {
                    0 => self.say("Pick a file first"),
                    1 => self.pick_finish(files),
                    _ if multi => self.pick_finish(files),
                    _ => self.say("Only one file can be picked here"),
                }
            }
            Mode::Save => {
                if text.is_empty() {
                    return match one_folder {
                        Some(dir) => self.go(dir),
                        None => self.say("Type a name to save it under"),
                    };
                }
                // In quotation marks a name is taken as it's typed, with no extension added.
                let quoted = text.len() > 2 && text.starts_with('"') && text.ends_with('"');
                let Some(mut path) = self.pick_path(&text) else { return self.say("Pick a folder to save it in first") };
                if path.is_dir() {
                    // A folder typed is somewhere to go, and the name goes back to what it was.
                    if let Some(pick) = &mut self.pick {
                        let (_, name) = pick.req.start();
                        pick.name = Field::with_text(&name, 4096);
                    }
                    return self.go(path);
                }
                let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else { return self.say("Type a name to save it under") };
                if name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) {
                    return self.say("A name can't have any of these in it: \\ / : * ? \" < > |");
                }
                if !path.parent().is_some_and(|p| p.is_dir()) {
                    return self.say("That folder isn't there");
                }
                if let (false, Some(pick)) = (quoted, &self.pick) {
                    let has = path.extension().is_some_and(|e| pick.known(&e.to_string_lossy()));
                    if let (false, Some(ext)) = (has, pick.extension()) {
                        path = path.with_file_name(format!("{}.{ext}", name.trim_end_matches('.')));
                    }
                }
                let ask = self.pick.as_ref().is_some_and(|p| p.req.overwrite) && path.exists();
                if ask && !self.pick_replace(&path) {
                    return;
                }
                self.pick_finish(vec![path]);
            }
        }
    }

    /// Ask before saving over a file that's there. True if it's to be replaced.
    fn pick_replace(&mut self, path: &Path) -> bool {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let text = Wide::new(&format!("{name} is already there.\nReplace it?"));
        let title = Wide::new(&self.pick.as_ref().map(|p| p.req.title()).unwrap_or_default());
        self.paint();
        unsafe { MessageBoxW(Some(self.hwnd), text.pcwstr(), title.pcwstr(), MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) == IDYES }
    }

    /// Write down what was picked, where the program will look for it, and close.
    fn pick_finish(&mut self, paths: Vec<PathBuf>) {
        // Where this program picked from is where it starts next time.
        let from = if self.virtual_dir() { paths.first().and_then(|p| p.parent()).map(Path::to_path_buf) } else { Some(self.dir.clone()) };
        let Some(pick) = &mut self.pick else { return };
        let kind = if pick.req.filters.is_empty() { 0 } else { pick.kind + 1 };
        let mut answer = format!("ok\ntype={kind}\n");
        for path in &paths {
            answer.push_str(&path.to_string_lossy());
            answer.push('\n');
        }
        pick.done = std::fs::write(&pick.req.out, answer).is_ok();
        pick.failed = !pick.done;
        if let (true, Some(dir), false) = (pick.done, from, pick.req.app.is_empty()) {
            let mut stored = Stored::load();
            stored.folders.retain(|(app, _)| !app.eq_ignore_ascii_case(&pick.req.app));
            stored.folders.push((pick.req.app.clone(), dir.to_string_lossy().into_owned()));
            let extra = stored.folders.len().saturating_sub(80);
            stored.folders.drain(..extra);
            stored.save();
        }
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }

    pub(super) fn pick_cancel(&mut self) {
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }

    /// The window is closing: keep its size for next time, and hand the program its own
    /// window back before this one goes, so that it's the one left in front.
    pub(super) fn pick_closing(&mut self) {
        let Some(pick) = &self.pick else { return };
        let mut wp = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        if unsafe { GetWindowPlacement(self.hwnd, &mut wp) }.is_ok() {
            let (r, s) = (wp.rcNormalPosition, self.scale());
            let mut stored = Stored::load();
            (stored.width, stored.height) = (((r.right - r.left) as f32 / s).round() as u32, ((r.bottom - r.top) as f32 / s).round() as u32);
            stored.save();
        }
        let owner = HWND(pick.req.owner as *mut _);
        unsafe {
            if pick.req.owner != 0 && IsWindow(Some(owner)).as_bool() {
                let _ = EnableWindow(owner, true);
                let _ = SetForegroundWindow(owner);
            }
        }
    }

    /// Take out of a menu what a picker has no use for (tabs, and the settings), or what an
    /// administrator's window doesn't do.
    pub(super) fn pick_prune(&self, entries: &mut Vec<Entry>) {
        let (picker, admin) = (self.pick.is_some(), crate::util::admin_window());
        if !picker && !admin {
            return;
        }
        entries.retain(|e| !matches!(e, Entry::Item { cmd: Cmd::Files(act), .. } if (picker && no_use(*act)) || (admin && super::not_as_admin(*act))));
        // Lines either side of what went are one line now, and none starts or ends the menu.
        let mut last_was_line = true;
        entries.retain(|e| {
            let line = matches!(e, Entry::Separator);
            let keep = !(line && last_was_line);
            last_was_line = line;
            keep
        });
        if matches!(entries.last(), Some(Entry::Separator)) {
            entries.pop();
        }
    }
}

/// What a picker doesn't do: it's one folder at a time, and its settings are the browser's.
pub fn no_use(act: Act) -> bool {
    matches!(act, Act::NewTab | Act::OpenInTab | Act::CloseOthers(_) | Act::NextTab(_) | Act::GoTab(_) | Act::ReopenTab | Act::Options | Act::Keys | Act::Everywhere)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str) -> Item {
        let ext = Path::new(name).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        Item { name: name.to_string(), path: PathBuf::from(name), dir: false, size: 0, modified: None, hidden: false, ext, special: None, date: std::cell::OnceCell::new(), day: std::cell::OnceCell::new() }
    }

    #[test]
    fn a_request_is_read_line_by_line() {
        let r = Request::parse("version=1\nmode=save\noverwrite=1\nowner=1234\napp=notepad.exe\ntitle=Save As\nok=&Save\nlabel=File &name:\nname=Untitled.txt\next=txt\ntype=2\nfilter=Text Documents (*.txt)\t*.txt\nfilter=All files\t*.*\nfolder=C:\\Windows\nout=C:\\Temp\\answer.txt\n").unwrap();
        assert_eq!((r.mode, r.overwrite, r.multi, r.owner), (Mode::Save, true, false, 1234));
        assert_eq!((r.ok.as_str(), r.label.as_str(), r.name.as_str(), r.ext.as_str()), ("Save", "File name", "Untitled.txt", "txt"));
        assert_eq!((r.kind, r.filters.len()), (1, 2));
        assert_eq!(r.filters[0].name, "Text Documents (*.txt)");
        assert_eq!(r.out, PathBuf::from("C:\\Temp\\answer.txt"));
        // Nowhere for the answer to go, or a version from the future: not a request.
        assert!(Request::parse("version=1\nmode=open\n").is_none());
        assert!(Request::parse("version=2\nout=C:\\x\n").is_none());
        // A kind past the end is the last one.
        assert_eq!(Request::parse("version=1\nout=x\ntype=9\nfilter=A\t*.a\n").unwrap().kind, 0);
    }

    #[test]
    fn a_kind_takes_the_files_its_patterns_name() {
        let pictures = Filter::new("Pictures", "*.jpg;*.JPEG; *.png");
        assert_eq!(pictures.name, "Pictures (*.jpg;*.JPEG; *.png)");
        assert!(pictures.takes(&file("a.jpg")) && pictures.takes(&file("B.JPEG")) && pictures.takes(&file("c.png")));
        assert!(!pictures.takes(&file("a.gif")) && !pictures.takes(&file("jpg")));
        assert_eq!(pictures.extensions().collect::<Vec<_>>(), ["jpg", "jpeg", "png"]);
        let all = Filter::new("All files (*.*)", "*.*");
        assert!(all.takes(&file("anything")) && all.takes(&file("a.b.c")));
        assert_eq!(all.name, "All files (*.*)");
        let odd = Filter::new("Reports", "report-??.tar.gz;Makefile");
        assert!(odd.takes(&file("Report-01.tar.gz")) && odd.takes(&file("makefile")));
        assert!(!odd.takes(&file("report-1.tar.gz")) && !odd.takes(&file("makefile.txt")));
    }

    #[test]
    fn patterns_match_as_windows_names_do() {
        let fits = |pattern: &str, name: &str| wild(&pattern.chars().collect::<Vec<_>>(), &name.chars().collect::<Vec<_>>());
        assert!(fits("*", "") && fits("*", "a") && fits("a*c", "abc") && fits("a*c", "ac") && fits("*.t?t", "x.txt"));
        assert!(fits("*a*b*", "xxaxxbxx") && fits("a**", "a"));
        assert!(!fits("a*c", "ab") && !fits("?", "") && !fits("*.txt", "x.txt2") && !fits("", "a"));
    }

    #[test]
    fn several_names_come_in_quotation_marks() {
        assert_eq!(names_in("one.txt"), ["one.txt"]);
        assert_eq!(names_in(" \"a b.txt\" \"c.txt\" "), ["a b.txt", "c.txt"]);
        assert_eq!(names_in("\"only one.txt\""), ["only one.txt"]);
    }

    #[test]
    fn the_folder_picker_shows_only_folders() {
        let mut req = Request::parse("version=1\nmode=folder\nout=x\nfilter=Text\t*.txt\n").unwrap();
        let folder = Item { dir: true, ..file("Stuff") };
        let pick = Pick::new(Request::parse("version=1\nmode=folder\nout=x\n").unwrap(), "");
        assert!(pick.shows(&folder) && !pick.shows(&file("a.txt")));
        req.mode = Mode::Open;
        let pick = Pick::new(req, "");
        assert!(pick.shows(&folder) && pick.shows(&file("a.txt")) && !pick.shows(&file("a.png")));
    }

    #[test]
    fn a_name_to_save_under_starts_selected_up_to_its_extension() {
        let pick = Pick::new(Request::parse("version=1\nmode=save\nout=x\next=txt\nfilter=Text\t*.txt\nfilter=Web page\t*.htm;*.html\n").unwrap(), "Notes.txt");
        assert!(pick.typing);
        assert_eq!((pick.name.anchor, pick.name.caret), (0, 5));
        assert_eq!(pick.extension().as_deref(), Some("txt"));
        assert!(pick.known("TXT") && !pick.known("2") && !pick.known(""));
    }
}
