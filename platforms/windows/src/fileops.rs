//! What the file browser asks of Windows: the user's folders and drives, the icon and name of a
//! kind of file, and copying, moving, deleting and dragging files. Moves and deletes go through
//! the shell, so they show Windows' own progress and questions, land in the Recycle Bin, and can
//! be undone from File Explorer. So do the copies that need a question answered; the rest are
//! View's own (see `copying`).

use crate::copying::{End, Progress};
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

/// The user's own folders, wherever they've been moved to (OneDrive, another drive), under
/// Home: the page that gathers them, the drives and what was opened lately.
pub fn places() -> Vec<Place> {
    let folders = [
        ("User", &FOLDERID_Profile, '\u{E77B}'),
        ("Desktop", &FOLDERID_Desktop, '\u{E7F4}'),
        ("Downloads", &FOLDERID_Downloads, '\u{E896}'),
        ("Documents", &FOLDERID_Documents, '\u{E8A5}'),
        ("Pictures", &FOLDERID_Pictures, '\u{E8B9}'),
        ("Music", &FOLDERID_Music, '\u{E8D6}'),
        ("Videos", &FOLDERID_Videos, '\u{E714}'),
    ];
    let mut out = vec![Place { name: "Home", path: PathBuf::from(HOME), glyph: '\u{E80F}' }];
    out.extend(folders.into_iter().filter_map(|(name, id, glyph)| Some(Place { name, path: known(id)?, glyph })));
    out
}

/// The path that stands for Home. It isn't a folder: the browser makes the page up.
pub const HOME: &str = "::home";

pub fn is_home(dir: &Path) -> bool {
    dir.as_os_str() == HOME
}

/// A file opened lately.
pub struct Recent {
    pub path: PathBuf,
    pub size: u64,
    pub modified: Option<std::time::SystemTime>,
}

/// The files opened most lately, newest first: `ours`, the ones opened from the browser with
/// when, and the ones Windows keeps shortcuts to, where it's been left to. Nothing from before
/// `since`. One that's gone is left out; one on another computer is taken on trust, with the
/// size its shortcut remembers if it has one, since asking after it could wait a long time on
/// a computer that's off. COM must be up on the calling thread.
pub fn recent(most: usize, ours: Vec<(PathBuf, std::time::SystemTime)>, since: std::time::SystemTime) -> Vec<Recent> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ};
    use windows::core::Interface;
    // Each with when it was opened, and whether it's a shortcut still to be followed.
    let mut all: Vec<(std::time::SystemTime, PathBuf, bool)> = ours.into_iter().map(|(path, at)| (at, path, false)).collect();
    if let Some(read) = known(&FOLDERID_Recent).and_then(|dir| std::fs::read_dir(dir).ok()) {
        all.extend(read.flatten().filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk"))).filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path(), true))));
    }
    all.retain(|(at, ..)| *at >= since);
    all.sort_by(|a, b| b.0.cmp(&a.0));
    let mut out: Vec<Recent> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    // Many shortcuts are to folders, or to files since deleted: more are looked at than are
    // wanted.
    for (_, path, link) in all.into_iter().take(most * 10) {
        if out.len() >= most {
            break;
        }
        let mut found = WIN32_FIND_DATAW::default();
        let target = if link {
            let mut buf = [0u16; 1024];
            let read = unsafe {
                CoCreateInstance::<_, IShellLinkW>(&ShellLink, None, CLSCTX_INPROC_SERVER).and_then(|made| {
                    made.cast::<IPersistFile>()?.Load(Wide::path(&path).pcwstr(), STGM_READ)?;
                    made.GetPath(&mut buf, &mut found, 0)
                })
            };
            if read.is_err() {
                continue;
            }
            PathBuf::from(from_wide(&buf))
        } else {
            path
        };
        if target.as_os_str().is_empty() || !seen.insert(target.to_string_lossy().to_lowercase()) {
            continue;
        }
        if remote(&target) {
            if found.dwFileAttributes & 0x10 == 0 {
                out.push(Recent { path: target, size: ((found.nFileSizeHigh as u64) << 32) | found.nFileSizeLow as u64, modified: None });
            }
        } else if let Ok(meta) = std::fs::metadata(&target) {
            if meta.is_file() {
                out.push(Recent { path: target, size: meta.len(), modified: meta.modified().ok() });
            }
        }
    }
    out
}

/// How many things are in a folder, hidden ones or not, up to `most`. Nothing for one that
/// can't be read.
pub fn count_in(dir: &Path, hidden: bool, most: usize) -> Option<usize> {
    use std::os::windows::fs::MetadataExt;
    let read = std::fs::read_dir(dir).ok()?;
    Some(read.flatten().filter(|e| hidden || e.metadata().is_ok_and(|m| m.file_attributes() & 0x2 == 0)).take(most).count())
}

/// The user's own folder: "User" in the sidebar.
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
    if is_home(dir) {
        return None;
    }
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
pub fn icon_pixels(icon: windows::Win32::UI::WindowsAndMessaging::HICON) -> Option<Bitmap> {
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
pub const KIND_DRIVE: &str = "<drive>";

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
        KIND_DRIVE => return "Drive".into(),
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
        KIND_DRIVE => Some(SIID_DRIVEFIXED),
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

/// Something to do around a copy, move or delete, on its own thread rather than the window's:
/// it's called before the work starts, and what it gives back is called once the work is over.
/// It's how what the work did is found out, for Ctrl+Z, without the window waiting on a disk.
/// The second is handed what View's own copying made, which is known exactly, and which of the
/// things sent Windows was given instead.
pub type After = Box<dyn FnOnce(Vec<PathBuf>, Vec<PathBuf>) + Send>;
pub type Around = Box<dyn FnOnce() -> After + Send>;

/// How Windows got on with what it was given.
#[derive(Clone, Copy, PartialEq)]
enum Went {
    All,
    /// Some of it was skipped, or couldn't be done.
    Some,
    /// The user stopped it.
    Cancelled,
}

/// Have Windows copy or move files, with its own progress and questions. With `each`, every one
/// has a place of its own to go to; otherwise they all go into the one folder.
fn by_windows(owner: isize, moving: bool, from: &[PathBuf], to: &[PathBuf], each: bool, flags: FILEOPERATION_FLAGS) -> Went {
    let (from, to) = (path_list(from), path_list(to));
    let flags = if each { flags | FOF_MULTIDESTFILES | FOF_NOCONFIRMMKDIR } else { flags };
    let mut op = SHFILEOPSTRUCTW { hwnd: HWND(owner as *mut _), wFunc: if moving { FO_MOVE } else { FO_COPY }, pFrom: PCWSTR(from.as_ptr()), pTo: PCWSTR(to.as_ptr()), fFlags: flags.0 as u16, ..Default::default() };
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        // Cancelled is one of two numbers: today's, and the one from the days of old.
        match SHFileOperationW(&mut op) {
            0 if !op.fAnyOperationsAborted.as_bool() => Went::All,
            1223 | 0x75 => Went::Cancelled,
            _ => Went::Some,
        }
    }
}

/// Copy or move files into a folder, on a thread of its own so the window stays live. A copy is
/// View's own as far as it can be, and `progress` says how it's going; the rest, and every move,
/// is Windows', which shows its own. `done` is posted to the window when it's over, either way, with
/// `token` to say which piece of work it was. False if there was nothing to do or it couldn't
/// be started, and so nothing will be posted.
pub fn transfer(hwnd: HWND, sources: Vec<PathBuf>, into: PathBuf, moving: bool, progress: std::sync::Arc<Progress>, done: u32, token: usize, around: Option<Around>) -> bool {
    if sources.is_empty() {
        return false;
    }
    // Copying a file into the folder it's already in makes "name - Copy", as Explorer does.
    let same_folder = sources.iter().all(|s| s.parent() == Some(into.as_path()));
    if moving && same_folder {
        return false;
    }
    let owner = hwnd.0 as isize;
    let started = std::thread::Builder::new().name("files".into()).spawn(move || {
        let after = around.map(|before| before());
        let mut flags = FOF_ALLOWUNDO;
        if same_folder {
            flags |= FOF_RENAMEONCOLLISION;
        }
        let into = std::slice::from_ref(&into);
        let mut made = Vec::new();
        let mut windows = Vec::new();
        if moving {
            // Any that a program has open can't go: they're left, and it's said which has them.
            let (free, note) = crate::inuse::without(sources, "moved");
            if let Some(note) = note {
                *NOTE.lock().unwrap() = Some((note, true));
            }
            if !free.is_empty() {
                by_windows(owner, true, &free, into, false, flags);
            }
        } else {
            let copied = crate::copying::copy(&sources, &into[0], &progress);
            made = copied.made;
            windows = copied.left;
            match copied.end {
                End::Done => {
                    progress.handed_over.store(true, std::sync::atomic::Ordering::Relaxed);
                    let mut went = Went::All;
                    if !copied.failed.is_empty() {
                        let (from, to): (Vec<PathBuf>, Vec<PathBuf>) = copied.failed.into_iter().unzip();
                        went = by_windows(owner, false, &from, &to, true, FOF_ALLOWUNDO);
                    }
                    // Cancelling the one is cancelling the other.
                    if !windows.is_empty() && went != Went::Cancelled {
                        let rest = by_windows(owner, false, &windows, into, false, flags);
                        went = if rest == Went::All { went } else { rest };
                    }
                    // A folder that's there but hasn't everything in it looks finished.
                    if went != Went::All && !made.is_empty() {
                        *NOTE.lock().unwrap() = Some(("Not everything was copied. Ctrl+Z takes back what was".to_string(), false));
                    }
                }
                End::Stopped => *NOTE.lock().unwrap() = Some((if made.is_empty() { "Stopped before anything was copied" } else { "Stopped. Ctrl+Z takes back what was copied" }.to_string(), false)),
                End::Full => *NOTE.lock().unwrap() = Some(("The disk is full, so not everything was copied".to_string(), true)),
            }
        }
        unsafe {
            if let Some(after) = after {
                after(made, windows);
            }
            let _ = PostMessageW(Some(HWND(owner as *mut _)), done, WPARAM(token), LPARAM(0));
        }
    });
    started.is_ok()
}

/// Send files to the Recycle Bin, or with `forever` delete them outright (Windows asks first).
/// `done` is posted with `token` when it's over. False if it couldn't be started.
pub fn delete(hwnd: HWND, paths: Vec<PathBuf>, forever: bool, ask: bool, done: u32, token: usize, around: Option<Around>) -> bool {
    if paths.is_empty() {
        return false;
    }
    let owner = hwnd.0 as isize;
    let started = std::thread::Builder::new().name("files".into()).spawn(move || {
        let after = around.map(|before| before());
        // Any that a program has open can't go: they're left, and it's said which has them.
        let (paths, note) = crate::inuse::without(paths, "deleted");
        if let Some(note) = note {
            *NOTE.lock().unwrap() = Some((note, true));
        }
        let from = path_list(&paths);
        // To the bin without a question, since it can be taken back out; Windows still asks
        // where there's no bin and the files would be gone for good.
        let flags = if forever {
            FILEOPERATION_FLAGS(0)
        } else if ask {
            FOF_ALLOWUNDO | FOF_WANTNUKEWARNING
        } else {
            FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_WANTNUKEWARNING
        };
        let mut op = SHFILEOPSTRUCTW { hwnd: HWND(owner as *mut _), wFunc: FO_DELETE, pFrom: PCWSTR(from.as_ptr()), fFlags: flags.0 as u16, ..Default::default() };
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
            if !paths.is_empty() {
                SHFileOperationW(&mut op);
            }
            if let Some(after) = after {
                after(Vec::new(), Vec::new());
            }
            let _ = PostMessageW(Some(HWND(owner as *mut _)), done, WPARAM(token), LPARAM(0));
        }
    });
    started.is_ok()
}

/// Windows' own number for a file or folder: the drive it's on and its place there, which
/// nothing else on that drive has while it exists, and which it keeps when it's renamed or
/// moved about the drive. Nothing where the drive doesn't give one.
pub fn identity(path: &Path) -> Option<(u32, u64)> {
    let w = wide_path(path);
    unsafe {
        // Asked for nothing but what it is, so it can be told even of a file that's in use;
        // and of a link itself, not what it leads to.
        let handle = CreateFileW(PCWSTR(w.as_ptr()), 0, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, None, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, None).ok()?;
        let id = identity_of(handle);
        let _ = windows::Win32::Foundation::CloseHandle(handle);
        id
    }
}

/// The same, of a file that's open.
fn identity_of(handle: windows::Win32::Foundation::HANDLE) -> Option<(u32, u64)> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    let known = unsafe { GetFileInformationByHandle(handle, &mut info) }.is_ok();
    let index = ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64;
    (known && index != 0).then_some((info.dwVolumeSerialNumber, index))
}

/// Whether an open file or folder has nothing in it but an empty file's own (empty) contents:
/// no other streams of data under its name, which a drive like this one can keep and which
/// don't show in its size. False too if that can't be found out.
unsafe fn bare(handle: windows::Win32::Foundation::HANDLE) -> bool {
    const NAMED_STREAMS: u32 = 0x0004_0000;
    const NO_MORE: u32 = 0x8007_0026;
    unsafe {
        let mut flags = 0u32;
        if GetVolumeInformationByHandleW(handle, None, None, None, Some(&mut flags), None).is_err() {
            return false;
        }
        // A drive that can't keep them has none to look for.
        if flags & NAMED_STREAMS == 0 {
            return true;
        }
        let mut list = vec![0u64; 2048];
        if let Err(e) = GetFileInformationByHandleEx(handle, FileStreamInfo, list.as_mut_ptr().cast(), (list.len() * 8) as u32) {
            // A folder with none says there's nothing to list.
            return e.code().0 as u32 == NO_MORE;
        }
        let mut at = list.as_ptr().cast::<u8>();
        loop {
            // The name runs on past the end of what the type says it is, so it's read from
            // where it starts and not through a reference to the whole.
            let info = at.cast::<FILE_STREAM_INFO>();
            let (next, length, size) = ((*info).NextEntryOffset, (*info).StreamNameLength, (*info).StreamSize);
            let name = std::slice::from_raw_parts(std::ptr::addr_of!((*info).StreamName).cast::<u16>(), length as usize / 2);
            if String::from_utf16_lossy(name) != "::$DATA" || size != 0 {
                return false;
            }
            if next == 0 {
                return true;
            }
            at = at.add(next as usize);
        }
    }
}

/// Take away a file or folder that was made empty, if what's there is still that very thing
/// (`id`, from `identity`) and still empty. It's looked at and removed through the one handle,
/// so it can't be swapped for something else between the look and the removal; and nothing
/// else may have it open to write to, then or meanwhile. It's marked to go before it's looked
/// into: from then on Windows lets nothing more be opened in it, so what the look finds is
/// all there will be, and if that's anything at all the mark is taken off again.
pub fn remove_made(path: &Path, id: (u32, u64)) -> bool {
    const DELETE: u32 = 0x0001_0000;
    let w = wide_path(path);
    unsafe {
        let Ok(handle) = CreateFileW(PCWSTR(w.as_ptr()), DELETE, FILE_SHARE_READ | FILE_SHARE_DELETE, None, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, None) else { return false };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        let known = GetFileInformationByHandle(handle, &mut info).is_ok();
        let same = known && (info.dwVolumeSerialNumber, ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64) == id;
        let empty = info.nFileSizeHigh == 0 && info.nFileSizeLow == 0;
        // A folder with something in it is refused by Windows here.
        let mark = |go: bool| {
            let away = FILE_DISPOSITION_INFO { DeleteFile: go };
            SetFileInformationByHandle(handle, FileDispositionInfo, &away as *const _ as *const _, std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32).is_ok()
        };
        // Looked into before the mark as well: what already has something in it is never
        // marked at all, so nothing can become of it if this stops half way.
        let gone = same && empty && bare(handle) && mark(true) && (bare(handle) || {
            let _ = mark(false);
            false
        });
        let _ = windows::Win32::Foundation::CloseHandle(handle);
        gone
    }
}

/// Give a file or folder another name, never one that's taken: Windows refuses rather than
/// put it in place of what's there. A change of capitals alone is the same file, and goes
/// through.
pub fn rename_new(from: &Path, to: &Path) -> std::io::Result<()> {
    let (from, to) = (wide_path(from), wide_path(to));
    // Windows' own number for what went wrong, so that "already there" can be told apart.
    unsafe { MoveFileExW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr()), MOVE_FILE_FLAGS(0)) }.map_err(|e| match e.code().0 as u32 {
        code if code & 0xFFFF_0000 == 0x8007_0000 => std::io::Error::from_raw_os_error((code & 0xFFFF) as i32),
        _ => std::io::Error::from(e),
    })
}

/// How big a file is, if its contents are on this PC to be read: not on another computer, and
/// not only in the cloud, where reading it would download it, nor a link to somewhere else.
pub fn at_hand(path: &Path) -> Option<u64> {
    use std::os::windows::fs::MetadataExt;
    use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN};
    let away = FILE_ATTRIBUTE_OFFLINE.0 | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0 | FILE_ATTRIBUTE_RECALL_ON_OPEN.0;
    if remote(path) {
        return None;
    }
    // A link isn't followed: what it stands for could be anywhere.
    std::fs::symlink_metadata(path).ok().filter(|m| m.is_file() && m.file_attributes() & away == 0).map(|m| m.len())
}

/// Whether a file is only in the cloud, where reading it would download it.
pub fn only_cloud(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN};
    let away = FILE_ATTRIBUTE_OFFLINE.0 | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0 | FILE_ATTRIBUTE_RECALL_ON_OPEN.0;
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_attributes() & away != 0)
}

/// Whether a file is on a solid-state disk inside this PC, where reading it takes no time to
/// speak of. Asked once for each drive; anything Windows won't say is taken as slow.
pub fn quick_disk(path: &Path) -> bool {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Ioctl::{DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, STORAGE_PROPERTY_QUERY, StorageDeviceSeekPenaltyProperty};
    static KNOWN: std::sync::Mutex<Vec<(u8, bool)>> = std::sync::Mutex::new(Vec::new());
    let text = path.to_string_lossy();
    let &[letter, b':', b'\\', ..] = text.as_bytes() else { return false };
    let letter = letter.to_ascii_uppercase();
    if let Some(&(_, quick)) = KNOWN.lock().unwrap().iter().find(|(l, _)| *l == letter) {
        return quick;
    }
    let ask = || {
        let root = Wide::new(&format!("{}:\\", letter as char));
        // 3 is a disk that stays in the PC, as Windows sees it: not a card or a stick.
        if unsafe { GetDriveTypeW(root.pcwstr()) } != 3 {
            return None;
        }
        // Opened for no access at all, which is enough to ask and needs no administrator.
        let volume = std::fs::OpenOptions::new().access_mode(0).open(format!("\\\\.\\{}:", letter as char)).ok()?;
        let query = STORAGE_PROPERTY_QUERY { PropertyId: StorageDeviceSeekPenaltyProperty, QueryType: PropertyStandardQuery, ..Default::default() };
        let mut answer = DEVICE_SEEK_PENALTY_DESCRIPTOR::default();
        let mut got = 0u32;
        unsafe { DeviceIoControl(windows::Win32::Foundation::HANDLE(volume.as_raw_handle()), IOCTL_STORAGE_QUERY_PROPERTY, Some(&query as *const _ as *const _), size_of_val(&query) as u32, Some(&mut answer as *mut _ as *mut _), size_of_val(&answer) as u32, Some(&mut got), None) }.ok()?;
        (got as usize >= size_of_val(&answer)).then_some(!answer.IncursSeekPenalty)
    };
    let quick = ask().unwrap_or(false);
    KNOWN.lock().unwrap().push((letter, quick));
    quick
}

/// Whether a folder is on another computer, where reading the whole of it is slow.
pub fn remote(path: &Path) -> bool {
    let text = path.to_string_lossy();
    // The long form of a path on this computer starts the way a network one does.
    let text = text.strip_prefix("\\\\?\\").filter(|rest| !rest.starts_with("UNC\\")).unwrap_or(&text);
    if text.starts_with("\\\\") {
        return true;
    }
    let Some(root) = text.get(..3).filter(|r| r.ends_with(":\\")) else { return false };
    let w = Wide::new(root);
    // 4 is a network drive.
    unsafe { GetDriveTypeW(w.pcwstr()) == 4 }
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

/// Make "New folder" in `dir`, or "New folder (2)" and so on if that's taken. With it comes
/// what Windows knows it by (see `identity`), for taking it back.
pub fn new_folder(dir: &Path) -> std::io::Result<(PathBuf, Option<(u32, u64)>)> {
    for n in 1..1000 {
        let path = dir.join(if n == 1 { "New folder".to_string() } else { format!("New folder ({n})") });
        match std::fs::create_dir(&path) {
            Ok(()) => {
                let id = identity(&path);
                return Ok((path, id));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::ErrorKind::AlreadyExists.into())
}

/// A terminal in this folder: Windows Terminal if it's there, else PowerShell.
pub fn terminal(dir: &Path) {
    use std::os::windows::process::CommandExt;
    if crate::system::terminal().is_some_and(|wt| std::process::Command::new(wt).arg("-d").arg(dir).spawn().is_ok()) {
        return;
    }
    const CREATE_NEW_CONSOLE: u32 = 0x10;
    let _ = std::process::Command::new(crate::system::program(r"WindowsPowerShell\v1.0\powershell.exe")).current_dir(dir).creation_flags(CREATE_NEW_CONSOLE).spawn();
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
        return if bytes == 1 { "1 byte".to_string() } else { format!("{bytes} bytes") };
    }
    let mut v = bytes as f64 / 1024.0;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if v >= 100.0 { format!("{v:.0} {}", UNITS[unit]) } else if v >= 10.0 { format!("{v:.1} {}", UNITS[unit]) } else { format!("{v:.2} {}", UNITS[unit]) }
}

// ---- More of what the browser does ----

/// Something to tell the user when the work a thread was doing is over: taken by the window
/// when it's told the work is done. With whether it's that something went wrong, which is said
/// even if the window has been closed since.
pub static NOTE: std::sync::Mutex<Option<(String, bool)>> = std::sync::Mutex::new(None);

/// What a zip or an extraction made, by where it really ended up, for the window to select:
/// left under the window and token it was done for, before that window is told it's over.
static MADE: std::sync::Mutex<Vec<(isize, usize, PathBuf)>> = std::sync::Mutex::new(Vec::new());

/// Take what this window's work with this token made, if it made anything.
pub fn take_made(hwnd: HWND, token: usize) -> Option<PathBuf> {
    let mut made = MADE.lock().unwrap();
    let at = made.iter().position(|(w, t, _)| (*w, *t) == (hwnd.0 as isize, token))?;
    Some(made.swap_remove(at).2)
}

/// A name for something new in `dir` that nothing there has: "stem.ext", or "stem (2).ext".
pub fn unique(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let dot = if ext.is_empty() { String::new() } else { format!(".{ext}") };
    let free = (1..10_000).map(|n| dir.join(if n == 1 { format!("{stem}{dot}") } else { format!("{stem} ({n}){dot}") })).find(|p| !p.exists());
    // Ten thousand of them taken: the time, which nothing else will be called.
    free.unwrap_or_else(|| dir.join(format!("{stem} ({}){dot}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()))))
}

/// Make an empty text file in `dir`. With it comes what Windows knows it by, asked of the
/// file as it was made and not of whatever has the name a moment later.
pub fn new_text(dir: &Path) -> std::io::Result<(PathBuf, Option<(u32, u64)>)> {
    use std::os::windows::io::AsRawHandle;
    let path = unique(dir, "New Text Document", "txt");
    let file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
    let id = identity_of(windows::Win32::Foundation::HANDLE(file.as_raw_handle()));
    Ok((path, id))
}

/// What can be extracted: what Windows' own tar opens.
pub fn is_archive(ext: &str) -> bool {
    matches!(ext, "zip" | "7z" | "rar" | "tar" | "gz" | "tgz" | "bz2" | "tbz2" | "xz" | "txz" | "zst" | "cab" | "iso")
}

/// Have a program that View starts end when View does, however that comes about: ending View
/// in Task Manager is how to stop work it's finishing after its window was closed.
fn end_with_us(child: &std::process::Child) {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::*;
    // Never closed: Windows closes it when this process ends, and that ends what's in it.
    static JOB: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    let job = JOB.get_or_init(|| unsafe {
        let job = CreateJobObjectW(None, None).ok()?;
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(job, JobObjectExtendedLimitInformation, &limits as *const _ as *const _, size_of_val(&limits) as u32).ok()?;
        Some(job.0 as usize)
    });
    if let Some(job) = job {
        unsafe {
            let _ = AssignProcessToJobObject(HANDLE(*job as *mut _), HANDLE(child.as_raw_handle()));
        }
    }
}

/// Run Windows' tar, which reads and writes zips, without a window; true if it went well.
fn tar(dir: &Path, args: &[&std::ffi::OsStr]) -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let exe = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\Windows")).join("System32").join("tar.exe");
    std::process::Command::new(exe).current_dir(dir).args(args).creation_flags(CREATE_NO_WINDOW).spawn().is_ok_and(|mut child| {
        end_with_us(&child);
        child.wait().is_ok_and(|s| s.success())
    })
}

/// Put files from one folder into a new zip, off the window's thread. `done` is posted when
/// it's over, with what to say in `NOTE`. The zip is written under a name of its own that
/// nothing else will have, and given its real name only once it's whole, by a rename that
/// never takes the place of anything: if `out` has been taken meanwhile, it gets the next
/// free name.
pub fn zip(hwnd: HWND, dir: PathBuf, names: Vec<std::ffi::OsString>, out: PathBuf, done: u32, token: usize) -> std::io::Result<()> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    // Short, whatever the zip is to be called: a long name with more on the end may be longer
    // than a name can be.
    let part = dir.join(format!("Compressing {:x}{now:x}.part", std::process::id()));
    std::fs::OpenOptions::new().write(true).create_new(true).open(&part)?;
    let (owner, made) = (hwnd.0 as isize, part.clone());
    let started = std::thread::Builder::new().name("zip".into()).spawn(move || {
        let mut args: Vec<std::ffi::OsString> = vec!["--format".into(), "zip".into(), "-c".into(), "-f".into(), part.clone().into_os_string()];
        // A name that starts like an option or a list of names is given as a path instead.
        args.extend(names.into_iter().map(|n| if n.to_string_lossy().starts_with(['-', '@']) { std::ffi::OsString::from(format!(".\\{}", n.to_string_lossy())) } else { n }));
        let refs: Vec<&std::ffi::OsStr> = args.iter().map(|a| a.as_os_str()).collect();
        let named = if tar(&dir, &refs) { publish(&part, &out) } else { None };
        if named.is_none() {
            let _ = std::fs::remove_file(&part);
        }
        *NOTE.lock().unwrap() = Some(match named.as_ref().and_then(|p| p.file_name()) {
            Some(name) => (format!("Made {}", name.to_string_lossy()), false),
            None => ("Windows couldn't make the zip".to_string(), true),
        });
        if let Some(named) = named {
            MADE.lock().unwrap().push((owner, token, named));
        }
        unsafe {
            let _ = PostMessageW(Some(HWND(owner as *mut _)), done, WPARAM(token), LPARAM(0));
        }
    });
    if let Err(e) = started {
        let _ = std::fs::remove_file(&made);
        return Err(e);
    }
    Ok(())
}

/// Give something finished the name it was made for, or the next free one like it: never in
/// place of anything. Where it ended up, or nothing if Windows wouldn't have it.
fn publish(part: &Path, out: &Path) -> Option<PathBuf> {
    let dir = out.parent()?;
    let stem = out.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = out.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
    let mut to = out.to_path_buf();
    for _ in 0..20 {
        match rename_new(part, &to) {
            Ok(()) => return Some(to),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => to = unique(dir, &stem, &ext),
            Err(_) => return None,
        }
    }
    None
}

/// A new, empty folder in `dir` called `stem`, or "stem (2)" and so on: made here and now, so
/// it's nobody else's and nothing was in it.
pub fn claim_dir(dir: &Path, stem: &str) -> std::io::Result<PathBuf> {
    let mut taken = None;
    for _ in 0..20 {
        let path = unique(dir, stem, "");
        match std::fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => taken = Some(e),
            Err(e) => return Err(e),
        }
    }
    Err(taken.unwrap_or_else(|| std::io::Error::other("no free name")))
}

/// Take everything out of an archive, off the window's thread, into `folder`: a new, empty
/// folder made for it (see `claim_dir`). Nothing an archive holds, whatever it is, can then
/// land on or take the place of anything that was there before. With `here`, what came out is
/// moved up beside the folder afterwards, each thing only if nothing of its name is there;
/// what's in the way stays in the folder, and the folder goes if nothing's left in it.
pub fn unzip(hwnd: HWND, archive: PathBuf, folder: PathBuf, here: bool, done: u32, token: usize) -> std::io::Result<()> {
    let owner = hwnd.0 as isize;
    std::thread::Builder::new().name("zip".into()).spawn(move || {
        let ok = tar(&folder, &["-x".as_ref(), "-f".as_ref(), archive.as_os_str()]);
        // Only what came out whole is moved up: after a failure it all stays in the folder,
        // where a half-written file can't be taken for the real thing.
        if here && ok {
            if let (Some(up), Ok(out)) = (folder.parent(), std::fs::read_dir(&folder)) {
                for entry in out.flatten() {
                    let _ = rename_new(&entry.path(), &up.join(entry.file_name()));
                }
            }
        }
        // Only an empty folder can be taken away like this: everything was moved up, or
        // nothing came out at all.
        let emptied = (here || !ok) && std::fs::remove_dir(&folder).is_ok();
        // What couldn't be moved up stays in the folder, which now takes the archive's name
        // (or the nearest to it that's free) in place of the one it was working under.
        let mut folder = folder;
        if here && !emptied {
            if let (Some(up), Some(stem)) = (folder.parent().map(Path::to_path_buf), archive.file_stem().map(|n| n.to_string_lossy().into_owned())) {
                for _ in 0..20 {
                    let to = unique(&up, &stem, "");
                    if rename_new(&folder, &to).is_ok() {
                        folder = to;
                        break;
                    }
                }
            }
        }
        let name = archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let kept = folder.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let says = match (ok, here, emptied) {
            (false, _, true) => format!("Windows couldn't extract {name}"),
            (false, true, false) => format!("Windows couldn't extract all of {name}; what's left of it is in “{kept}”"),
            (false, ..) => format!("Windows couldn't extract all of {name}"),
            (true, true, false) => format!("Extracted {name}. Names already taken here are in “{kept}”"),
            (true, ..) => format!("Extracted {name}"),
        };
        *NOTE.lock().unwrap() = Some((says, !ok));
        // The folder it's all in, unless that has gone again.
        if !emptied {
            MADE.lock().unwrap().push((owner, token, folder));
        }
        unsafe {
            let _ = PostMessageW(Some(HWND(owner as *mut _)), done, WPARAM(token), LPARAM(0));
        }
    })?;
    Ok(())
}

/// Take files back out of the Recycle Bin, off the window's thread: the ones deleted between
/// `since` and `until` (as Windows counts time), not any deleted from the same place before
/// or after.
pub fn restore(hwnd: HWND, paths: Vec<PathBuf>, since: u64, until: u64, done: u32, token: usize) -> bool {
    let owner = hwnd.0 as isize;
    let started = std::thread::Builder::new().name("files".into()).spawn(move || {
        let mut why = None;
        let back = paths.iter().filter(|p| crate::shell::restore(p, since, until).map_err(|e| why = Some(e)).is_ok()).count();
        let says = match (back, why) {
            (0, Some(why)) => why,
            (n, _) if n == paths.len() => if n == 1 { "Undone: it's back from the Recycle Bin".to_string() } else { format!("Undone: {n} items are back from the Recycle Bin") },
            (n, _) => format!("{n} of {} could be put back", paths.len()),
        };
        *NOTE.lock().unwrap() = Some((says, back < paths.len()));
        unsafe {
            let _ = PostMessageW(Some(HWND(owner as *mut _)), done, WPARAM(token), LPARAM(0));
        }
    });
    started.is_ok()
}

/// How much is in a folder, all the way down. `wanted` is asked now and then, and a no stops
/// the count. Links to other folders aren't followed.
pub fn dir_size(dir: &Path, wanted: &dyn Fn() -> bool) -> Option<u64> {
    let mut total = 0u64;
    let mut todo = vec![dir.to_path_buf()];
    while let Some(next) = todo.pop() {
        if !wanted() {
            return None;
        }
        let Ok(entries) = std::fs::read_dir(&next) else { continue };
        for e in entries.flatten() {
            let Ok(kind) = e.file_type() else { continue };
            if kind.is_symlink() {
                continue;
            }
            if kind.is_dir() {
                todo.push(e.path());
            } else if let Ok(m) = e.metadata() {
                total += m.len();
            }
        }
    }
    Some(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Files that would have to be fetched aren't at hand, and nor is anything that isn't a file.
    #[test]
    fn only_files_on_this_pc_are_at_hand() {
        use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_OFFLINE, SetFileAttributesW};
        let path = std::env::temp_dir().join(format!("view-at-hand-{}.jpg", std::process::id()));
        std::fs::write(&path, b"12345").unwrap();
        assert_eq!(at_hand(&path), Some(5));
        let name = Wide::new(&path.to_string_lossy());
        unsafe { SetFileAttributesW(name.pcwstr(), FILE_ATTRIBUTE_OFFLINE) }.unwrap();
        assert_eq!(at_hand(&path), None);
        unsafe { SetFileAttributesW(name.pcwstr(), FILE_ATTRIBUTE_NORMAL) }.unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(at_hand(&path), None);
        assert_eq!(at_hand(&std::env::temp_dir()), None);
        assert_eq!(at_hand(Path::new("\\\\nowhere\\share\\a.jpg")), None);
        assert!(!quick_disk(Path::new("\\\\nowhere\\share\\a.jpg")));
    }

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
