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

/// What the file browser orders a folder by. Folders always come first.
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
    /// Work out how big folders are, and show it.
    pub folder_sizes: bool,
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
            folder_sizes: false,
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
    fn broken_files_give_defaults() {
        let path = std::env::temp_dir().join(format!("view-settings-bad-{}.json", std::process::id()));
        std::fs::write(&path, "{not json").unwrap();
        assert_eq!(Settings::load(&path), Settings::default());
        std::fs::remove_file(&path).unwrap();
    }
}
