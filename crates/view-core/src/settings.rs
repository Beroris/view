//! The user's choices, saved as JSON. Every field has a default, so an old or hand-edited file
//! still loads, and anything unknown is ignored.

use crate::folder::SortKey;
use crate::mesh::Axis;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    #[default]
    System,
    Dark,
    Light,
}

/// What's behind the image.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Backdrop {
    /// The theme's own background.
    #[default]
    Theme,
    Black,
    Grey,
    White,
}

/// What's behind the transparent parts of an image.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Transparency {
    /// A checkerboard, dark or light to suit the backdrop.
    #[default]
    Checkerboard,
    /// The backdrop shows through.
    Backdrop,
    White,
    Black,
}

/// What the scroll wheel does without Ctrl.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Wheel {
    #[default]
    Zoom,
    Navigate,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Toolbar {
    /// Shown while the mouse moves, hidden when it rests.
    #[default]
    Auto,
    Always,
    /// The minimal mode: hidden unless the mouse is right over where it would be.
    Hidden,
}

/// What the Space preview does when you click or switch away from File Explorer.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeekMode {
    /// It closes, like a pop-up.
    #[default]
    Popup,
    /// It stays, above every window, until it's closed.
    OnTop,
    /// It stays, like any other window: other apps can cover it, and it comes back up with
    /// File Explorer.
    Window,
}

/// How the icons File Explorer shows for View's files look: a white page, the way Windows'
/// own file icons are, or a dark one. By default, whichever suits Windows' light or dark mode.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileIcons {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Placement {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub maximized: bool,
}

/// How the file browser lays a folder out.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilesView {
    /// One file a line, with its date, type and size.
    #[default]
    Details,
    /// Thumbnails.
    Grid,
}

/// Whether the file browser lists a folder's folders ahead of its files.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FoldersFirst {
    Always,
    /// Only when sorted by name: by date, type or size they take their place among the files.
    #[default]
    ByName,
    Never,
}

impl FoldersFirst {
    /// Whether folders come first in a folder sorted this way.
    pub fn applies(self, sort: FilesSort) -> bool {
        match self {
            FoldersFirst::Always => true,
            FoldersFirst::ByName => sort == FilesSort::Name,
            FoldersFirst::Never => false,
        }
    }
}

/// Whether a folder sorted by date is split under headings, and what the headings are.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DateGroups {
    #[default]
    Off,
    /// By how long ago, as File Explorer does: today, yesterday, last week and so on.
    Periods,
    /// A heading for every day.
    Days,
}

impl DateGroups {
    /// Whether a folder sorted this way is split: only dates make groups.
    pub fn applies(self, sort: FilesSort) -> bool {
        self != DateGroups::Off && sort == FilesSort::Modified
    }
}

/// What the file browser orders a folder by. Whether folders come first is `FoldersFirst`'s.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilesSort {
    #[default]
    Name,
    Modified,
    Kind,
    Size,
}

/// How one folder is laid out, where that differs from the rest.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FolderView {
    pub view: FilesView,
    pub sort: FilesSort,
    pub descending: bool,
    /// When it was last chosen or used, in seconds since 1970: the oldest go first when there
    /// are too many to keep.
    pub used: u64,
}

/// The most folders whose own layout is remembered.
pub const FOLDER_VIEWS: usize = 400;

/// A file opened from the file browser, and when, in seconds since 1970.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Opened {
    pub path: String,
    pub at: u64,
}

/// A folder that's been gone to in the file browser: how many times, and when last, in seconds
/// since 1970. Going to a folder by typing part of its name puts these first.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Visited {
    pub path: String,
    pub times: u32,
    pub at: u64,
}

/// The most visited folders that are remembered.
pub const VISITED: usize = 300;

/// The most opened files that are remembered.
pub const RECENT_FILES: usize = 40;

/// The file browser's own choices.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Files {
    /// How a folder is laid out, unless it has a layout of its own in `folders`.
    pub view: FilesView,
    pub sort: FilesSort,
    pub descending: bool,
    /// Show hidden files.
    pub hidden: bool,
    pub placement: Option<Placement>,
    /// How big the grid's thumbnails are, in DIPs.
    pub thumb: u32,
    /// Rows closer together in the details view.
    pub compact: bool,
    /// The details view's columns after the name.
    pub show_date: bool,
    pub show_type: bool,
    pub show_size: bool,
    /// A layout chosen in a folder stays with that folder, rather than becoming everyone's.
    pub per_folder: bool,
    /// A folder that's mostly pictures and videos opens as a grid, unless it has its own layout.
    pub auto_grid: bool,
    /// Folders with a layout of their own, by path in lower case.
    pub folders: BTreeMap<String, FolderView>,
    /// The preview pane down the right, and how wide it is in DIPs.
    pub preview: bool,
    pub preview_width: u32,
    /// Folders the user has put in the sidebar.
    pub pins: Vec<String>,
    /// A new tab opens the user's own folder rather than the one showing.
    pub new_tab_home: bool,
    /// One click opens, as a link does.
    pub single_click: bool,
    /// Show files' extensions.
    pub extensions: bool,
    /// Ask before sending files to the Recycle Bin.
    pub confirm_delete: bool,
    /// No tab strip while there's only the one tab.
    pub hide_single_tab: bool,
    /// Let Everything answer searches when it's running.
    pub everything: bool,
    /// Keep the names of files on disk, so that the first search next time is quick too.
    pub keep_names: bool,
    /// Work out how big folders are, and show it.
    pub folder_sizes: bool,
    /// When folders are listed ahead of files.
    pub folders_first: FoldersFirst,
    /// Whether a folder sorted by date is split under headings.
    pub group_dates: DateGroups,
    /// The files opened from the browser, newest first: Home lists them.
    pub recent: Vec<Opened>,
    /// The folders gone to, and how often.
    pub visited: Vec<Visited>,
    /// A folder opened from another program gets a window of its own, not a tab in this one.
    pub new_windows: bool,
    /// Home lists nothing opened before this, in seconds since 1970: when its list was last
    /// cleared.
    pub recent_since: u64,
}

impl Default for Files {
    fn default() -> Self {
        Files {
            view: FilesView::Details,
            sort: FilesSort::Name,
            descending: false,
            hidden: false,
            placement: None,
            thumb: 96,
            compact: false,
            show_date: true,
            show_type: true,
            show_size: true,
            per_folder: true,
            auto_grid: true,
            folders: BTreeMap::new(),
            preview: false,
            preview_width: 340,
            pins: Vec::new(),
            new_tab_home: false,
            single_click: false,
            extensions: true,
            confirm_delete: false,
            hide_single_tab: false,
            everything: true,
            keep_names: true,
            folder_sizes: false,
            folders_first: FoldersFirst::ByName,
            group_dates: DateGroups::Off,
            recent: Vec::new(),
            visited: Vec::new(),
            new_windows: false,
            recent_since: 0,
        }
    }
}

impl Files {
    /// Remember a folder's own layout, forgetting the ones longest unused if there are too many.
    pub fn remember(&mut self, folder: &str, look: FolderView) {
        self.folders.insert(folder.to_lowercase(), look);
        while self.folders.len() > FOLDER_VIEWS {
            let Some(oldest) = self.folders.iter().min_by_key(|(_, v)| v.used).map(|(k, _)| k.clone()) else { break };
            self.folders.remove(&oldest);
        }
    }

    pub fn remembered(&self, folder: &str) -> Option<FolderView> {
        self.folders.get(&folder.to_lowercase()).copied()
    }

    /// A file was opened: it goes to the front of the ones remembered, once, and the oldest
    /// go when there are too many.
    pub fn opened(&mut self, path: &str, at: u64) {
        let key = path.to_lowercase();
        self.recent.retain(|o| o.path.to_lowercase() != key);
        self.recent.insert(0, Opened { path: path.to_string(), at });
        self.recent.truncate(RECENT_FILES);
    }

    /// A folder was gone to. When there are too many, the ones worth least go.
    pub fn went(&mut self, path: &str, at: u64) {
        let key = path.to_lowercase();
        match self.visited.iter_mut().find(|v| v.path.to_lowercase() == key) {
            Some(v) => (v.times, v.at) = (v.times.saturating_add(1), at),
            None => self.visited.push(Visited { path: path.to_string(), times: 1, at }),
        }
        self.trim_visited(at);
    }

    fn trim_visited(&mut self, now: u64) {
        if self.visited.len() > VISITED {
            let worth = |v: &Visited| crate::jump::worth(v.times, now.saturating_sub(v.at));
            self.visited.sort_by(|a, b| worth(b).total_cmp(&worth(a)));
            self.visited.truncate(VISITED);
        }
    }

    /// Forget what was opened and where the user has been, and have Home show nothing from
    /// before now.
    pub fn clear_recent(&mut self, at: u64) {
        self.recent.clear();
        self.visited.clear();
        self.recent_since = at;
    }

    /// Take in what's been opened, or cleared, as another window saved it: each window keeps
    /// its own copy of this, and the last to save would otherwise undo the others.
    pub fn merge_recent(&mut self, theirs: &Files) {
        self.recent_since = self.recent_since.max(theirs.recent_since);
        for o in &theirs.recent {
            let key = o.path.to_lowercase();
            match self.recent.iter_mut().find(|m| m.path.to_lowercase() == key) {
                Some(mine) => mine.at = mine.at.max(o.at),
                None => self.recent.push(o.clone()),
            }
        }
        let since = self.recent_since;
        self.recent.retain(|o| o.at >= since);
        self.recent.sort_by(|a, b| b.at.cmp(&a.at));
        self.recent.truncate(RECENT_FILES);
        for v in &theirs.visited {
            let key = v.path.to_lowercase();
            match self.visited.iter_mut().find(|m| m.path.to_lowercase() == key) {
                Some(mine) => (mine.times, mine.at) = (mine.times.max(v.times), mine.at.max(v.at)),
                None => self.visited.push(v.clone()),
            }
        }
        self.visited.retain(|v| v.at >= since);
        let latest = self.visited.iter().map(|v| v.at).max().unwrap_or(0);
        self.trim_visited(latest);
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub files: Files,
    pub theme: Theme,
    /// The accent colour as "#rrggbb", or empty for the system's.
    pub accent: String,
    pub backdrop: Backdrop,
    pub transparency: Transparency,
    pub sort: SortKey,
    pub sort_descending: bool,
    /// Go from the last image round to the first.
    pub wrap: bool,
    /// Wrap long lines while editing text.
    pub text_wrap: bool,
    pub wheel: Wheel,
    pub toolbar: Toolbar,
    /// Enlarge images smaller than the window to fill it when fitting.
    pub upscale_small: bool,
    /// Animate zooming.
    pub smooth_zoom: bool,
    /// Show pixels as squares when zoomed in a long way, instead of smoothing them.
    pub pixelated_zoom: bool,
    pub info_panel: bool,
    pub confirm_delete: bool,
    /// Esc closes View when there's nothing else for it to close.
    pub escape_closes: bool,
    pub placement: Option<Placement>,
    /// How loud videos and music play, from 0 to 1, and whether they're muted.
    pub volume: f32,
    pub muted: bool,
    /// Megabytes for decoded images, 0 for a size picked from the machine's memory.
    pub cache_mb: u32,
    /// Keep the zoom and the part of the picture shown when going to the next photo.
    pub keep_zoom: bool,
    /// Remember where each video was left off, even after View is closed.
    pub resume_videos: bool,
    pub peek_mode: PeekMode,
    /// A strip of thumbnails over the bottom, with the toolbar.
    pub filmstrip: bool,
    /// How big the grid's thumbnails are, in DIPs.
    pub grid_size: u32,
    /// Look for a new version once a day, and install it when View closes.
    pub check_updates: bool,
    pub file_icons: FileIcons,
    /// Which way is up in 3D models whose files don't say, by kind ("STEP"), where it isn't Z.
    pub model_up: BTreeMap<String, Axis>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            files: Files::default(),
            theme: Theme::System,
            accent: String::new(),
            backdrop: Backdrop::Theme,
            transparency: Transparency::Checkerboard,
            sort: SortKey::Name,
            sort_descending: false,
            wrap: true,
            text_wrap: true,
            wheel: Wheel::Zoom,
            toolbar: Toolbar::Auto,
            upscale_small: false,
            smooth_zoom: true,
            pixelated_zoom: true,
            info_panel: false,
            confirm_delete: true,
            escape_closes: false,
            placement: None,
            volume: 1.0,
            muted: false,
            cache_mb: 0,
            keep_zoom: false,
            resume_videos: false,
            peek_mode: PeekMode::Popup,
            filmstrip: true,
            grid_size: 170,
            check_updates: true,
            file_icons: FileIcons::System,
            model_up: BTreeMap::new(),
        }
    }
}

impl Settings {
    pub fn load(path: &Path) -> Settings {
        std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    /// What's saved, for adding to and saving again: defaults if nothing has been saved yet,
    /// or what's there can't be made sense of. `None` if it's there but couldn't be read just
    /// now, when saving over it would throw away whatever it holds.
    pub fn saved(path: &Path) -> Option<Settings> {
        match std::fs::read_to_string(path) {
            Ok(text) => Some(serde_json::from_str(&text).unwrap_or_default()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(Settings::default()),
            Err(_) => None,
        }
    }

    /// Save by writing a new file and moving it into place, so a crash mid-write can't leave
    /// half a file. The new file is this process's own: two windows saving at once each
    /// write a whole one, and the last moved into place is what's kept.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
        std::fs::write(&tmp, serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?)?;
        std::fs::rename(&tmp, path).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
    }

    /// The accent colour, if a valid one is set.
    pub fn accent_rgb(&self) -> Option<(u8, u8, u8)> {
        let hex = self.accent.trim().trim_start_matches('#');
        if hex.len() != 6 {
            return None;
        }
        let v = u32::from_str_radix(hex, 16).ok()?;
        Some(((v >> 16) as u8, (v >> 8) as u8, v as u8))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_come_first_by_name_unless_told_otherwise() {
        // A settings file from before the choice existed gets the usual answer.
        let s: Settings = serde_json::from_str(r#"{"files":{"sort":"modified"}}"#).unwrap();
        assert_eq!(s.files.folders_first, FoldersFirst::ByName);
        assert!(FoldersFirst::ByName.applies(FilesSort::Name));
        for sort in [FilesSort::Modified, FilesSort::Kind, FilesSort::Size] {
            assert!(!FoldersFirst::ByName.applies(sort));
            assert!(FoldersFirst::Always.applies(sort));
        }
        assert!(!FoldersFirst::Never.applies(FilesSort::Name));
        let s: Settings = serde_json::from_str(r#"{"files":{"folders_first":"always"}}"#).unwrap();
        assert_eq!(s.files.folders_first, FoldersFirst::Always);
    }

    #[test]
    fn dates_are_only_grouped_when_asked_and_sorted_by_date() {
        let s: Settings = serde_json::from_str(r#"{"files":{"sort":"modified"}}"#).unwrap();
        assert_eq!(s.files.group_dates, DateGroups::Off);
        assert!(!DateGroups::Off.applies(FilesSort::Modified));
        for groups in [DateGroups::Periods, DateGroups::Days] {
            assert!(groups.applies(FilesSort::Modified));
            assert!(!groups.applies(FilesSort::Name));
        }
        let s: Settings = serde_json::from_str(r#"{"files":{"group_dates":"days"}}"#).unwrap();
        assert_eq!(s.files.group_dates, DateGroups::Days);
    }

    #[test]
    fn partial_files_fill_in_defaults() {
        let s: Settings = serde_json::from_str(r#"{"theme":"light","unknown":1}"#).unwrap();
        assert_eq!(s.theme, Theme::Light);
        assert!(s.wrap);
        assert_eq!(s.sort, SortKey::Name);
    }

    #[test]
    fn round_trips_through_a_file() {
        let path = std::env::temp_dir().join(format!("view-settings-{}.json", std::process::id()));
        let s = Settings { sort: SortKey::Modified, accent: "#4c8dff".into(), model_up: [("STEP".to_string(), Axis::Y)].into(), ..Settings::default() };
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path), s);
        assert_eq!(s.accent_rgb(), Some((0x4c, 0x8d, 0xff)));
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn folders_keep_their_own_layout_up_to_a_point() {
        let mut f = Files::default();
        for n in 0..FOLDER_VIEWS as u64 + 5 {
            f.remember(&format!("C:\\Folder {n}"), FolderView { view: FilesView::Grid, used: n, ..FolderView::default() });
        }
        assert_eq!(f.folders.len(), FOLDER_VIEWS);
        assert_eq!(f.remembered("c:\\folder 0"), None);
        assert_eq!(f.remembered("C:\\FOLDER 404").map(|v| v.view), Some(FilesView::Grid));
        let s: Settings = serde_json::from_str(r#"{"files":{"view":"grid"}}"#).unwrap();
        assert!(s.files.extensions && s.files.show_size && s.files.thumb == 96);
    }

    #[test]
    fn opened_files_are_kept_newest_first_and_once() {
        let mut f = Files::default();
        for n in 0..RECENT_FILES as u64 + 5 {
            f.opened(&format!("C:\\File {n}.txt"), n);
        }
        assert_eq!(f.recent.len(), RECENT_FILES);
        assert_eq!(f.recent[0].at, RECENT_FILES as u64 + 4);
        // Opened again, however it's spelled: it moves to the front rather than being listed twice.
        f.opened("c:\\file 10.TXT", 99);
        assert_eq!((f.recent.len(), f.recent[0].at), (RECENT_FILES, 99));
        assert_eq!(f.recent.iter().filter(|o| o.path.to_lowercase() == "c:\\file 10.txt").count(), 1);
        // Another window opened one of the same later, and one of its own.
        let mut other = Files::default();
        other.opened("C:\\File 10.txt", 150);
        other.opened("C:\\Other.txt", 140);
        f.merge_recent(&other);
        assert_eq!(f.recent.iter().take(3).map(|o| o.at).collect::<Vec<_>>(), [150, 140, RECENT_FILES as u64 + 4]);
        assert_eq!(f.recent.len(), RECENT_FILES);
        f.clear_recent(120);
        assert!(f.recent.is_empty() && f.recent_since == 120);
        // A window that hasn't heard of the clearing doesn't bring the old ones back.
        let mut stale = Files::default();
        stale.opened("C:\\Old.txt", 100);
        stale.opened("C:\\New.txt", 130);
        stale.merge_recent(&f);
        assert_eq!(stale.recent.iter().map(|o| o.path.as_str()).collect::<Vec<_>>(), ["C:\\New.txt"]);
        // Settings from before any of this still load.
        let s: Settings = serde_json::from_str(r#"{"files":{"view":"grid"}}"#).unwrap();
        assert!(s.files.recent.is_empty() && s.files.recent_since == 0);
    }

    #[test]
    fn broken_files_give_defaults() {
        let path = std::env::temp_dir().join(format!("view-settings-bad-{}.json", std::process::id()));
        std::fs::write(&path, "{not json").unwrap();
        assert_eq!(Settings::load(&path), Settings::default());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn folders_gone_to_are_counted_once_each_and_cleared_with_the_rest() {
        let mut f = Files::default();
        f.went("C:\\Work", 100);
        f.went("c:\\work", 200);
        assert_eq!((f.visited.len(), f.visited[0].times, f.visited[0].at), (1, 2, 200));
        let mut other = Files::default();
        other.went("C:\\Play", 150);
        f.merge_recent(&other);
        assert_eq!(f.visited.len(), 2);
        // Another window that still has them doesn't bring them back.
        let old = f.clone();
        f.clear_recent(300);
        f.merge_recent(&old);
        assert!(f.visited.is_empty());
        for i in 0..VISITED as u64 + 20 {
            f.went(&format!("C:\\{i}"), 1000 + i);
        }
        assert_eq!(f.visited.len(), VISITED);
    }
}
