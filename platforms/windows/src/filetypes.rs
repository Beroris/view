//! The file types View tells Windows about.
//!
//! Every type View can show is registered, so View is in "Open with" and in Settings > Apps >
//! Default apps for it, with an icon of its own for when it's the app a type opens with. Windows
//! doesn't let an app make itself the default when someone has picked another, and View doesn't
//! try. But a type that nothing on the machine opens (an STL with no 3D app, or one whose app
//! was uninstalled) is taken: double-clicking it opens View, and Explorer shows View's icon
//! instead of a blank page. When an app for it turns up later, the type goes back to it.
//!
//! `view.exe --register` does it all, run by the installer, and `--unregister` undoes it.
//! Whenever View or Space preview starts, the types it took are looked at again, quietly.

use crate::util::Wide;
use view_core::formats::Format;
use view_core::kind::{self, DocKind, TextKind};
use view_core::settings::FileIcons;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::*;
use windows::core::PCWSTR;

/// The icons in the exe, in the order of the resources in app.rc and of KINDS in
/// scripts/gen_file_icons.mjs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FileIcon {
    Picture,
    Video,
    Audio,
    Model,
    Pdf,
    Text,
    Code,
    Word,
    Sheet,
    Slides,
    Archive,
    Font,
}

impl FileIcon {
    /// The icon's resource ID: light pages from 10, dark ones from 30.
    fn resource(self, style: FileIcons) -> u32 {
        self as u32 + if dark(style) { 30 } else { 10 }
    }
}

/// One file type: its ProgID, the name Explorer's Type column shows, its icon (none for icons
/// and cursors, which show themselves) and its extensions.
struct FileType {
    progid: String,
    name: &'static str,
    icon: Option<FileIcon>,
    extensions: Vec<&'static str>,
}

/// Types View registers but never takes, even when nothing else opens them: things Windows
/// runs or reads as settings, and extensions shared by two kinds of file.
const NEVER_TAKEN: &[&str] = &["bat", "cmd", "ps1", "psm1", "psd1", "vbs", "js", "reg", "url", "inf", "ts", "mts", "sln", "csproj", "vbproj", "fsproj", "vcxproj", "manifest", "lock", "desktop"];

const KEY_CLASSES: &str = "Software\\Classes";
const KEY_APP: &str = "Software\\Classes\\Applications\\view.exe";
const KEY_ASSOCIATIONS: &str = "Software\\View\\Capabilities\\FileAssociations";
/// The extensions View took, each with the default it had before (usually none), to put back.
const KEY_TAKEN: &str = "Software\\View\\Taken";
const KEY_FILE_EXTS: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\FileExts";

fn types() -> Vec<FileType> {
    let mut out = Vec::new();
    let mut add = |progid: &str, name, icon, extensions: Vec<&'static str>| out.push(FileType { progid: format!("View.{progid}"), name, icon, extensions });
    for f in Format::ALL {
        let (id, name) = match f {
            Format::Jpeg => ("JPEG", "JPEG image"),
            Format::Png => ("PNG", "PNG image"),
            Format::Gif => ("GIF", "GIF image"),
            Format::WebP => ("WebP", "WebP image"),
            Format::Bmp => ("BMP", "Bitmap image"),
            Format::Tiff => ("TIFF", "TIFF image"),
            Format::Ico => ("ICO", "Icon"),
            Format::Avif => ("AVIF", "AVIF image"),
            Format::Heif => ("HEIF", "HEIF image"),
            Format::JpegXl => ("JXL", "JPEG XL image"),
            Format::JpegXr => ("JXR", "JPEG XR image"),
            Format::Dds => ("DDS", "DirectDraw surface"),
            Format::Raw => ("RAW", "Camera RAW image"),
        };
        add(id, name, (f != Format::Ico).then_some(FileIcon::Picture), f.extensions().to_vec());
    }
    add("Video", "Video", Some(FileIcon::Video), kind::VIDEO_EXTENSIONS.to_vec());
    add("Audio", "Audio", Some(FileIcon::Audio), kind::AUDIO_EXTENSIONS.to_vec());
    add("Model", "3D model", Some(FileIcon::Model), kind::MODEL_EXTENSIONS.to_vec());
    add("PDF", "PDF document", Some(FileIcon::Pdf), vec!["pdf"]);
    let text = |want: fn(TextKind) -> bool| kind::TEXT_TYPES.iter().filter(|(k, _)| want(*k)).flat_map(|(_, e)| e.iter().copied()).collect::<Vec<_>>();
    add("Text", "Text document", Some(FileIcon::Text), text(|k| k == TextKind::Plain));
    add("Markdown", "Markdown document", Some(FileIcon::Text), text(|k| k == TextKind::Markdown));
    add("JSON", "JSON file", Some(FileIcon::Code), text(|k| k == TextKind::Json));
    add("Table", "Table of values", Some(FileIcon::Sheet), text(|k| matches!(k, TextKind::Table(_))));
    add("Code", "Source code", Some(FileIcon::Code), text(|k| matches!(k, TextKind::Code(_))));
    for &(d, exts) in kind::DOC_TYPES {
        let (id, name, icon) = match d {
            DocKind::Word => ("Word", "Word document", FileIcon::Word),
            DocKind::Sheet => ("Sheet", "Excel workbook", FileIcon::Sheet),
            DocKind::Slides => ("Slides", "PowerPoint presentation", FileIcon::Slides),
            DocKind::Archive => ("Zip", "Compressed archive", FileIcon::Archive),
        };
        add(id, name, Some(icon), exts.to_vec());
    }
    add("Font", "Font file", Some(FileIcon::Font), kind::FONT_EXTENSIONS.to_vec());
    out
}

/// The exe Windows has been told to open View's files with, or none if View isn't registered
/// (a portable copy, or one run from where it was built).
fn registered_exe() -> Option<String> {
    let command = read(HKEY_CURRENT_USER, &format!("{KEY_APP}\\shell\\open\\command"), "")?;
    let exe = command.strip_prefix('"')?.split('"').next()?.to_string();
    Some(exe)
}

/// Whether this exe is the one registered: only that copy keeps the registration up to date.
fn is_registered_copy() -> bool {
    let (Some(registered), Ok(me)) = (registered_exe(), std::env::current_exe()) else { return false };
    std::path::Path::new(&registered).eq(&me) || registered.eq_ignore_ascii_case(&me.to_string_lossy())
}

/// Register every type, with icons in this style, and take those nothing else opens.
pub fn register(style: FileIcons) {
    let Ok(exe) = std::env::current_exe() else { return };
    let exe = exe.to_string_lossy().to_string();
    let open = format!("\"{exe}\" \"%1\"");
    set(HKEY_CURRENT_USER, KEY_APP, "FriendlyAppName", "View");
    set(HKEY_CURRENT_USER, &format!("{KEY_APP}\\DefaultIcon"), "", &format!("\"{exe}\",0"));
    set(HKEY_CURRENT_USER, &format!("{KEY_APP}\\shell\\open\\command"), "", &open);
    for t in types() {
        let key = format!("{KEY_CLASSES}\\{}", t.progid);
        set(HKEY_CURRENT_USER, &key, "", t.name);
        set(HKEY_CURRENT_USER, &format!("{key}\\DefaultIcon"), "", &icon_value(&exe, t.icon, style));
        set(HKEY_CURRENT_USER, &format!("{key}\\shell\\open\\command"), "", &open);
        for e in &t.extensions {
            set(HKEY_CURRENT_USER, &format!("{KEY_CLASSES}\\.{e}\\OpenWithProgids"), &t.progid, "");
            set(HKEY_CURRENT_USER, KEY_ASSOCIATIONS, &format!(".{e}"), &t.progid);
            set(HKEY_CURRENT_USER, &format!("{KEY_APP}\\SupportedTypes"), &format!(".{e}"), "");
        }
    }
    take_and_give_back();
    changed();
}

/// Undo everything `register` did, giving back the types View took, and folders if this copy
/// opens them.
pub fn unregister() {
    if folders_ours() {
        take_folders(false);
    }
    for (e, before) in values(HKEY_CURRENT_USER, KEY_TAKEN) {
        give_back(&e, &before);
    }
    delete_tree(HKEY_CURRENT_USER, KEY_TAKEN);
    for t in types() {
        delete_tree(HKEY_CURRENT_USER, &format!("{KEY_CLASSES}\\{}", t.progid));
        for e in &t.extensions {
            let key = format!("{KEY_CLASSES}\\.{e}\\OpenWithProgids");
            delete_value(HKEY_CURRENT_USER, &key, &t.progid);
        }
    }
    delete_tree(HKEY_CURRENT_USER, KEY_ASSOCIATIONS);
    delete_tree(HKEY_CURRENT_USER, &format!("{KEY_APP}\\SupportedTypes"));
    changed();
}

/// Show View's file icons in this style. Only the installed copy does it.
pub fn set_icons(style: FileIcons) {
    let Some(exe) = registered_exe() else { return };
    if !is_registered_copy() {
        return;
    }
    for t in types() {
        let key = format!("{KEY_CLASSES}\\{}\\DefaultIcon", t.progid);
        let want = icon_value(&exe, t.icon, style);
        if read(HKEY_CURRENT_USER, &key, "").as_deref() != Some(want.as_str()) {
            set(HKEY_CURRENT_USER, &key, "", &want);
        }
    }
    changed();
}

/// Look again at the types nothing else opens, off the calling thread: take any newly free,
/// and give back any an app has turned up for. Also puts the icons in the chosen style, in
/// case an older installer wrote them.
pub fn refresh_soon(style: FileIcons) {
    if crate::util::is_portable() {
        return;
    }
    let _ = std::thread::Builder::new().name("file types".into()).spawn(move || {
        if !is_registered_copy() {
            return;
        }
        if take_and_give_back() {
            changed();
        }
        set_icons(style);
    });
}

/// Whether icons in this style are the dark ones. "Match Windows" follows Windows' light or
/// dark mode for apps, as it is now.
pub fn dark(style: FileIcons) -> bool {
    match style {
        FileIcons::Dark => true,
        FileIcons::Light => false,
        FileIcons::System => crate::theme::system_is_dark(),
    }
}

fn icon_value(exe: &str, icon: Option<FileIcon>, style: FileIcons) -> String {
    match icon {
        Some(i) => format!("\"{exe}\",-{}", i.resource(style)),
        None => "%1".to_string(),
    }
}

/// Take what's free and give back what isn't. Whether anything changed.
fn take_and_give_back() -> bool {
    let mut changed = false;
    let taken: Vec<(String, String)> = values(HKEY_CURRENT_USER, KEY_TAKEN);
    for (e, before) in &taken {
        if others_open(e) {
            give_back(e, before);
            delete_value(HKEY_CURRENT_USER, KEY_TAKEN, e);
            changed = true;
        }
    }
    for t in types() {
        for e in &t.extensions {
            if NEVER_TAKEN.contains(e) || taken.iter().any(|(x, _)| x == e) || others_open(e) {
                continue;
            }
            changed |= take(e, &t.progid);
        }
    }
    changed
}

/// Make View what this extension opens with. A choice saved for an app that's gone is cleared,
/// as it would otherwise still win.
fn take(e: &str, progid: &str) -> bool {
    let key = format!("{KEY_CLASSES}\\.{e}");
    let before = read(HKEY_CURRENT_USER, &key, "").unwrap_or_default();
    for choice in ["UserChoice", "UserChoiceLatest"] {
        let k = format!("{KEY_FILE_EXTS}\\.{e}\\{choice}");
        if read(HKEY_CURRENT_USER, &k, "ProgId").is_some() {
            delete_tree(HKEY_CURRENT_USER, &k);
            if read(HKEY_CURRENT_USER, &k, "ProgId").is_some() {
                return false; // Windows wouldn't let it go: leave the type alone
            }
        }
    }
    set(HKEY_CURRENT_USER, &key, "", progid);
    set(HKEY_CURRENT_USER, KEY_TAKEN, e, &before);
    true
}

fn give_back(e: &str, before: &str) {
    let key = format!("{KEY_CLASSES}\\.{e}");
    if read(HKEY_CURRENT_USER, &key, "").is_some_and(|p| is_ours(&p)) {
        if before.is_empty() {
            delete_value(HKEY_CURRENT_USER, &key, "");
        } else {
            set(HKEY_CURRENT_USER, &key, "", before);
        }
    }
}

fn is_ours(progid: &str) -> bool {
    progid.len() > 5 && progid[..5].eq_ignore_ascii_case("View.")
}

/// Whether another app, still installed, opens this extension or says it can.
fn others_open(e: &str) -> bool {
    let alive = |p: &str| !p.is_empty() && !is_ours(p) && class_exists(p);
    for choice in ["UserChoice", "UserChoiceLatest"] {
        if read(HKEY_CURRENT_USER, &format!("{KEY_FILE_EXTS}\\.{e}\\{choice}"), "ProgId").is_some_and(|p| alive(&p)) {
            return true;
        }
    }
    let key = format!("{KEY_CLASSES}\\.{e}");
    for root in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        if read(root, &key, "").is_some_and(|p| alive(&p)) {
            return true;
        }
        if values(root, &format!("{key}\\OpenWithProgids")).iter().any(|(p, _)| alive(p)) {
            return true;
        }
        if exists(root, &format!("{key}\\shell")) {
            return true;
        }
    }
    false
}

/// Whether a ProgID, an app's (AppX…) or an exe's (Applications\…), is still there.
fn class_exists(progid: &str) -> bool {
    exists(HKEY_CLASSES_ROOT, progid)
}

// ---- Folders ----

/// Where Windows keeps what opens a folder, and what "explores" one, for this user. Other
/// programs keep entries of their own beside these, so nothing above them is ever removed.
const FOLDER_VERBS: [&str; 2] = ["Software\\Classes\\Folder\\shell\\open", "Software\\Classes\\Folder\\shell\\explore"];

fn folder_command() -> Option<String> {
    Some(format!("\"{}\" --folder \"%1\"", std::env::current_exe().ok()?.to_string_lossy()))
}

/// Whether folders opened anywhere in Windows come to this copy of View.
pub fn folders_ours() -> bool {
    let set = read(HKEY_CURRENT_USER, &format!("{}\\command", FOLDER_VERBS[0]), "");
    matches!((folder_command(), set), (Some(ours), Some(set)) if ours.eq_ignore_ascii_case(&set))
}

/// Have folders open in this View rather than File Explorer, or give them back. Only this
/// user's own entries are written: taking them away again leaves Windows' as they were. The
/// empty `DelegateExecute` is what stops Windows using its own handler, which it would
/// otherwise still find beside the command.
pub fn take_folders(on: bool) {
    let Some(command) = folder_command() else { return };
    for verb in FOLDER_VERBS {
        let key = format!("{verb}\\command");
        if on {
            set(HKEY_CURRENT_USER, &key, "", &command);
            set(HKEY_CURRENT_USER, &key, "DelegateExecute", "");
        } else {
            delete_tree(HKEY_CURRENT_USER, &key);
            // The verb's own key too, if nothing else is in it.
            if values(HKEY_CURRENT_USER, verb).is_empty() {
                unsafe {
                    let _ = RegDeleteKeyW(HKEY_CURRENT_USER, Wide::new(verb).pcwstr());
                }
            }
        }
    }
    changed();
}

/// The folder Windows asked for, from how it arrived on the command line. A drive arrives as
/// `"C:\"`, whose last two characters read as a quotation mark that's part of the name.
pub fn folder_asked(arg: &str) -> std::path::PathBuf {
    let arg = arg.trim();
    match arg.strip_suffix('"') {
        Some(drive) => std::path::PathBuf::from(format!("{drive}\\")),
        None => std::path::PathBuf::from(arg),
    }
}

/// Something Windows calls a folder that View doesn't show: File Explorer opens it. Started
/// by name, it opens what it's given itself rather than asking what opens folders, which
/// would come straight back here. In case that's ever not so, the same thing isn't handed
/// over twice within a couple of seconds.
pub fn hand_to_explorer(what: &str) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let mark = std::env::temp_dir().join("view-folder-handed.txt");
    if let Ok(last) = std::fs::read_to_string(&mark) {
        if let Some((at, was)) = last.split_once('\n') {
            if was == what && now.saturating_sub(at.parse().unwrap_or(0)) < 2 {
                return;
            }
        }
    }
    let _ = std::fs::write(&mark, format!("{now}\n{what}"));
    let root = std::env::var_os("SystemRoot").map(std::path::PathBuf::from).unwrap_or_else(|| "C:\\Windows".into());
    let mut explorer = std::process::Command::new(root.join("explorer.exe"));
    if !what.trim().is_empty() {
        explorer.arg(what);
    }
    let _ = explorer.spawn();
}

/// Tell Explorer the types changed, so it draws its icons again.
fn changed() {
    use windows::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
}

// ---- The registry ----

fn open(root: HKEY, key: &str, access: REG_SAM_FLAGS) -> Option<HKEY> {
    let k = Wide::new(key);
    let mut h = HKEY::default();
    (unsafe { RegOpenKeyExW(root, k.pcwstr(), None, access, &mut h) } == ERROR_SUCCESS).then_some(h)
}

fn exists(root: HKEY, key: &str) -> bool {
    open(root, key, KEY_READ).map(|h| unsafe { RegCloseKey(h) }).is_some()
}

fn name(value: &str) -> Option<Wide> {
    (!value.is_empty()).then(|| Wide::new(value))
}

fn read(root: HKEY, key: &str, value: &str) -> Option<String> {
    let k = Wide::new(key);
    let v = name(value);
    let v = v.as_ref().map_or(PCWSTR::null(), |v| v.pcwstr());
    let mut size = 0u32;
    if unsafe { RegGetValueW(root, k.pcwstr(), v, RRF_RT_REG_SZ, None, None, Some(&mut size)) } != ERROR_SUCCESS {
        return None;
    }
    let mut buf = vec![0u16; size as usize / 2 + 1];
    let mut size = (buf.len() * 2) as u32;
    if unsafe { RegGetValueW(root, k.pcwstr(), v, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut size)) } != ERROR_SUCCESS {
        return None;
    }
    Some(crate::util::from_wide(&buf))
}

fn set(root: HKEY, key: &str, value: &str, data: &str) {
    let k = Wide::new(key);
    let v = name(value);
    let d = Wide::new(data);
    let bytes = unsafe { std::slice::from_raw_parts(d.0.as_ptr() as *const u8, d.0.len() * 2) };
    let mut h = HKEY::default();
    unsafe {
        if RegCreateKeyExW(root, k.pcwstr(), None, None, REG_OPTION_NON_VOLATILE, KEY_SET_VALUE, None, &mut h, None) != ERROR_SUCCESS {
            return;
        }
        let _ = RegSetValueExW(h, v.as_ref().map_or(PCWSTR::null(), |v| v.pcwstr()), None, REG_SZ, Some(bytes));
        let _ = RegCloseKey(h);
    }
}

fn delete_value(root: HKEY, key: &str, value: &str) {
    let k = Wide::new(key);
    let v = name(value);
    unsafe {
        let _ = RegDeleteKeyValueW(root, k.pcwstr(), v.as_ref().map_or(PCWSTR::null(), |v| v.pcwstr()));
    }
}

fn delete_tree(root: HKEY, key: &str) {
    let k = Wide::new(key);
    unsafe {
        let _ = RegDeleteTreeW(root, k.pcwstr());
        let _ = RegDeleteKeyW(root, k.pcwstr());
    }
}

/// A key's values, by name, with their text (empty for values that aren't text).
fn values(root: HKEY, key: &str) -> Vec<(String, String)> {
    let Some(h) = open(root, key, KEY_READ) else { return Vec::new() };
    let mut out = Vec::new();
    for i in 0.. {
        let mut name = [0u16; 512];
        let mut len = name.len() as u32;
        let mut data = [0u16; 512];
        let mut size = (data.len() * 2) as u32;
        let mut kind = 0u32;
        let r = unsafe { RegEnumValueW(h, i, Some(windows::core::PWSTR(name.as_mut_ptr())), &mut len, None, Some(&mut kind as *mut u32), Some(data.as_mut_ptr() as *mut u8), Some(&mut size)) };
        if r != ERROR_SUCCESS {
            break;
        }
        let text = if kind == REG_SZ.0 { crate::util::from_wide(&data[..(size as usize / 2).min(data.len())]) } else { String::new() };
        out.push((String::from_utf16_lossy(&name[..len as usize]), text));
    }
    unsafe {
        let _ = RegCloseKey(h);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_arrives_as_windows_wrote_it() {
        assert_eq!(folder_asked("C:\\Users\\Someone\\Downloads"), std::path::PathBuf::from("C:\\Users\\Someone\\Downloads"));
        // `"C:\"` on a command line: the backslash and quotation mark read as a quotation mark.
        assert_eq!(folder_asked("C:\""), std::path::PathBuf::from("C:\\"));
        assert_eq!(folder_asked(" ::{20D04FE0-3AEA-1069-A2D8-08002B30309D} "), std::path::PathBuf::from("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"));
    }

    #[test]
    fn every_extension_once() {
        let mut seen = std::collections::HashSet::new();
        for t in types() {
            for e in t.extensions {
                assert!(seen.insert(e), "{e} is in two types");
            }
        }
        assert!(seen.contains("stl") && seen.contains("3mf") && seen.contains("jpg") && seen.contains("rs"));
        assert!(["gltf", "glb", "fbx", "ply", "dae", "wrl", "x3d"].iter().all(|e| seen.contains(e)));
    }
}
