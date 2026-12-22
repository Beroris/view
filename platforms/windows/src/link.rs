//! View's windows talking to one another, each a process of its own:
//!
//! - A folder opened from another program goes to a file browser that's already open, which
//!   shows it in a tab.
//! - A viewer asks the browser that opened its file for the order its list is in, so that the
//!   arrows go through the files as they're listed there, and tells it as it closes which file
//!   it ended on.
//!
//! - An Open or Save dialog asks every browser which folders it has open, to list them beside
//!   its own.
//!
//! It's all WM_COPYDATA, a line of text at a time. Anything can send a window one of those, so
//! what arrives is only ever a folder to show, or files to look at: nothing here acts on them.

use crate::util::{self, Wide};
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::*;
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

/// To a browser: show this folder in a tab, or this file in its folder. "D" or "F" and the
/// path; nothing at all to only come forward. Answered 1 if it will.
pub const SHOW: usize = 0x4256_0001;
/// To a browser, from a viewer: did this file come from your list, and what order is that in?
/// The viewer's window, and the file. Answered 1 if so, with a `LIST` to follow.
pub const ASK: usize = 0x4256_0002;
/// To a viewer: the files in the browser's list. The browser's window, "all" or "some" (of the
/// folder, when it's been searched), and the files, a line each.
pub const LIST: usize = 0x4256_0003;
/// To a browser, from a viewer that's closing: its window, and the file it was on.
pub const LEFT: usize = 0x4256_0004;
/// To a browser, from a picker: which folders are open there? The picker's window. Answered 1,
/// with a `FOLDERS` to follow.
pub const OPEN: usize = 0x4256_0005;
/// To a picker: the browser's window, and its folders, a line each, the one showing first.
pub const FOLDERS: usize = 0x4256_0006;

/// Marks a browser that takes all this, with which copy of View it is: the installed one and a
/// portable one keep themselves to themselves.
const MARK: windows::core::PCWSTR = w!("View.Link");

fn which() -> usize {
    static WHICH: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *WHICH.get_or_init(|| {
        let text = util::settings_file().to_string_lossy().to_lowercase();
        // FNV-1a, down to 31 bits: it has to come out the same in another process.
        let hash = text.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3));
        ((hash as usize) & 0x7FFF_FFFF) | 1
    })
}

/// Held by a View that's looking for a browser to hand a folder to, and on until its own can
/// be found if there's none: several started at once then make one window between them.
static OPENING: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// Wait for another View that's starting, though not for long. To be called before looking
/// for a browser, on the thread that will have the window.
pub fn opening() {
    use windows::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};
    let name = Wide::new(&format!("Local\\View.Opening.{:x}", which()));
    unsafe {
        if let Ok(mutex) = CreateMutexW(None, false, name.pcwstr()) {
            if matches!(WaitForSingleObject(mutex, 2000), WAIT_OBJECT_0 | WAIT_ABANDONED) {
                // Let go of by `mark`, or by Windows as this process ends.
                OPENING.store(mutex.0 as isize, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }
}

pub fn mark(hwnd: HWND, on: bool) {
    unsafe {
        if on {
            let _ = SetPropW(hwnd, MARK, Some(HANDLE(which() as *mut _)));
            let mutex = OPENING.swap(0, std::sync::atomic::Ordering::Relaxed);
            if mutex != 0 {
                let _ = windows::Win32::System::Threading::ReleaseMutex(HANDLE(mutex as *mut _));
            }
        } else {
            let _ = RemovePropW(hwnd, MARK);
        }
    }
}

/// The browsers that are open, the one in front first.
pub fn browsers() -> Vec<HWND> {
    let class = Wide::new(crate::files::CLASS);
    let mut out = Vec::new();
    let mut after = None;
    while let Ok(found) = unsafe { FindWindowExW(None, after, class.pcwstr(), None) } {
        if unsafe { GetPropW(found, MARK) }.0 as usize == which() && unsafe { IsWindowVisible(found) }.as_bool() {
            out.push(found);
        }
        after = Some(found);
    }
    out
}

/// Send a line of text, waiting no more than `wait` milliseconds for the answer.
pub fn send(to: HWND, what: usize, text: &str, wait: u32) -> Option<isize> {
    let units: Vec<u16> = text.encode_utf16().collect();
    let data = COPYDATASTRUCT { dwData: what, cbData: (units.len() * 2) as u32, lpData: units.as_ptr() as *mut _ };
    let mut answer = 0usize;
    let sent = unsafe { SendMessageTimeoutW(to, WM_COPYDATA, WPARAM(0), LPARAM(&data as *const _ as isize), SMTO_ABORTIFHUNG, wait, Some(&mut answer)) };
    (sent.0 != 0).then_some(answer as isize)
}

/// What a WM_COPYDATA says, if it's one of these.
pub fn read(lp: LPARAM) -> Option<(usize, String)> {
    let data = unsafe { (lp.0 as *const COPYDATASTRUCT).as_ref() }?;
    let bytes = data.cbData as usize;
    if !(SHOW..=FOLDERS).contains(&data.dwData) || bytes % 2 != 0 || bytes > 64 << 20 || (bytes > 0 && data.lpData.is_null()) {
        return None;
    }
    let units: Vec<u16> = (0..bytes / 2).map(|i| unsafe { (data.lpData as *const u16).add(i).read_unaligned() }).collect();
    Some((data.dwData, String::from_utf16_lossy(&units)))
}

/// Have a browser that's open show `path`, or only come forward. False if there's none that
/// will, and a new one is needed.
pub fn hand_over(path: Option<&Path>) -> bool {
    let text = match path {
        Some(p) => {
            let p = std::path::absolute(p).unwrap_or(p.to_path_buf());
            format!("{}{}", if p.is_file() { 'F' } else { 'D' }, p.display())
        }
        None => String::new(),
    };
    browsers().into_iter().any(|there| {
        let mut process = 0;
        unsafe {
            GetWindowThreadProcessId(there, Some(&mut process));
            let _ = AllowSetForegroundWindow(process);
        }
        if send(there, SHOW, &text, 1500) != Some(1) {
            return false;
        }
        unsafe {
            if IsIconic(there).as_bool() {
                let _ = ShowWindow(there, SW_RESTORE);
            }
            let _ = SetForegroundWindow(there);
        }
        true
    })
}

/// A viewer's question to the browsers, about the file it's on: the browser that opened it
/// answers, and sends its list. That browser, if there is one.
pub fn ask(viewer: HWND, path: &Path) -> Option<HWND> {
    let text = format!("{}\n{}", viewer.0 as isize, path.display());
    browsers().into_iter().find(|&b| send(b, ASK, &text, 200) == Some(1))
}

/// Ask every browser for the folders it has open. The answers come as they come: nothing waits
/// for them, so one that's busy holds nobody up.
pub fn ask_folders(picker: HWND) {
    let picker = picker.0 as isize;
    let _ = std::thread::Builder::new().name("open folders".into()).spawn(move || {
        for browser in browsers() {
            send(browser, OPEN, &format!("{picker}\n"), 500);
        }
    });
}

/// The two halves of a message that starts with a window.
pub fn from_window(text: &str) -> Option<(isize, &str)> {
    let (window, rest) = text.split_once('\n')?;
    Some((window.parse().ok()?, rest))
}

/// A `LIST`: which browser it's from, whether it's the whole folder, and the files.
pub fn list(text: &str) -> Option<(isize, bool, Vec<PathBuf>)> {
    let (window, rest) = from_window(text)?;
    let (all, files) = rest.split_once('\n')?;
    Some((window, all == "all", files.split('\n').filter(|f| !f.is_empty() && !f.contains('\0')).map(PathBuf::from).collect()))
}
