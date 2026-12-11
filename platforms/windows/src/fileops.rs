//! What the file browser asks of Windows: the user's folders and drives, the icon and name of a
//! kind of file, and copying, moving, deleting and dragging files. Copies, moves and deletes go
//! through the shell, so they show Windows' own progress and questions, land in the Recycle Bin,
//! and can be undone from File Explorer.

use crate::util::{Wide, from_wide, wide_path};
use std::path::{Path, PathBuf};
use view_core::picture::Bitmap;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, ICONINFO, PostMessageW};
use windows::core::{GUID, PCWSTR};

/// A folder in the sidebar.
pub struct Place {
    pub name: &'static str,
    pub path: PathBuf,
    /// Its picture, in Windows' symbol font.
    pub glyph: char,
}

fn known(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let path = p.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(p.0 as *const _));
        path.filter(|p| !p.as_os_str().is_empty())
    }
}

/// The user's own folders, wherever they've been moved to (OneDrive, another drive).
pub fn places() -> Vec<Place> {
    [
        ("Home", &FOLDERID_Profile, '\u{E80F}'),
        ("Desktop", &FOLDERID_Desktop, '\u{E7F4}'),
        ("Downloads", &FOLDERID_Downloads, '\u{E896}'),
        ("Documents", &FOLDERID_Documents, '\u{E8A5}'),
        ("Pictures", &FOLDERID_Pictures, '\u{E8B9}'),
        ("Music", &FOLDERID_Music, '\u{E8D6}'),
        ("Videos", &FOLDERID_Videos, '\u{E714}'),
    ]
    .into_iter()
    .filter_map(|(name, id, glyph)| Some(Place { name, path: known(id)?, glyph }))
    .collect()
}

/// Where the browser starts when it isn't told: the user's own folder.
pub fn home() -> PathBuf {
    known(&FOLDERID_Profile).or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from)).unwrap_or_else(|| PathBuf::from("C:\\"))
}

#[derive(Clone, Debug, PartialEq)]
pub struct Drive {
    pub root: PathBuf,
    /// "Local Disk (C:)".
    pub label: String,
    pub total: u64,
    pub free: u64,
    pub removable: bool,
    /// A folder shared by another computer, given a letter here.
    pub network: bool,
}

/// Every drive with something in it. Call off the window's thread: a network drive that's gone
/// can take seconds to say so.
pub fn drives() -> Vec<Drive> {
    let mask = unsafe { GetLogicalDrives() };
    let mut out = Vec::new();
    for i in 0..26u32 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let letter = (b'A' + i as u8) as char;
        let root = format!("{letter}:\\");
        let w = Wide::new(&root);
        let kind = unsafe { GetDriveTypeW(w.pcwstr()) };
        // 2 removable, 3 fixed, 4 network, 5 disc, 6 RAM disk.
        let (mut total, mut free) = (0u64, 0u64);
        let has_space = unsafe { GetDiskFreeSpaceExW(w.pcwstr(), None, Some(&mut total), Some(&mut free)) }.is_ok();
        if !has_space && kind != 3 {
            continue; // an empty card reader or disc drive
        }
        let mut name = [0u16; 261];
        let _ = unsafe { GetVolumeInformationW(w.pcwstr(), Some(&mut name), None, None, None, None) };
        let name = from_wide(&name);
        // A network drive is known by what it's a share of, not by that disk's own label.
        let share = (kind == 4).then(|| connection(letter)).flatten().and_then(|remote| remote.rsplit('\\').next().map(str::to_string)).filter(|s| !s.is_empty());
        let name = match (share, name.is_empty(), kind) {
            (Some(share), _, _) => share,
            (None, false, _) => name,
            (None, true, 2) => "USB Drive".into(),
            (None, true, 4) => "Network Drive".into(),
            (None, true, 5) => "Disc".into(),
            (None, true, _) => "Local Disk".into(),
        };
        out.push(Drive { root: PathBuf::from(&root), label: format!("{name} ({letter}:)"), total, free, removable: kind == 2, network: kind == 4 });
    }
    out
}

// ---- The network ----
//
// Two places that aren't folders: "Network", which lists computers, and a computer (`\\name`),
// which lists the folders it shares. Below that, `\\name\share` is a folder like any other.

/// The path that stands for "Network".
pub const NETWORK: &str = "\\\\";

#[derive(Clone, Debug, PartialEq)]
pub enum Net {
    /// The list of computers.
    Root,
    /// One computer, by name: the list of what it shares.
    Server(String),
}

/// Which of the network's own places a path is, if either.
pub fn net(dir: &Path) -> Option<Net> {
    let s = dir.to_string_lossy();
    let rest = s.strip_prefix("\\\\")?.trim_end_matches('\\');
    if rest.is_empty() {
        Some(Net::Root)
    } else if !rest.contains('\\') && !rest.starts_with(['?', '.']) {
        Some(Net::Server(rest.to_string()))
    } else {
        None
    }
}

/// The folder above this one. Unlike `Path::parent`, a share leads up to its computer, and a
/// computer to the network.
pub fn parent(dir: &Path) -> Option<PathBuf> {
    match net(dir) {
        Some(Net::Root) => None,
        Some(Net::Server(_)) => Some(PathBuf::from(NETWORK)),
        None => dir.parent().map(Path::to_path_buf).or_else(|| {
            let s = dir.to_string_lossy();
            let server = s.strip_prefix("\\\\")?.split('\\').next()?;
            (!server.is_empty() && !server.starts_with(['?', '.'])).then(|| PathBuf::from(format!("\\\\{server}")))
        }),
    }
}

#[repr(C)]
struct NetResource {
    scope: u32,
    kind: u32,
    display: u32,
    usage: u32,
    local: *mut u16,
    remote: *mut u16,
    comment: *mut u16,
    provider: *mut u16,
}

#[link(name = "mpr")]
unsafe extern "system" {
    fn WNetOpenEnumW(scope: u32, kind: u32, usage: u32, resource: *const NetResource, handle: *mut isize) -> u32;
    fn WNetEnumResourceW(handle: isize, count: *mut u32, buffer: *mut core::ffi::c_void, size: *mut u32) -> u32;
    fn WNetCloseEnum(handle: isize) -> u32;
    fn WNetGetConnectionW(local: *const u16, remote: *mut u16, length: *mut u32) -> u32;
}

const RESOURCE_CONNECTED: u32 = 1;
const RESOURCE_GLOBALNET: u32 = 2;
const RESOURCE_REMEMBERED: u32 = 3;
const RESOURCE_CONTEXT: u32 = 5;
const RESOURCETYPE_ANY: u32 = 0;
const RESOURCETYPE_DISK: u32 = 1;
const RESOURCEDISPLAYTYPE_SERVER: u32 = 2;
const RESOURCEUSAGE_CONTAINER: u32 = 2;

/// What a drive letter is a share of: `\\name\share`.
fn connection(letter: char) -> Option<String> {
    let local = Wide::new(&format!("{letter}:"));
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    (unsafe { WNetGetConnectionW(local.0.as_ptr(), buf.as_mut_ptr(), &mut len) } == 0).then(|| from_wide(&buf))
}

/// Walk one level of the network. `each` is given every entry, and says whether to look
/// inside it. Returns Windows' error code if the level couldn't be opened.
fn enumerate(scope: u32, kind: u32, inside: *const NetResource, depth: u32, each: &mut dyn FnMut(&NetResource, &str) -> bool) -> u32 {
    let mut handle = 0isize;
    let opened = unsafe { WNetOpenEnumW(scope, kind, 0, inside, &mut handle) };
    if opened != 0 {
        return opened;
    }
    // Windows writes the entries at the front and their strings at the back of this.
    let mut buffer = vec![0u64; 4096];
    loop {
        let (mut count, mut size) = (u32::MAX, (buffer.len() * 8) as u32);
        if unsafe { WNetEnumResourceW(handle, &mut count, buffer.as_mut_ptr().cast(), &mut size) } != 0 {
            break;
        }
        let entries = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<NetResource>(), count as usize) };
        for e in entries {
            let remote = if e.remote.is_null() { String::new() } else { unsafe { windows::core::PCWSTR(e.remote).to_string() }.unwrap_or_default() };
            if each(e, &remote) && e.usage & RESOURCEUSAGE_CONTAINER != 0 && depth > 0 {
                enumerate(scope, kind, e, depth - 1, each);
            }
        }
    }
    unsafe { WNetCloseEnum(handle) };
    0
}

/// The computers Windows knows of: the ones this PC has drives or remembered connections to,
/// and with `search`, the ones it can see on the network, which can take many seconds to find.
/// Names without their `\\`.
pub fn computers(search: bool) -> Vec<String> {
    let mut found: std::collections::BTreeMap<String, String> = Default::default();
    let mut add = |remote: &str| {
        if let Some(name) = remote.strip_prefix("\\\\").and_then(|r| r.split('\\').next()).filter(|n| !n.is_empty()) {
            found.entry(name.to_lowercase()).or_insert_with(|| name.to_string());
        }
    };
    for scope in [RESOURCE_CONNECTED, RESOURCE_REMEMBERED] {
        enumerate(scope, RESOURCETYPE_DISK, std::ptr::null(), 0, &mut |_, remote| {
            add(remote);
            false
        });
    }
    for scope in [RESOURCE_CONTEXT, RESOURCE_GLOBALNET].into_iter().filter(|_| search) {
        // Networks hold workgroups, which hold computers: two levels down and no further.
        enumerate(scope, RESOURCETYPE_ANY, std::ptr::null(), 2, &mut |e, remote| {
            if e.display == RESOURCEDISPLAYTYPE_SERVER {
                add(remote);
                return false;
            }
            true
        });
    }
    found.into_values().collect()
}

/// The folders a computer shares, by name.
pub fn shares(server: &str) -> Result<Vec<String>, String> {
    let mut remote = Wide::new(&format!("\\\\{server}"));
    let resource = NetResource { scope: RESOURCE_GLOBALNET, kind: RESOURCETYPE_DISK, display: RESOURCEDISPLAYTYPE_SERVER, usage: RESOURCEUSAGE_CONTAINER, local: std::ptr::null_mut(), remote: remote.0.as_mut_ptr(), comment: std::ptr::null_mut(), provider: std::ptr::null_mut() };
    let mut out = Vec::new();
    let error = enumerate(RESOURCE_GLOBALNET, RESOURCETYPE_DISK, &resource, 0, &mut |_, remote| {
        if let Some(name) = remote.rsplit('\\').next().filter(|n| !n.is_empty()) {
            out.push(name.to_string());
        }
        false
    });
    match error {
        0 => Ok(out),
        5 | 86 | 1326 | 1219 => Err(format!("{server} wants a sign-in first. Open it in File Explorer once to sign in, then come back.")),
        _ => Err(format!("Windows can't find {server} on the network.")),
    }
}

/// An icon handle's pixels, as premultiplied BGRA. The handle is destroyed.
fn icon_pixels(icon: windows::Win32::UI::WindowsAndMessaging::HICON) -> Option<Bitmap> {
    use windows::Win32::Graphics::Gdi::DeleteObject;
    unsafe {
        let mut info = ICONINFO::default();
        let got = GetIconInfo(icon, &mut info).is_ok();
        let mut pixels = if got && !info.hbmColor.is_invalid() { crate::shell::hbitmap_pixels(info.hbmColor) } else { None };
        if got {
            let _ = DeleteObject(info.hbmColor.into());
            let _ = DeleteObject(info.hbmMask.into());
        }
        let _ = DestroyIcon(icon);
        // Icons keep straight alpha; everything drawn here is premultiplied.
        if let Some(b) = &mut pixels {
            for px in b.data.chunks_exact_mut(4) {
                let a = px[3] as u32;
                if a < 255 {
                    px[0] = ((px[0] as u32 * a + 127) / 255) as u8;
                    px[1] = ((px[1] as u32 * a + 127) / 255) as u8;
                    px[2] = ((px[2] as u32 * a + 127) / 255) as u8;
                }
            }
        }
        pixels
    }
}

/// The kinds of thing that aren't files or folders: a computer on the network, and a folder it
/// shares. Their names stand where a file's extension would.
pub const KIND_FOLDER: &str = "<folder>";
pub const KIND_SERVER: &str = "<server>";
pub const KIND_SHARE: &str = "<share>";

/// A made-up name for Windows to judge a kind by. Nothing on disk is looked at: the extension
/// alone decides. `kind` is an extension without its dot (empty for files that have none), or
/// one of the `KIND_` names.
fn kind_sample(kind: &str) -> (Wide, FILE_FLAGS_AND_ATTRIBUTES) {
    match kind {
        KIND_FOLDER => (Wide::new("folder"), FILE_ATTRIBUTE_DIRECTORY),
        "" => (Wide::new("file"), FILE_ATTRIBUTE_NORMAL),
        ext => (Wide::new(&format!("file.{ext}")), FILE_ATTRIBUTE_NORMAL),
    }
}

/// What Windows calls files of this kind ("PNG File"). Quick enough to ask while drawing.
pub fn kind_name(kind: &str) -> String {
    match kind {
        KIND_SERVER => return "Computer".into(),
        KIND_SHARE => return "Shared folder".into(),
        _ => {}
    }
    let (name, attrs) = kind_sample(kind);
    let mut info = SHFILEINFOW::default();
    let ok = unsafe { SHGetFileInfoW(name.pcwstr(), attrs, Some(&mut info), size_of::<SHFILEINFOW>() as u32, SHGFI_USEFILEATTRIBUTES | SHGFI_TYPENAME) };
    if ok == 0 { String::new() } else { from_wide(&info.szTypeName) }
}

/// The icon for files of this kind. Slower than the name, since the picture has to be dug out
/// of whichever app owns the type: call off the window's thread.
pub fn kind_icon(kind: &str) -> Option<Bitmap> {
    let stock = match kind {
        KIND_SERVER => Some(SIID_SERVER),
        KIND_SHARE => Some(SIID_SERVERSHARE),
        _ => None,
    };
    if let Some(id) = stock {
        let mut info = SHSTOCKICONINFO { cbSize: size_of::<SHSTOCKICONINFO>() as u32, ..Default::default() };
        unsafe { SHGetStockIconInfo(id, SHGSI_ICON | SHGSI_LARGEICON, &mut info) }.ok()?;
        return if info.hIcon.is_invalid() { None } else { icon_pixels(info.hIcon) };
    }
    let (name, attrs) = kind_sample(kind);
    let mut info = SHFILEINFOW::default();
    let ok = unsafe { SHGetFileInfoW(name.pcwstr(), attrs, Some(&mut info), size_of::<SHFILEINFOW>() as u32, SHGFI_USEFILEATTRIBUTES | SHGFI_ICON | SHGFI_LARGEICON) };
    if ok == 0 || info.hIcon.is_invalid() { None } else { icon_pixels(info.hIcon) }
}

/// Whether files with this extension each have an icon of their own: apps, shortcuts, icons.
pub fn own_icon(ext: &str) -> bool {
    matches!(ext, "exe" | "lnk" | "ico" | "url" | "scr" | "cur" | "ani" | "appref-ms")
}

/// One file's own icon, read from the file. Slower than [`kind_of`]: call off the window's thread.
pub fn icon_of(path: &Path) -> Option<Bitmap> {
    let p = Wide::path(path);
    let mut info = SHFILEINFOW::default();
    let ok = unsafe { SHGetFileInfoW(p.pcwstr(), FILE_FLAGS_AND_ATTRIBUTES(0), Some(&mut info), size_of::<SHFILEINFOW>() as u32, SHGFI_ICON | SHGFI_LARGEICON) };
    if ok == 0 || info.hIcon.is_invalid() { None } else { icon_pixels(info.hIcon) }
}

/// A list of paths the way the shell takes them: each ended with a NUL, and one more at the end.
fn path_list(paths: &[PathBuf]) -> Vec<u16> {
    let mut out = Vec::new();
    for p in paths {
        out.extend(wide_path(p));
    }
    out.push(0);
    out
}

/// Copy or move files into a folder, on a thread of its own so the window stays live while
/// Windows shows its progress. `done` is posted to the window when it's over, either way.
pub fn transfer(hwnd: HWND, sources: Vec<PathBuf>, into: PathBuf, moving: bool, done: u32) {
    if sources.is_empty() {
        return;
    }
    // Copying a file into the folder it's already in makes "name - Copy", as Explorer does.
    let same_folder = sources.iter().all(|s| s.parent() == Some(into.as_path()));
    if moving && same_folder {
        return;
    }
    let owner = hwnd.0 as isize;
    let _ = std::thread::Builder::new().name("files".into()).spawn(move || {
        let from = path_list(&sources);
        let to = path_list(std::slice::from_ref(&into));
        let mut flags = FOF_ALLOWUNDO;
        if same_folder {
            flags |= FOF_RENAMEONCOLLISION;
        }
        let mut op = SHFILEOPSTRUCTW { hwnd: HWND(owner as *mut _), wFunc: if moving { FO_MOVE } else { FO_COPY }, pFrom: PCWSTR(from.as_ptr()), pTo: PCWSTR(to.as_ptr()), fFlags: flags.0 as u16, ..Default::default() };
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
            SHFileOperationW(&mut op);
            let _ = PostMessageW(Some(HWND(owner as *mut _)), done, WPARAM(0), LPARAM(0));
        }
    });
}

/// Send files to the Recycle Bin, or with `forever` delete them outright (Windows asks first).
pub fn delete(hwnd: HWND, paths: Vec<PathBuf>, forever: bool, done: u32) {
    if paths.is_empty() {
        return;
    }
    let owner = hwnd.0 as isize;
    let _ = std::thread::Builder::new().name("files".into()).spawn(move || {
        let from = path_list(&paths);
        // To the bin without a question, since it can be taken back out; Windows still asks
        // where there's no bin and the files would be gone for good.
        let flags = if forever { FILEOPERATION_FLAGS(0) } else { FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_WANTNUKEWARNING };
        let mut op = SHFILEOPSTRUCTW { hwnd: HWND(owner as *mut _), wFunc: FO_DELETE, pFrom: PCWSTR(from.as_ptr()), fFlags: flags.0 as u16, ..Default::default() };
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
            SHFileOperationW(&mut op);
            let _ = PostMessageW(Some(HWND(owner as *mut _)), done, WPARAM(0), LPARAM(0));
        }
    });
}

/// Drag files out of the window, into a folder or another app. Returns once they're dropped
/// or let go.
pub fn drag(paths: &[PathBuf]) -> bool {
    use windows::Win32::System::Com::IDataObject;
    use windows::Win32::System::Ole::{DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE};
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    unsafe {
        let ids: Vec<*mut ITEMIDLIST> = paths.iter().map(|p| ILCreateFromPathW(Wide::path(p).pcwstr())).filter(|id| !id.is_null()).collect();
        if ids.is_empty() {
            return false;
        }
        let consts: Vec<*const ITEMIDLIST> = ids.iter().map(|&id| id as *const ITEMIDLIST).collect();
        let dropped = (|| {
            let items = SHCreateShellItemArrayFromIDLists(&consts).ok()?;
            let data: IDataObject = items.BindToHandler(None, &BHID_DataObject).ok()?;
            SHDoDragDrop(None, &data, None, DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK).ok()
        })();
        for id in ids {
            ILFree(Some(id));
        }
        dropped.is_some()
    }
}

/// Make "New folder" in `dir`, or "New folder (2)" and so on if that's taken.
pub fn new_folder(dir: &Path) -> std::io::Result<PathBuf> {
    for n in 1..1000 {
        let path = dir.join(if n == 1 { "New folder".to_string() } else { format!("New folder ({n})") });
        match std::fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::ErrorKind::AlreadyExists.into())
}

/// A terminal in this folder: Windows Terminal if it's there, else PowerShell.
pub fn terminal(dir: &Path) {
    use std::os::windows::process::CommandExt;
    if std::process::Command::new("wt.exe").arg("-d").arg(dir).spawn().is_ok() {
        return;
    }
    const CREATE_NEW_CONSOLE: u32 = 0x10;
    let _ = std::process::Command::new("powershell.exe").current_dir(dir).creation_flags(CREATE_NEW_CONSOLE).spawn();
}

/// What was typed in the path box, as a path: `%APPDATA%` and the like filled in, `~` for the
/// user's folder, quotes and stray spaces dropped.
pub fn typed_path(typed: &str) -> PathBuf {
    let t = typed.trim().trim_matches('"').trim();
    let mut out = String::new();
    let mut rest = t;
    while let Some(start) = rest.find('%') {
        let after = &rest[start + 1..];
        match after.find('%').map(|end| (&after[..end], end)) {
            Some((name, end)) if !name.is_empty() && std::env::var(name).is_ok() => {
                out.push_str(&rest[..start]);
                out.push_str(&std::env::var(name).unwrap_or_default());
                rest = &after[end + 1..];
            }
            _ => {
                out.push_str(&rest[..start + 1]);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    if let Some(tail) = out.strip_prefix('~') {
        if tail.is_empty() || tail.starts_with(['\\', '/']) {
            return PathBuf::from(format!("{}{}", home().display(), tail));
        }
    }
    // "c:" alone means the drive's top, not wherever that drive's current folder is.
    if out.len() == 2 && out.ends_with(':') {
        out.push('\\');
    }
    PathBuf::from(out.replace('/', "\\"))
}

/// A size the way Explorer's status bar gives it: "1.4 MB".
pub fn size_text(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
    if bytes < 1024 {
        return format!("{bytes} bytes");
    }
    let mut v = bytes as f64 / 1024.0;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if v >= 100.0 { format!("{v:.0} {}", UNITS[unit]) } else if v >= 10.0 { format!("{v:.1} {}", UNITS[unit]) } else { format!("{v:.2} {}", UNITS[unit]) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_like_explorer() {
        assert_eq!(size_text(0), "0 bytes");
        assert_eq!(size_text(1023), "1023 bytes");
        assert_eq!(size_text(1024), "1.00 KB");
        assert_eq!(size_text(15 * 1024 * 1024 + 512 * 1024), "15.5 MB");
        assert_eq!(size_text(300 * 1024 * 1024 * 1024), "300 GB");
    }

    #[test]
    fn network_places_are_told_apart() {
        assert_eq!(net(Path::new("\\\\")), Some(Net::Root));
        assert_eq!(net(Path::new("\\\\nas")), Some(Net::Server("nas".into())));
        assert_eq!(net(Path::new("\\\\nas\\")), Some(Net::Server("nas".into())));
        assert_eq!(net(Path::new("\\\\nas\\media")), None);
        assert_eq!(net(Path::new("\\\\?\\C:\\")), None);
        assert_eq!(net(Path::new("C:\\Users")), None);
        assert_eq!(parent(Path::new("\\\\nas\\media\\films")), Some(PathBuf::from("\\\\nas\\media\\")));
        assert_eq!(parent(Path::new("\\\\nas\\media\\")), Some(PathBuf::from("\\\\nas")));
        assert_eq!(parent(Path::new("\\\\nas")), Some(PathBuf::from(NETWORK)));
        assert_eq!(parent(Path::new("\\\\")), None);
        assert_eq!(parent(Path::new("C:\\")), None);
    }

    #[test]
    fn typed_paths_are_tidied() {
        assert_eq!(typed_path("  \"C:\\Users\"  "), PathBuf::from("C:\\Users"));
        assert_eq!(typed_path("c:"), PathBuf::from("c:\\"));
        assert_eq!(typed_path("C:/Windows/System32"), PathBuf::from("C:\\Windows\\System32"));
        assert_eq!(typed_path("100% done"), PathBuf::from("100% done"));
        unsafe { std::env::set_var("VIEW_TEST_DIR", "D:\\stuff") };
        assert_eq!(typed_path("%VIEW_TEST_DIR%\\a"), PathBuf::from("D:\\stuff\\a"));
    }
}
