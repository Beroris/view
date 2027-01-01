//! Everything the user can ask View to do, from a key, a button or the menu.

use crate::editing::Act;
use crate::model::Preset;
use view_core::folder::SortKey;
use view_core::settings::{Backdrop, FileIcons, PeekMode, Theme, Toolbar, Transparency, Wheel};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cmd {
    Open,
    Next,
    Prev,
    First,
    Last,
    ZoomIn,
    ZoomOut,
    Fit,
    Actual,
    /// Fit if zoomed, 100% if fitted: what clicking the zoom figure does.
    FitOrActual,
    Fullscreen,
    RotateCw,
    RotateCcw,
    FlipH,
    FlipV,
    /// Save the turn in the photo's EXIF orientation, without saving its pixels again.
    SaveRotation,
    CopyImage,
    CopyFile,
    CopyPath,
    /// The text selected in a document preview.
    CopyText,
    Reveal,
    OpenWith,
    Delete,
    Info,
    Properties,
    Reload,
    Close,
    Minimize,
    /// Maximise, or restore if maximised.
    Maximize,
    /// Hide or show all of View's own interface.
    ToggleUi,
    Menu,
    About,
    /// Say what would be filled in on GitHub's form for reporting a problem, and offer to open it.
    Report,
    Theme(Theme),
    Backdrop(Backdrop),
    Transparency(Transparency),
    Sort(SortKey),
    SortDescending,
    Toolbar(Toolbar),
    Wheel(Wheel),
    /// What the Space preview does when you click away from File Explorer.
    PeekMode(PeekMode),
    /// How File Explorer's icons for View's files look.
    FileIcons(FileIcons),
    UpscaleSmall,
    SmoothZoom,
    /// Open the next photo zoomed the way this one is.
    KeepZoom,
    /// Remember where videos were left off after View is closed.
    ResumeVideos,
    PixelatedZoom,
    Wrap,
    ConfirmDelete,
    EscapeCloses,
    /// Turn Space preview in File Explorer on or off.
    SpacePreview,
    /// Play or pause a video or song.
    PlayPause,
    /// Sound on or off.
    Mute,
    /// Skip forwards or back this many seconds.
    Skip(i32),
    /// Pause and move one video frame on (true) or back.
    StepFrame(bool),
    /// From the Space preview: open the file in a View window.
    OpenInView,
    /// In a document in the preview: look for words, or go to a page.
    Find,
    GoToPage,
    FindNext,
    FindPrev,
    /// Close the find or page box.
    CloseBar,
    /// Look for a new version, or install the one that's downloaded.
    Update,
    /// Whether View looks for new versions by itself.
    AutoUpdate,
    /// Show a Markdown file or a web page as its text (true), or laid out to read.
    ShowText(bool),
    /// Play videos and songs at `SPEEDS[n]` times normal speed, or step through the speeds.
    Speed(u8),
    Faster,
    Slower,
    /// The playing speeds, as a menu by the speed button.
    SpeedMenu,
    /// Make the photo the desktop background.
    SetWallpaper,
    /// Put back the last file deleted, or the photo as it was before it was saved over; while
    /// trimming, the last change.
    Undo,
    /// While trimming, do again the last change undone.
    Redo,
    /// Every file in the folder as a grid of thumbnails, or back to the one picked.
    Grid,
    /// Show or hide the strip of thumbnails over the bottom.
    Filmstrip,
    /// Crop, straighten and adjust the photo, then save it or a copy.
    Edit,
    /// Save the edited photo over the original.
    EditSave,
    /// Save the edited photo as a copy beside the original.
    EditSaveCopy,
    EditCancel,
    EditReset,
    /// Hold the crop to `Aspect::ALL[n]`.
    EditAspect(u8),
    /// Turn the photo being edited a quarter turn, clockwise or not.
    EditTurn(bool),
    /// Leave the sound out of the trimmed video, or keep it.
    TrimSound,
    /// Start (true) or end the trimmed video where it's playing.
    TrimMark(bool),
    /// Split the video in two where it's playing.
    TrimSplit,
    /// Delete the part picked, or put it back.
    TrimDelete,
    /// Silence the part picked, or give it its sound back.
    TrimPartSound,
    /// A 3D model: go to a named view, or (with none) the next of them.
    ModelView(Option<Preset>),
    /// Solid, solid with edges, or wireframe; with none, the next of them.
    ModelShading(Option<crate::model::Shading>),
    /// Perspective or flat (orthographic).
    ModelOrtho,
    /// Turn on its own like a turntable, or stop.
    ModelSpin,
    /// Pick two points to measure between, or stop.
    ModelMeasure,
    /// Stand the model on this axis, or (with none) the next; remembered for files of its kind
    /// that don't say which way is up.
    ModelUp(Option<view_core::mesh::Axis>),
    /// Something the file browser does: its menus are View's own, and hand back one of these.
    Files(crate::files::Act),
    /// Something done to the text file being edited.
    Text(crate::editing::Act),
}

/// The speeds videos and songs can play at.
pub const SPEEDS: [f64; 8] = [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0];

/// A speed as the button shows it: "1×", "1.5×", "0.25×".
pub fn speed_label(rate: f64) -> String {
    let s = format!("{rate:.2}");
    format!("{}×", s.trim_end_matches('0').trim_end_matches('.'))
}

impl Cmd {
    /// What a toolbar button does, with its key, for the label that comes up over it.
    pub fn tip(self) -> Option<&'static str> {
        Some(match self {
            Cmd::Open => "Open  ·  Ctrl+O",
            Cmd::OpenInView => "Open in its app  ·  Enter",
            Cmd::Reveal => "Show in folder  ·  Ctrl+E",
            Cmd::Info => "Information  ·  I",
            Cmd::Delete => "Delete  ·  Del",
            Cmd::Edit => "Edit  ·  E",
            Cmd::Fullscreen => "Full screen  ·  F11",
            Cmd::Grid => "All files as a grid  ·  G",
            Cmd::Menu => "More",
            Cmd::RotateCw => "Rotate right  ·  R",
            Cmd::RotateCcw => "Rotate left  ·  Shift+R",
            Cmd::ZoomIn => "Zoom in  ·  +",
            Cmd::ZoomOut => "Zoom out  ·  −",
            Cmd::Text(act) => match act {
                Act::Undo => "Undo  ·  Ctrl+Z",
                Act::Redo => "Redo  ·  Ctrl+Y",
                Act::Find => "Find and replace  ·  Ctrl+F, Ctrl+H",
                Act::Next => "Next  ·  F3",
                Act::Previous => "Previous  ·  Shift+F3",
                Act::Case => "Match capitals",
                Act::Line => "Go to line  ·  Ctrl+G",
                Act::Wrap => "Wrap long lines",
                Act::Save => "Save  ·  Ctrl+S",
                Act::Done => "Back to reading",
                _ => return None,
            },
            Cmd::ModelView(None) => "Next view: front, right, top, left, home  ·  V",
            Cmd::ModelUp(None) => "Up axis: Z, Y, X  ·  U",
            Cmd::ModelShading(None) => "Shading: solid, edges, wireframe  ·  W",
            Cmd::ModelOrtho => "Orthographic or perspective  ·  P",
            Cmd::ModelSpin => "Turntable  ·  Space",
            Cmd::ModelMeasure => "Measure between two points  ·  M",
            _ => return None,
        })
    }

    /// Whether it can be done while a photo is being edited: the editor's own, and the window's.
    /// Anything that would move to another file, or change this one, waits.
    pub fn while_editing(self) -> bool {
        matches!(
            self,
            Cmd::EditSave | Cmd::EditSaveCopy | Cmd::EditCancel | Cmd::EditReset | Cmd::EditAspect(_) | Cmd::EditTurn(_) | Cmd::TrimSound | Cmd::TrimMark(_) | Cmd::TrimSplit | Cmd::TrimDelete | Cmd::TrimPartSound | Cmd::PlayPause | Cmd::StepFrame(_) | Cmd::Mute | Cmd::Fullscreen | Cmd::Minimize | Cmd::Maximize | Cmd::Close | Cmd::Menu | Cmd::About | Cmd::CopyPath | Cmd::Reveal | Cmd::Properties
        )
    }
}
