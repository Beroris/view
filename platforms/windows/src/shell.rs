//! The Windows shell: the clipboard, the Recycle Bin, Explorer, the open dialog and the
//! delete confirmation.

use crate::util::{Wide, wide, wide_path};
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND, POINT};
use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAPINFOHEADER};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::{CF_DIB, CF_HDROP, CF_UNICODETEXT, DROPEFFECT_COPY};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::*;
use windows::core::{BOOL, PCWSTR, w};

// ---- Clipboard ----

fn global_from(bytes: &[u8]) -> Option<HGLOBAL> {
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1)).ok()?;
        let p = GlobalLock(h) as *mut u8;
        if p.is_null() {
            let _ = GlobalFree(Some(h));
            return None;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        let _ = GlobalUnlock(h);
        Some(h)
    }
}

/// Open the clipboard, retrying briefly: a clipboard manager reacting to the last change may
/// hold it for a moment.
fn open(hwnd: HWND) -> bool {
    for attempt in 0..10 {
        if unsafe { OpenClipboard(Some(hwnd)) }.is_ok() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(10 + attempt * 5));
    }
    false
}

/// A window nobody sees, for a thread other than a window's own to open the clipboard with.
/// Windows only keeps out other windows: with a window's own handle, or with none, two threads
/// could have the clipboard open at once.
struct Unseen(HWND);

impl Unseen {
    fn new() -> Option<Unseen> {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE};
        unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), PCWSTR::null(), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, None, None) }.ok().map(Unseen)
    }
}

impl Drop for Unseen {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(self.0);
        }
    }
}

fn set(format: u32, bytes: &[u8]) -> bool {
    let Some(h) = global_from(bytes) else { return false };
    if unsafe { SetClipboardData(format, Some(HANDLE(h.0))) }.is_err() {
        // Ownership only passes to the clipboard on success.
        unsafe {
            let _ = GlobalFree(Some(h));
        }
        return false;
    }
    true
}

fn with_clipboard(hwnd: HWND, fill: impl FnOnce() -> bool) -> bool {
    if !open(hwnd) {
        return false;
    }
    let ok = unsafe {
        let _ = EmptyClipboard();
        fill()
    };
    unsafe {
        let _ = CloseClipboard();
    }
    ok
}

fn registered(name: &str) -> u32 {
    let n = wide(name);
    unsafe { RegisterClipboardFormatW(PCWSTR(n.as_ptr())) }
}

/// A packed bottom-up 32-bit DIB, with straight (not premultiplied) alpha.
pub fn dib_bytes(width: u32, height: u32, pbgra: &[u8]) -> Vec<u8> {
    let header = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: width as i32,
        biHeight: height as i32,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        biSizeImage: width * height * 4,
        ..Default::default()
    };
    let mut out = Vec::with_capacity(size_of::<BITMAPINFOHEADER>() + pbgra.len());
    out.extend_from_slice(unsafe { std::slice::from_raw_parts(&header as *const _ as *const u8, size_of::<BITMAPINFOHEADER>()) });
    let stride = width as usize * 4;
    for row in pbgra.chunks_exact(stride).rev() {
        for p in row.chunks_exact(4) {
            let a = p[3] as u32;
            if a == 0 || a == 255 {
                out.extend_from_slice(p);
            } else {
                let un = |c: u8| ((c as u32 * 255 + a / 2) / a).min(255) as u8;
                out.extend_from_slice(&[un(p[0]), un(p[1]), un(p[2]), p[3]]);
            }
        }
    }
    out
}

/// Put an image on the clipboard: a DIB, which every app reads, and a PNG, which browsers,
/// chat apps and Office prefer because it keeps transparency exactly.
pub fn copy_image(hwnd: HWND, width: u32, height: u32, pbgra: &[u8], png: Option<&[u8]>) -> bool {
    let dib = dib_bytes(width, height, pbgra);
    with_clipboard(hwnd, || {
        let ok = set(CF_DIB.0 as u32, &dib);
        if let Some(png) = png {
            let f = registered("PNG");
            if f != 0 {
                set(f, png);
            }
        }
        ok
    })
}

/// Whether a photo's turn can be saved in its EXIF Orientation tag: JPEG and TIFF can.
pub fn can_save_orientation(path: &Path) -> bool {
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    matches!(ext.as_str(), "jpg" | "jpeg" | "jpe" | "jfif" | "tif" | "tiff")
}

/// Save how a photo is turned in its EXIF Orientation tag (1 to 8), through Windows' own
/// property handler, the way Explorer's rotate buttons do. The pixels aren't decoded or saved
/// again, so nothing of the picture is lost.
pub fn save_orientation(path: &Path, exif: u16) -> windows::core::Result<()> {
    use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
    use windows::Win32::Foundation::PROPERTYKEY;
    use windows::Win32::UI::Shell::PropertiesSystem::{GPS_READWRITE, IPropertyStore, SHGetPropertyStoreFromParsingName};
    // System.Photo.Orientation.
    const ORIENTATION: PROPERTYKEY = PROPERTYKEY { fmtid: windows::core::GUID::from_u128(0x14b81da1_0135_4d31_96d9_6cbfc9671a99), pid: 274 };
    let path = Wide::new(&path.to_string_lossy());
    unsafe {
        let store: IPropertyStore = SHGetPropertyStoreFromParsingName(path.pcwstr(), None, GPS_READWRITE)?;
        store.SetValue(&ORIENTATION, &PROPVARIANT::from(exif))?;
        store.Commit()
    }
}

/// The text on the clipboard, if there is some. It's left there.
pub fn paste_text(hwnd: HWND) -> Option<String> {
    use windows::Win32::System::DataExchange::{GetClipboardData, IsClipboardFormatAvailable};
    use windows::Win32::System::Memory::GlobalSize;
    if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32) }.is_err() || !open(hwnd) {
        return None;
    }
    let text = unsafe {
        GetClipboardData(CF_UNICODETEXT.0 as u32).ok().and_then(|h| {
            let h = HGLOBAL(h.0);
            let p = GlobalLock(h) as *const u16;
            if p.is_null() {
                return None;
            }
            let units = std::slice::from_raw_parts(p, GlobalSize(h) / 2);
            let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
            let s = String::from_utf16_lossy(&units[..end]);
            let _ = GlobalUnlock(h);
            Some(s)
        })
    };
    unsafe {
        let _ = CloseClipboard();
    }
    text
}

pub fn copy_text(hwnd: HWND, text: &str) -> bool {
    let units: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = unsafe { std::slice::from_raw_parts(units.as_ptr() as *const u8, units.len() * 2) };
    with_clipboard(hwnd, || set(CF_UNICODETEXT.0 as u32, bytes))
}

/// Put the file itself on the clipboard, as Explorer's Copy does, so it pastes as a file.
pub fn copy_file(hwnd: HWND, path: &Path) -> bool {
    let header = DROPFILES { pFiles: size_of::<DROPFILES>() as u32, pt: POINT::default(), fNC: BOOL(0), fWide: BOOL(1) };
    let mut bytes = unsafe { std::slice::from_raw_parts(&header as *const _ as *const u8, size_of::<DROPFILES>()) }.to_vec();
    for u in wide_path(path).into_iter().chain(std::iter::once(0)) {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    let effect = DROPEFFECT_COPY.0.to_le_bytes();
    with_clipboard(hwnd, || {
        let ok = set(CF_HDROP.0 as u32, &bytes);
        let f = registered("Preferred DropEffect");
        if f != 0 {
            set(f, &effect);
        }
        ok
    })
}

/// The files in such a list, read in one go: asking Windows for them one at a time has it start
/// from the top for each. Nothing if it isn't in Unicode.
fn from_drop_list(bytes: &[u8]) -> Option<Vec<PathBuf>> {
    use std::os::windows::ffi::OsStringExt;
    let word = |at: usize| Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    if word(16)? == 0 {
        return None;
    }
    let units: Vec<u16> = bytes.get(word(0)? as usize..)?.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
    Some(units.split(|&u| u == 0).take_while(|name| !name.is_empty()).map(|name| std::ffi::OsString::from_wide(name).into()).collect())
}

/// A list of files as the clipboard holds them.
fn drop_list(paths: &[PathBuf]) -> Vec<u8> {
    let header = DROPFILES { pFiles: size_of::<DROPFILES>() as u32, pt: POINT::default(), fNC: BOOL(0), fWide: BOOL(1) };
    let mut bytes = unsafe { std::slice::from_raw_parts(&header as *const _ as *const u8, size_of::<DROPFILES>()) }.to_vec();
    for path in paths {
        for u in wide_path(path) {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
    }
    bytes.extend_from_slice(&[0, 0]);
    bytes
}

/// Put several files on the clipboard, to copy or (with `cut`) to move when they're pasted.
pub fn copy_files(hwnd: HWND, paths: &[PathBuf], cut: bool) -> bool {
    use windows::Win32::System::Ole::DROPEFFECT_MOVE;
    if paths.is_empty() {
        return false;
    }
    let bytes = drop_list(paths);
    let effect = if cut { DROPEFFECT_MOVE } else { DROPEFFECT_COPY }.0.to_le_bytes();
    with_clipboard(hwnd, || {
        // Said first, so files that were cut are never there as if they'd been copied.
        let f = registered("Preferred DropEffect");
        let said = f != 0 && set(f, &effect);
        (said || !cut) && set(CF_HDROP.0 as u32, &bytes)
    })
}

/// What on the clipboard could be pasted as a file, for the menu: words before a picture, as
/// a program that offers both (a spreadsheet) means the words.
pub fn clip_kind() -> Option<&'static str> {
    use windows::Win32::System::DataExchange::IsClipboardFormatAvailable;
    let there = |f: u32| f != 0 && unsafe { IsClipboardFormatAvailable(f) }.is_ok();
    if there(CF_UNICODETEXT.0 as u32) {
        Some("text")
    } else if there(registered("PNG")) || there(CF_DIB.0 as u32) {
        Some("image")
    } else {
        None
    }
}

/// The words or the picture on the clipboard, to make a file of.
pub fn paste_clip(hwnd: HWND) -> Option<crate::pasted::Clip> {
    use crate::pasted::Clip;
    use windows::Win32::System::DataExchange::GetClipboardData;
    use windows::Win32::System::Memory::GlobalSize;
    if clip_kind()? == "text" {
        return paste_text(hwnd).filter(|t| !t.is_empty()).map(Clip::Text);
    }
    if !open(hwnd) {
        return None;
    }
    let bytes = |format: u32| unsafe {
        let h = HGLOBAL(GetClipboardData(format).ok()?.0);
        let p = GlobalLock(h) as *const u8;
        if p.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(p, GlobalSize(h)).to_vec();
        let _ = GlobalUnlock(h);
        Some(bytes)
    };
    let clip = bytes(registered("PNG")).map(Clip::Png).or_else(|| bytes(CF_DIB.0 as u32).map(Clip::Dib));
    unsafe {
        let _ = CloseClipboard();
    }
    clip
}

/// Whether there are files on the clipboard to paste.
pub fn has_files() -> bool {
    unsafe { windows::Win32::System::DataExchange::IsClipboardFormatAvailable(CF_HDROP.0 as u32) }.is_ok()
}

/// Files on the clipboard.
pub struct Clipped {
    pub paths: Vec<PathBuf>,
    /// They were cut, so pasting moves them.
    pub cut: bool,
}

/// Why there are no files to paste.
pub enum NoFiles {
    /// There are none on the clipboard, or a list of none.
    Empty,
    /// Another program is keeping the clipboard open.
    Busy,
    /// They, or whether they were cut, can't be read.
    Unreadable,
}

/// The files on the clipboard.
pub fn paste_files(hwnd: HWND) -> Result<Clipped, NoFiles> {
    if !has_files() {
        return Err(NoFiles::Empty);
    }
    if !open(hwnd) {
        return Err(NoFiles::Busy);
    }
    let found = clipped();
    unsafe {
        let _ = CloseClipboard();
    }
    match found {
        Some(c) if c.paths.is_empty() => Err(NoFiles::Empty),
        Some(c) => Ok(c),
        None => Err(NoFiles::Unreadable),
    }
}

/// The files on the clipboard, which is open.
fn clipped() -> Option<Clipped> {
    use windows::Win32::System::DataExchange::GetClipboardData;
    use windows::Win32::System::Memory::GlobalSize;
    unsafe {
        let data = GetClipboardData(CF_HDROP.0 as u32).ok()?;
        let h = HGLOBAL(data.0);
        let p = GlobalLock(h) as *const u8;
        let quick = if p.is_null() { None } else { from_drop_list(std::slice::from_raw_parts(p, GlobalSize(h))) };
        if !p.is_null() {
            let _ = GlobalUnlock(h);
        }
        let paths = quick.unwrap_or_else(|| {
            let drop = HDROP(data.0);
            let n = DragQueryFileW(drop, u32::MAX, None);
            let name = |i| {
                let mut buf = vec![0u16; DragQueryFileW(drop, i, None) as usize + 1];
                DragQueryFileW(drop, i, Some(&mut buf));
                PathBuf::from(crate::util::from_wide(&buf))
            };
            (0..n).map(name).collect()
        });
        Some(Clipped { paths, cut: is_cut()? })
    }
}

/// Whether what's on the clipboard, which is open, is there to be moved: files that were cut.
/// Nothing if that's said but can't be read.
fn is_cut() -> Option<bool> {
    use windows::Win32::System::DataExchange::{GetClipboardData, IsClipboardFormatAvailable};
    use windows::Win32::System::Memory::GlobalSize;
    use windows::Win32::System::Ole::DROPEFFECT_MOVE;
    let f = registered("Preferred DropEffect");
    if f == 0 || unsafe { IsClipboardFormatAvailable(f) }.is_err() {
        return Some(false);
    }
    unsafe {
        let h = HGLOBAL(GetClipboardData(f).ok()?.0);
        if GlobalSize(h) < 4 {
            return None;
        }
        let p = GlobalLock(h) as *const u32;
        if p.is_null() {
            return None;
        }
        let effect = p.read_unaligned();
        let _ = GlobalUnlock(h);
        Some(effect & DROPEFFECT_MOVE.0 != 0)
    }
}

/// The files that have been cut and not pasted yet, here or in another program: none if what's
/// there can't be read. Nothing if the clipboard couldn't be opened in some seconds of trying.
/// For a thread of its own: whoever put them there may take a while to hand them over.
pub fn cut_files() -> Option<Vec<PathBuf>> {
    let mut window = None;
    let mut last = None;
    for _ in 0..15 {
        // Most changes aren't files, and seeing that keeps nobody else from the clipboard.
        if !has_files() {
            return Some(Vec::new());
        }
        if window.is_none() {
            window = Unseen::new();
        }
        if !open(window.as_ref()?.0) {
            continue;
        }
        // Copied ones aren't read any further than to see that that's what they are.
        let found = match is_cut() {
            Some(true) => clipped().map(|c| c.paths),
            Some(false) => Some(Vec::new()),
            None => None,
        };
        // Only now: being handed over can count as a change of its own.
        let number = clip_number();
        unsafe {
            let _ = CloseClipboard();
        }
        if found.is_some() && clip_number() == number {
            return found;
        }
        last = Some(found.unwrap_or_default());
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    last
}

/// A number that changes whenever what's on the clipboard does.
fn clip_number() -> u32 {
    unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() }
}

/// These files were cut and have been moved, all but those `left`: leave only those on the
/// clipboard, still cut. Nothing's touched if something else has been put there since. For the
/// thread that moved them, as the clipboard may be busy for a while.
pub fn cut_moved(cut: &[PathBuf], left: &[PathBuf]) {
    let Some(window) = Unseen::new() else { return };
    if !(0..15).any(|_| open(window.0)) {
        return;
    }
    // Looked at while it's open, when nobody else can change it. By the files, not by its number,
    // which also goes up when a program hands over what it had only promised.
    if has_files() && clipped().is_some_and(|c| c.cut && c.paths == cut) {
        unsafe {
            let _ = EmptyClipboard();
        }
        if !left.is_empty() {
            let f = registered("Preferred DropEffect");
            if f != 0 && set(f, &windows::Win32::System::Ole::DROPEFFECT_MOVE.0.to_le_bytes()) {
                set(CF_HDROP.0 as u32, &drop_list(left));
            }
        }
    }
    unsafe {
        let _ = CloseClipboard();
    }
}

// ---- Files ----

/// Show the file selected in its folder, in View's own browser. Windows is only asked to when
/// that comes to View anyway, and can find a window that's already there.
pub fn reveal(path: &Path) {
    if path.is_file() && !crate::filetypes::folders_ours() {
        if let Ok(exe) = std::env::current_exe() {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(windows::Win32::UI::WindowsAndMessaging::ASFW_ANY);
            }
            if std::process::Command::new(exe).arg("--files").arg(path).spawn().is_ok() {
                return;
            }
        }
    }
    let p = Wide::path(path);
    unsafe {
        let pidl = ILCreateFromPathW(p.pcwstr());
        if pidl.is_null() {
            return;
        }
        let _ = SHOpenFolderAndSelectItems(pidl, None, 0);
        ILFree(Some(pidl));
    }
}

/// Move a file to the Recycle Bin. Where there's no Recycle Bin (a network share, some USB
/// drives), Windows asks before deleting it for good.
pub fn recycle(hwnd: HWND, path: &Path) -> Result<(), String> {
    let mut from = wide_path(path);
    from.push(0); // the list ends with a second NUL
    let mut op = SHFILEOPSTRUCTW {
        hwnd,
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_WANTNUKEWARNING | FOF_SILENT).0 as u16,
        ..Default::default()
    };
    let r = unsafe { SHFileOperationW(&mut op) };
    if op.fAnyOperationsAborted.as_bool() {
        return Err("cancelled".into());
    }
    if r != 0 {
        return Err(match r {
            0x02 | 0x7C => "The file isn't there any more.".into(),
            0x05 | 0x78 => "Windows won't let View delete this file.".into(),
            0x20 => "The file is open in another app.".into(),
            _ => format!("Windows couldn't delete the file (error {r:#x})."),
        });
    }
    Ok(())
}

/// The open dialog, starting in `folder`. `extensions` are the ones View can open.
pub fn open_dialog(hwnd: HWND, folder: Option<&Path>, extensions: &[String]) -> Option<PathBuf> {
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let globs = |list: &mut dyn Iterator<Item = &str>| list.map(|e| format!("*.{e}")).collect::<Vec<_>>().join(";");
        let images_list = globs(&mut extensions.iter().map(String::as_str));
        let video_list = globs(&mut view_core::kind::VIDEO_EXTENSIONS.iter().copied());
        let audio_list = globs(&mut view_core::kind::AUDIO_EXTENSIONS.iter().copied());
        let every = [images_list.as_str(), video_list.as_str(), audio_list.as_str()].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(";");
        let named = [
            (Wide::new("Pictures, videos and music"), Wide::new(&every)),
            (Wide::new("Pictures"), Wide::new(if images_list.is_empty() { "*.*" } else { &images_list })),
            (Wide::new("Videos"), Wide::new(&video_list)),
            (Wide::new("Music"), Wide::new(&audio_list)),
            (Wide::new("All files"), Wide::new("*.*")),
        ];
        let filters: Vec<COMDLG_FILTERSPEC> = named.iter().map(|(n, s)| COMDLG_FILTERSPEC { pszName: n.pcwstr(), pszSpec: s.pcwstr() }).collect();
        let _ = dialog.SetFileTypes(&filters);
        let _ = dialog.SetTitle(w!("Open"));
        if let Some(dir) = folder {
            let d = Wide::path(dir);
            if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(d.pcwstr(), None) {
                let _ = dialog.SetFolder(&item);
            }
        }
        dialog.Show(Some(hwnd)).ok()?;
        let item = dialog.GetResult().ok()?;
        let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const _));
        path.map(PathBuf::from)
    }
}

/// Open a file or folder with its default app, or show Windows' "Open with" for it.
pub fn open_with(hwnd: HWND, path: &Path) {
    let p = Wide::path(path);
    // ALLOW_REGISTRATION with REGISTER_EXT is what gives the dialog its "Always" button, and
    // makes that choice stick.
    let info = OPENASINFO { pcszFile: p.pcwstr(), pcszClass: PCWSTR::null(), oaifInFlags: OAIF_EXEC | OAIF_ALLOW_REGISTRATION | OAIF_REGISTER_EXT };
    unsafe {
        let _ = SHOpenWithDialog(Some(hwnd), &info);
    }
}

/// Windows' Properties sheet for a file.
pub fn properties(hwnd: HWND, path: &Path) {
    let p = Wide::path(path);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_INVOKEIDLIST,
        hwnd,
        lpVerb: w!("properties"),
        lpFile: p.pcwstr(),
        nShow: 1,
        ..Default::default()
    };
    unsafe {
        let _ = ShellExecuteExW(&mut info);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_of_files_reads_back_as_it_was_written() {
        let paths = vec![PathBuf::from(r"C:\a b\one.txt"), PathBuf::from(r"D:\é\写真.jpg")];
        assert_eq!(from_drop_list(&drop_list(&paths)), Some(paths));
        assert_eq!(from_drop_list(&drop_list(&[])), Some(Vec::new()));
        // Cut short, or not in Unicode: left to Windows.
        assert_eq!(from_drop_list(&[20, 0, 0]), None);
        assert_eq!(from_drop_list(&[0; 24]), None);
    }

    #[test]
    fn only_colours_that_are_not_premultiplied_are_made_so() {
        let mut straight = [255, 255, 255, 0, 200, 100, 50, 128, 9, 8, 7, 255];
        premultiply(&mut straight);
        assert_eq!(straight, [0, 0, 0, 0, 100, 50, 25, 128, 9, 8, 7, 255]);
        let mut already = [0, 0, 0, 0, 100, 50, 25, 128];
        premultiply(&mut already);
        assert_eq!(already, [0, 0, 0, 0, 100, 50, 25, 128]);
    }

    #[test]
    fn dib_is_bottom_up_and_straight_alpha() {
        let px = [10, 10, 10, 255, 64, 32, 0, 128];
        let d = dib_bytes(1, 2, &px);
        let hs = size_of::<BITMAPINFOHEADER>();
        assert_eq!(d.len(), hs + 8);
        assert_eq!(&d[hs..hs + 4], &[128, 64, 0, 128]);
        assert_eq!(&d[hs + 4..], &[10, 10, 10, 255]);
    }
}

// ---- Previews of any file ----

/// The shell's own picture of a file, about `px` square: a thumbnail for photos, videos and
/// documents that have one, its icon otherwise. Call on a thread of its own: some thumbnails
/// take a while.
pub fn thumbnail(path: &Path, px: i32) -> Option<view_core::picture::Bitmap> {
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::Graphics::Gdi::DeleteObject;
    let p = Wide::path(path);
    unsafe {
        let factory: IShellItemImageFactory = SHCreateItemFromParsingName(p.pcwstr(), None).ok()?;
        let hbm = factory.GetImage(SIZE { cx: px, cy: px }, SIIGBF_BIGGERSIZEOK).ok()?;
        let pixels = hbitmap_pixels(hbm);
        let _ = DeleteObject(hbm.into());
        pixels
    }
}

/// Make a picture's colours premultiplied, if they aren't. Windows' pictures of some folders
/// come with what's see-through stored as white, which would be drawn as a white box. A colour
/// brighter than its alpha can't be premultiplied, so one is enough to tell.
fn premultiply(data: &mut [u8]) {
    if data.chunks_exact(4).any(|px| px[..3].iter().any(|&c| c > px[3])) {
        for px in data.chunks_exact_mut(4) {
            let a = px[3] as u32;
            px[..3].iter_mut().for_each(|c| *c = ((*c as u32 * a + 127) / 255) as u8);
        }
    }
}

/// A bitmap handle's pixels, as premultiplied BGRA. The shell's bitmaps carry alpha when they
/// have any; ones that don't leave it at zero, which here means opaque.
pub fn hbitmap_pixels(hbm: windows::Win32::Graphics::Gdi::HBITMAP) -> Option<view_core::picture::Bitmap> {
    use windows::Win32::Graphics::Gdi::*;
    unsafe {
        let mut bm = BITMAP::default();
        if GetObjectW(hbm.into(), size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _)) == 0 {
            return None;
        }
        let (w, h) = (bm.bmWidth, bm.bmHeight.abs());
        if w <= 0 || h <= 0 {
            return None;
        }
        let mut out = view_core::picture::Bitmap::try_new(w as u32, h as u32)?;
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
            ..Default::default()
        };
        let dc = GetDC(None);
        let lines = GetDIBits(dc, hbm, 0, h as u32, Some(out.data.as_mut_ptr() as *mut _), &mut info, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        if lines == 0 {
            return None;
        }
        if out.data.chunks_exact(4).all(|px| px[3] == 0) {
            out.data.chunks_exact_mut(4).for_each(|px| px[3] = 255);
        }
        premultiply(&mut out.data);
        Some(out)
    }
}

/// A song's cover, or a video's frame: only a real thumbnail, never the file type's icon.
pub fn art(path: &Path, px: i32) -> Option<view_core::picture::Bitmap> {
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::Graphics::Gdi::DeleteObject;
    let p = Wide::path(path);
    unsafe {
        let factory: IShellItemImageFactory = SHCreateItemFromParsingName(p.pcwstr(), None).ok()?;
        let hbm = factory.GetImage(SIZE { cx: px, cy: px }, SIIGBF_BIGGERSIZEOK | SIIGBF_THUMBNAILONLY).ok()?;
        let pixels = hbitmap_pixels(hbm);
        let _ = DeleteObject(hbm.into());
        pixels
    }
}

/// What a song's tags say, as Windows reads them.
#[derive(Clone, Debug, Default)]
pub struct Tags {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub year: Option<String>,
}

pub fn tags(path: &Path) -> Tags {
    use windows::Win32::Foundation::PROPERTYKEY;
    use windows::core::GUID;
    const SUMMARY: GUID = GUID::from_u128(0xF29F85E0_4FF9_1068_AB91_08002B27B3D9);
    const MUSIC: GUID = GUID::from_u128(0x56A3372E_CE9C_11D2_9F0E_006097C686F6);
    let p = Wide::path(path);
    let Ok(item) = (unsafe { SHCreateItemFromParsingName::<_, _, IShellItem2>(p.pcwstr(), None) }) else { return Tags::default() };
    let get = |fmtid: GUID, pid: u32| -> Option<String> {
        let key = PROPERTYKEY { fmtid, pid };
        let s = unsafe { item.GetString(&key) }.ok()?;
        let out = unsafe { s.to_string() }.ok();
        unsafe { CoTaskMemFree(Some(s.0 as *const _)) };
        out.map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
    };
    Tags { title: get(SUMMARY, 2), artist: get(MUSIC, 2).or_else(|| get(MUSIC, 13)), album: get(MUSIC, 4), year: get(MUSIC, 5) }
}

/// What Windows calls this kind of file: "PDF Document", "MP4 Video", "File folder".
pub fn type_name(path: &Path) -> String {
    use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
    let p = Wide::path(path);
    let mut info = SHFILEINFOW::default();
    let ok = unsafe { SHGetFileInfoW(p.pcwstr(), FILE_FLAGS_AND_ATTRIBUTES(0), Some(&mut info), size_of::<SHFILEINFOW>() as u32, SHGFI_TYPENAME) };
    if ok == 0 { String::new() } else { crate::util::from_wide(&info.szTypeName) }
}

/// Start another View with these arguments as an administrator, once Windows has asked. The error
/// code if that came to nothing, `ERROR_CANCELLED` being a no; otherwise 0.
pub fn run_as_admin(hwnd: HWND, mut args: Vec<u16>) -> u32 {
    use windows::Win32::Foundation::GetLastError;
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx};
    let Ok(exe) = std::env::current_exe() else { return 2 };
    let exe = Wide::path(&exe);
    args.push(0);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        // It's done by the time this returns, as the thread it's on ends then; and what goes
        // wrong is said here, not in a box of Windows'.
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        hwnd,
        lpVerb: w!("runas"),
        lpFile: exe.pcwstr(),
        lpParameters: PCWSTR(args.as_ptr()),
        nShow: 1,
        ..Default::default()
    };
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        if ShellExecuteExW(&mut info).is_ok() { 0 } else { GetLastError().0.max(1) }
    }
}

/// Open a file the way double-clicking it in Explorer would.
pub fn open_default(path: &Path) {
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let p = Wide::path(path);
    unsafe {
        ShellExecuteW(None, w!("open"), p.pcwstr(), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

/// Open the form for reporting a problem in the browser, with View's version and Windows' filled
/// in. Whoever is reporting it writes the rest there, and sends it.
pub fn report_problem() {
    open_default(Path::new(&view_core::report::form_url(crate::update::CURRENT, crate::util::windows_name())));
}

// ---- The desktop background ----

/// Make an image file the desktop background on every screen, keeping the way it's fitted.
pub fn set_wallpaper(path: &Path) -> Result<(), String> {
    use windows::Win32::System::Com::CLSCTX_LOCAL_SERVER;
    use windows::Win32::UI::WindowsAndMessaging::{SPI_SETDESKWALLPAPER, SPIF_SENDCHANGE, SPIF_UPDATEINIFILE, SystemParametersInfoW};
    let p = Wide::path(path);
    unsafe {
        if let Ok(wp) = CoCreateInstance::<_, IDesktopWallpaper>(&DesktopWallpaper, None, CLSCTX_LOCAL_SERVER) {
            if wp.SetWallpaper(PCWSTR::null(), p.pcwstr()).is_ok() {
                return Ok(());
            }
        }
        SystemParametersInfoW(SPI_SETDESKWALLPAPER, 0, Some(p.0.as_ptr() as *mut _), SPIF_UPDATEINIFILE | SPIF_SENDCHANGE).map_err(|e| format!("Windows wouldn't set the background: {}", e.message()))
    }
}

// ---- Undoing a delete ----

/// What a Recycle Bin `$I` file says: where the file came from, and when it was deleted.
fn recycled_from(info: &[u8]) -> Option<(PathBuf, u64)> {
    let version = u64::from_le_bytes(info.get(0..8)?.try_into().ok()?);
    let when = u64::from_le_bytes(info.get(16..24)?.try_into().ok()?);
    let units: Vec<u16> = match version {
        1 => info.get(24..24 + 520)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect(),
        2 => {
            let n = u32::from_le_bytes(info.get(24..28)?.try_into().ok()?) as usize;
            info.get(28..28 + n * 2)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect()
        }
        _ => return None,
    };
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    Some((PathBuf::from(String::from_utf16_lossy(&units[..end])), when))
}

/// Put a file deleted to the Recycle Bin back where it was. With `since` (a time as Windows
/// counts it), the first one deleted from there between then and `until`, so that taking back
/// one delete never brings back another's file; with 0, the newest one deleted from there.
/// Never in place of a file that has its name now.
pub fn restore(original: &Path, since: u64, until: u64) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    let root = original.ancestors().last().ok_or("That file's drive isn't there any more.")?;
    let bin = root.join("$Recycle.Bin");
    let wanted: Vec<u16> = original.as_os_str().encode_wide().map(|u| if (b'a' as u16..=b'z' as u16).contains(&u) { u - 32 } else { u }).collect();
    let mut best: Option<(u64, PathBuf, PathBuf)> = None;
    let mut found = 0;
    // Each user's own folder in the bin; others' can't be read, and are skipped.
    for user in std::fs::read_dir(&bin).map_err(|_| "View couldn't find the Recycle Bin on that drive.".to_string())?.flatten() {
        let Ok(files) = std::fs::read_dir(user.path()) else { continue };
        for f in files.flatten() {
            let name = f.file_name().to_string_lossy().into_owned();
            let Some(rest) = name.strip_prefix("$I") else { continue };
            let Ok(info) = std::fs::read(f.path()) else { continue };
            let Some((from, when)) = recycled_from(&info) else { continue };
            let from_upper: Vec<u16> = from.as_os_str().encode_wide().map(|u| if (b'a' as u16..=b'z' as u16).contains(&u) { u - 32 } else { u }).collect();
            if from_upper != wanted {
                continue;
            }
            if when < since || when > until {
                continue;
            }
            let data = user.path().join(format!("$R{rest}"));
            if !data.exists() {
                continue;
            }
            found += 1;
            if best.as_ref().is_none_or(|(t, _, _)| if since > 0 { when < *t } else { when > *t }) {
                best = Some((when, data, f.path()));
            }
        }
    }
    // Two from the same place in the time one delete took: there's no telling which was
    // this delete's, so neither is guessed at.
    if since > 0 && found > 1 {
        return Err("More than one file of that name was deleted then. They're still in the Recycle Bin: take the right one out there.".into());
    }
    let (_, data, info) = best.ok_or("It isn't in the Recycle Bin any more.")?;
    // Windows refuses if the name's been taken, even this instant: nothing is written over.
    crate::fileops::rename_new(&data, original).map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => "There's a file with that name in its folder again.".to_string(),
        _ => format!("Windows wouldn't move it back: {e}"),
    })?;
    let _ = std::fs::remove_file(&info);
    let p = Wide::path(original);
    let b = Wide::path(&data);
    unsafe {
        SHChangeNotify(SHCNE_CREATE, SHCNF_PATHW, Some(p.0.as_ptr() as *const _), None);
        SHChangeNotify(SHCNE_DELETE, SHCNF_PATHW, Some(b.0.as_ptr() as *const _), None);
    }
    Ok(())
}

// ---- Dragging out ----

/// Drag a file out of View into another app or a folder, as Explorer would: it's copied (or
/// linked), never moved, so it's still here afterwards. Returns once it's dropped or let go.
pub fn drag_out(path: &Path) -> bool {
    use windows::Win32::System::Com::IDataObject;
    use windows::Win32::System::Ole::DROPEFFECT_LINK;
    let p = Wide::path(path);
    unsafe {
        let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(p.pcwstr(), None) else { return false };
        let Ok(data) = item.BindToHandler::<_, IDataObject>(None, &BHID_DataObject) else { return false };
        SHDoDragDrop(None, &data, None, DROPEFFECT_COPY | DROPEFFECT_LINK).is_ok()
    }
}

// ---- The file browser's menus ----

/// An app that opens a kind of file, for the "Open with" list.
#[derive(Clone)]
pub struct Handler {
    pub name: String,
    handler: IAssocHandler,
}

impl Handler {
    /// Open a file with this app.
    pub fn open(&self, path: &Path) {
        use windows::Win32::System::Com::IDataObject;
        let p = Wide::path(path);
        unsafe {
            let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(p.pcwstr(), None) else { return };
            let Ok(data) = item.BindToHandler::<_, IDataObject>(None, &BHID_DataObject) else { return };
            let _ = self.handler.Invoke(&data);
        }
    }

    /// What tells this app's icon from another's: where Windows says it is.
    pub fn icon_at(&self) -> Option<(String, i32)> {
        let (mut path, mut index) = (windows::core::PWSTR::null(), 0);
        unsafe {
            self.handler.GetIconLocation(&mut path, &mut index).ok()?;
            let text = path.to_string().unwrap_or_default();
            CoTaskMemFree(Some(path.0 as *const _));
            (!text.is_empty()).then_some((text, index))
        }
    }

    /// The app's icon, `px` pixels square where it has one that size.
    pub fn icon(&self, (path, index): &(String, i32), px: u32) -> Option<view_core::picture::Bitmap> {
        use windows::Win32::Foundation::SIZE;
        use windows::Win32::Graphics::Gdi::DeleteObject;
        use windows::Win32::UI::WindowsAndMessaging::HICON;
        use windows::core::Interface;
        unsafe {
            // An app from the Store keeps a picture rather than an icon, under a name only
            // Windows can follow. Its entry in the list of apps has the icon made from it.
            if path.starts_with('@') {
                let id = self.handler.cast::<IObjectWithAppUserModelID>().ok()?.GetAppID().ok()?;
                let name = format!("shell:AppsFolder\\{}", id.to_string().unwrap_or_default());
                CoTaskMemFree(Some(id.0 as *const _));
                let factory: IShellItemImageFactory = SHCreateItemFromParsingName(Wide::new(&name).pcwstr(), None).ok()?;
                let hbm = factory.GetImage(SIZE { cx: px as i32, cy: px as i32 }, SIIGBF_ICONONLY).ok()?;
                let pixels = hbitmap_pixels(hbm);
                let _ = DeleteObject(hbm.into());
                return pixels;
            }
            let mut icon = HICON::default();
            let got = SHDefExtractIconW(Wide::new(path).pcwstr(), *index, 0, Some(&mut icon), None, px);
            if got.is_err() || icon.is_invalid() { None } else { crate::fileops::icon_pixels(icon) }
        }
    }
}

/// The apps Windows suggests for a file, by its extension: the ones its own "Open with" lists.
pub fn handlers(path: &Path) -> Vec<Handler> {
    let Some(ext) = path.extension().map(|e| format!(".{}", e.to_string_lossy())) else { return Vec::new() };
    let ext = Wide::new(&ext);
    let mut out: Vec<Handler> = Vec::new();
    unsafe {
        let Ok(list) = SHAssocEnumHandlers(ext.pcwstr(), ASSOC_FILTER_RECOMMENDED) else { return out };
        loop {
            let mut one = [None];
            let mut got = 0u32;
            if list.Next(&mut one, Some(&mut got)).is_err() || got == 0 {
                break;
            }
            let Some(handler) = one[0].take() else { break };
            let Ok(name) = handler.GetUIName() else { continue };
            let text = name.to_string().unwrap_or_default();
            CoTaskMemFree(Some(name.0 as *const _));
            if !text.is_empty() && !out.iter().any(|h| h.name == text) {
                out.push(Handler { name: text, handler });
            }
            if out.len() >= 12 {
                break;
            }
        }
    }
    out
}

/// Make a shortcut to a file or folder.
pub fn shortcut(target: &Path, link: &Path) -> Result<(), String> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, IPersistFile};
    use windows::core::Interface;
    let (t, l) = (Wide::path(target), Wide::path(link));
    let said = |e: windows::core::Error| format!("Windows wouldn't make the shortcut: {}", e.message());
    unsafe {
        let made: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(said)?;
        made.SetPath(t.pcwstr()).map_err(said)?;
        if let Some(dir) = target.parent() {
            let _ = made.SetWorkingDirectory(Wide::path(dir).pcwstr());
        }
        made.cast::<IPersistFile>().map_err(said)?.Save(l.pcwstr(), true).map_err(said)
    }
}

/// Turn a photo a quarter turn, in its EXIF Orientation tag: see `save_orientation`.
pub fn rotate(path: &Path, clockwise: bool) -> Result<(), String> {
    use windows::Win32::Foundation::PROPERTYKEY;
    use windows::Win32::UI::Shell::PropertiesSystem::{GPS_DEFAULT, IPropertyStore, SHGetPropertyStoreFromParsingName};
    const ORIENTATION: PROPERTYKEY = PROPERTYKEY { fmtid: windows::core::GUID::from_u128(0x14b81da1_0135_4d31_96d9_6cbfc9671a99), pid: 274 };
    let wide = Wide::new(&path.to_string_lossy());
    let now = unsafe { SHGetPropertyStoreFromParsingName::<_, _, IPropertyStore>(wide.pcwstr(), None, GPS_DEFAULT).and_then(|store| store.GetValue(&ORIENTATION)) }.ok().and_then(|v| u16::try_from(&v).ok()).filter(|v| (1..=8).contains(v)).unwrap_or(1);
    // Each way round, the four ways up follow one another; so do the four mirrored ones.
    let rounds: [[u16; 4]; 2] = [[1, 6, 3, 8], [2, 7, 4, 5]];
    let round = rounds.iter().find(|r| r.contains(&now)).unwrap_or(&rounds[0]);
    let at = round.iter().position(|&v| v == now).unwrap_or(0);
    let next = round[(at + if clockwise { 1 } else { 3 }) % 4];
    save_orientation(path, next).map_err(|e| format!("Windows wouldn't turn it: {}", e.message()))
}

thread_local! {
    /// Windows' own menu for some files, while it's open: it has messages to be handed.
    static SHELL_MENU: std::cell::RefCell<Option<IContextMenu>> = const { std::cell::RefCell::new(None) };
}

/// Windows' own right-click menu for these files, with what other apps have added to it; or
/// with no files, the menu for the folder itself. Returns when it's closed.
pub fn shell_menu(hwnd: HWND, folder: &Path, paths: &[PathBuf], x: i32, y: i32) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_SHIFT};
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, DestroyMenu, SW_SHOWNORMAL, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx};
    unsafe {
        let ids: Vec<*mut ITEMIDLIST> = paths.iter().map(|p| ILCreateFromPathW(Wide::path(p).pcwstr())).filter(|id| !id.is_null()).collect();
        let consts: Vec<*const ITEMIDLIST> = ids.iter().map(|&id| id as *const ITEMIDLIST).collect();
        let shown = (|| {
            let menu: IContextMenu = if consts.is_empty() {
                let item: IShellItem = SHCreateItemFromParsingName(Wide::path(folder).pcwstr(), None).ok()?;
                let folder: IShellFolder = item.BindToHandler(None, &BHID_SFObject).ok()?;
                folder.CreateViewObject(hwnd).ok()?
            } else {
                SHCreateShellItemArrayFromIDLists(&consts).ok()?.BindToHandler(None, &BHID_SFUIObject).ok()?
            };
            let popup = CreatePopupMenu().ok()?;
            let flags = CMF_NORMAL | CMF_EXPLORE | if GetKeyState(VK_SHIFT.0 as i32) < 0 { CMF_EXTENDEDVERBS } else { 0 };
            if menu.QueryContextMenu(popup, 0, 1, 0x7FFF, flags).is_ok() {
                SHELL_MENU.set(Some(menu.clone()));
                let picked = TrackPopupMenuEx(popup, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, x, y, hwnd, None).0;
                SHELL_MENU.set(None);
                if picked > 0 {
                    let verb = (picked - 1) as usize;
                    let info = CMINVOKECOMMANDINFOEX {
                        cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
                        fMask: 0x4000 | 0x2000_0000,
                        hwnd,
                        lpVerb: windows::core::PCSTR(verb as *const u8),
                        lpVerbW: PCWSTR(verb as *const u16),
                        nShow: SW_SHOWNORMAL.0,
                        ptInvoke: windows::Win32::Foundation::POINT { x, y },
                        ..Default::default()
                    };
                    let _ = menu.InvokeCommand(&info as *const _ as *const CMINVOKECOMMANDINFO);
                }
            }
            let _ = DestroyMenu(popup);
            Some(())
        })();
        for id in ids {
            ILFree(Some(id));
        }
        shown.is_some()
    }
}

/// A message for Windows' menu while it's open: the ones its submenus are built and drawn by.
pub fn menu_message(msg: u32, wp: windows::Win32::Foundation::WPARAM, lp: windows::Win32::Foundation::LPARAM) -> Option<windows::Win32::Foundation::LRESULT> {
    use windows::Win32::Foundation::LRESULT;
    use windows::core::Interface;
    SHELL_MENU.with_borrow(|menu| {
        let menu = menu.as_ref()?;
        unsafe {
            if let Ok(m) = menu.cast::<IContextMenu3>() {
                let mut result = LRESULT(0);
                m.HandleMenuMsg2(msg, wp, lp, Some(&mut result)).ok()?;
                Some(result)
            } else {
                menu.cast::<IContextMenu2>().ok()?.HandleMenuMsg(msg, wp, lp).ok()?;
                Some(LRESULT(0))
            }
        }
    })
}

/// What Windows knows about a file beyond its size and date, as it would show it: a picture's
/// size, how long a video runs, when a photo was taken and what with.
pub fn details(path: &Path) -> Vec<(&'static str, String)> {
    use windows::Win32::Foundation::PROPERTYKEY;
    use windows::Win32::UI::Shell::PropertiesSystem::{PDFF_DEFAULT, PSFormatForDisplayAlloc, PSGetPropertyKeyFromName};
    let p = Wide::path(path);
    let mut out = Vec::new();
    unsafe {
        let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem2>(p.pcwstr(), None) else { return out };
        let read = |name: &str| -> Option<String> {
            let mut key = PROPERTYKEY::default();
            PSGetPropertyKeyFromName(Wide::new(name).pcwstr(), &mut key).ok()?;
            let value = item.GetProperty(&key).ok()?;
            if value.is_empty() {
                return None;
            }
            let shown = PSFormatForDisplayAlloc(&key, &value, PDFF_DEFAULT).ok()?;
            let text = shown.to_string().unwrap_or_default();
            CoTaskMemFree(Some(shown.0 as *const _));
            // Windows marks which way dates read with letters that don't show.
            let text: String = text.chars().filter(|c| !matches!(c, '\u{200E}' | '\u{200F}')).collect();
            (!text.trim().is_empty()).then(|| text.trim().to_string())
        };
        if let Some(size) = read("System.Image.Dimensions") {
            out.push(("Dimensions", size));
        } else if let (Some(w), Some(h)) = (read("System.Video.FrameWidth"), read("System.Video.FrameHeight")) {
            out.push(("Dimensions", format!("{w} x {h}")));
        }
        for (label, name) in [
            ("Length", "System.Media.Duration"),
            ("Taken", "System.Photo.DateTaken"),
            ("Camera", "System.Photo.CameraModel"),
            ("Artist", "System.Music.Artist"),
            ("Album", "System.Music.AlbumTitle"),
            ("Pages", "System.Document.PageCount"),
            ("Created", "System.DateCreated"),
        ] {
            if let Some(text) = read(name) {
                out.push((label, text));
            }
        }
    }
    out
}
