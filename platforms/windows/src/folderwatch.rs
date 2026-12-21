//! Folders File Explorer opened anyway: `view.exe --folder-watch`, a small helper that runs
//! while View is what opens folders.
//!
//! Telling Windows that View opens folders covers everything that asks Windows to open one,
//! "Show in folder" included. A program that starts `explorer.exe` itself, with a folder or
//! with `/select,` and a file, asks nobody: File Explorer shows what it's handed. Nothing
//! short of replacing `explorer.exe` gets in before that, so this comes in after: it sees the
//! new File Explorer window, and if that's showing a folder on a disk it closes it and opens
//! View on the same folder, with the same file picked out.
//!
//! Left to File Explorer: what isn't a folder on a disk (This PC, Control Panel, a search),
//! windows with several tabs, windows that were already open, and a window opened from another
//! File Explorer window, which is someone who chose to be there.
//!
//! It learns of windows from Windows' own notice to taskbars, a message for each window that
//! opens, so it costs nothing in between.

use crate::explorer::{self, Showing};
use crate::util::{Wide, trace};
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::Input::KeyboardAndMouse::{INPUT, INPUT_MOUSE, SendInput};
use windows::Win32::UI::Shell::{ILCreateFromPathW, ILFindLastID, ILFree, SHOpenFolderAndSelectItems};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

pub const CLASS: &str = "View.FolderWatch";

/// From Windows' notices to taskbars: a window opened, and a window came to the front (two
/// kinds, the second for one that covers the whole screen).
const WINDOW_CREATED: usize = 1;
const WINDOW_ACTIVATED: usize = 4;
const WINDOW_ACTIVATED_RUDE: usize = 0x8004;

const TIMER: usize = 1;
/// How often a window being dealt with is looked at, in milliseconds.
const STEP: u32 = 25;
/// How long a new window gets to say what it's showing.
const ASK_FOR: u64 = 3000;
/// How long after a folder shows a file may still be picked out in it: `/select,` does that
/// once the folder has been read.
const PICK_FOR: u64 = 250;
/// How long a window gets to close.
const CLOSE_FOR: u64 = 2000;

/// The number Windows gave its notices, different on every run.
static NOTICE: AtomicU32 = AtomicU32::new(0);

enum Stage {
    /// Not yet known what it's showing.
    Asking,
    /// A folder on a disk: out of sight, and watched a moment longer for a file picked out.
    Hidden { dir: PathBuf, at: u64 },
    /// Told to close. View opens when it has.
    Closing { dir: PathBuf, picked: Vec<PathBuf>, at: u64 },
}

struct Case {
    window: HWND,
    since: u64,
    stage: Stage,
}

#[derive(Default)]
struct Watch {
    cases: Vec<Case>,
    /// The window in front, and the one in front before it.
    front: isize,
    before: isize,
}

thread_local! {
    static WATCH: RefCell<Watch> = RefCell::new(Watch::default());
}

/// Whether there's anything to do: View opens folders. A copy that isn't the one Windows was
/// told about does nothing, except a test build asked to.
fn on() -> bool {
    crate::filetypes::folders_ours() || (cfg!(debug_assertions) && std::env::var_os("VIEW_WATCH_TEST").is_some())
}

/// Whether the helper is running.
pub fn running() -> bool {
    unsafe { FindWindowW(Wide::new(CLASS).pcwstr(), None) }.is_ok()
}

/// Start the helper, if it isn't running.
pub fn start() {
    if running() {
        return;
    }
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).arg("--folder-watch").spawn();
    }
}

/// End the helper, if it's running.
pub fn stop() {
    if let Ok(window) = unsafe { FindWindowW(Wide::new(CLASS).pcwstr(), None) } {
        unsafe {
            let _ = PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

/// Run the helper until it's told to quit. Returns the exit code.
pub fn run() -> i32 {
    // One is plenty.
    let _single = unsafe { windows::Win32::System::Threading::CreateMutexW(None, true, w!("Local\\View.FolderWatch")) };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS || !on() {
        return 0;
    }
    let _running = unsafe { windows::Win32::System::Threading::CreateMutexW(None, false, w!("Local\\View.Running")) };
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
    }
    let class = Wide::new(CLASS);
    let Ok(instance) = (unsafe { windows::Win32::System::LibraryLoader::GetModuleHandleW(None) }) else { return 1 };
    let wc = WNDCLASSEXW { cbSize: size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: Some(proc), hInstance: instance.into(), lpszClassName: class.pcwstr(), ..Default::default() };
    unsafe { RegisterClassExW(&wc) };
    // Never shown; a top-level window rather than a message-only one, which is what Windows
    // sends its notices to and what `--quit` can find.
    let Ok(host) = (unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), class.pcwstr(), w!("View folders"), WS_POPUP, 0, 0, 0, 0, None, None, Some(instance.into()), None) }) else { return 1 };
    unsafe {
        NOTICE.store(RegisterWindowMessageW(w!("SHELLHOOK")), Ordering::Release);
        if !RegisterShellHookWindow(host).as_bool() {
            return 1;
        }
    }
    trace("folder watch ready");
    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
    }
    0
}

extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER if wp.0 == TIMER => {
            let idle = WATCH.with_borrow_mut(step);
            if idle {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER);
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            unsafe {
                let _ = DeregisterShellHookWindow(hwnd);
                // A window that was put out of sight is the user's still.
                WATCH.with_borrow_mut(|watch| {
                    for case in watch.cases.drain(..) {
                        if !matches!(case.stage, Stage::Asking) {
                            let _ = ShowWindowAsync(case.window, SW_SHOW);
                        }
                    }
                });
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ if msg != 0 && msg == NOTICE.load(Ordering::Acquire) => {
            let window = lp.0;
            match wp.0 {
                WINDOW_ACTIVATED | WINDOW_ACTIVATED_RUDE => WATCH.with_borrow_mut(|watch| {
                    if watch.front != window {
                        watch.before = watch.front;
                        watch.front = window;
                    }
                }),
                WINDOW_CREATED => {
                    if WATCH.with_borrow_mut(|watch| opened(watch, HWND(window as *mut _))) {
                        unsafe { SetTimer(Some(hwnd), TIMER, STEP, None) };
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// A window opened somewhere. Whether it's one to look into.
fn opened(watch: &mut Watch, window: HWND) -> bool {
    if explorer::class_of(window) != "CabinetWClass" || !on() {
        return false;
    }
    // Opened from File Explorer itself (Ctrl+N, "Open in new window"): the one in front as it
    // opened was File Explorer's too.
    let from = if watch.front == window.0 as isize { watch.before } else { watch.front };
    if from != 0 && from != window.0 as isize && explorer::class_of(HWND(from as *mut _)) == "CabinetWClass" {
        trace("folder watch: opened from File Explorer, left alone");
        return false;
    }
    trace("folder watch: a File Explorer window");
    watch.cases.push(Case { window, since: now(), stage: Stage::Asking });
    true
}

fn now() -> u64 {
    unsafe { GetTickCount64() }
}

/// Move every window being dealt with along. Whether there's none left.
fn step(watch: &mut Watch) -> bool {
    let now = now();
    watch.cases.retain_mut(|case| {
        let there = unsafe { IsWindow(Some(case.window)) }.as_bool();
        match &case.stage {
            Stage::Asking => {
                if !there || now - case.since > ASK_FOR {
                    return false;
                }
                match explorer::showing(case.window) {
                    Showing::NotYet => true,
                    Showing::Other => {
                        trace("folder watch: not a folder on a disk, left alone");
                        false
                    }
                    Showing::Folder(dir) => {
                        if !dir.is_dir() {
                            return false;
                        }
                        trace(&format!("folder watch: {}", dir.display()));
                        unsafe {
                            let _ = ShowWindowAsync(case.window, SW_HIDE);
                        }
                        // Counted from here, not from when the window was asked: it can take
                        // a while to answer.
                        case.stage = Stage::Hidden { dir, at: self::now() };
                        true
                    }
                }
            }
            Stage::Hidden { dir, at } => {
                if !there {
                    return false;
                }
                let picked = explorer::selection(case.window);
                if picked.is_empty() && now.saturating_sub(*at) < PICK_FOR {
                    return true;
                }
                trace(&format!("folder watch: {} picked out", picked.len()));
                unsafe {
                    let _ = PostMessageW(Some(case.window), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                case.stage = Stage::Closing { dir: dir.clone(), picked, at: now };
                true
            }
            Stage::Closing { dir, picked, at } => {
                if !there {
                    trace("folder watch: closed");
                    open(dir.clone(), picked.clone());
                    return false;
                }
                if now.saturating_sub(*at) > CLOSE_FOR {
                    // It won't go: better seen than left open where nobody can find it.
                    unsafe {
                        let _ = ShowWindowAsync(case.window, SW_SHOW);
                    }
                    return false;
                }
                true
            }
        }
    });
    watch.cases.is_empty()
}

/// Open `dir` in View, with `picked` picked out. On a thread of its own: Windows can take its
/// time over this, and other windows may be opening meanwhile.
fn open(dir: PathBuf, picked: Vec<PathBuf>) {
    let _ = std::thread::Builder::new().name("open".into()).spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        // Windows keeps a program in the background from putting a window in front of the one
        // being used, unless it was the last to get input. An empty mouse event counts, and
        // then View's window may come forward as File Explorer's would have.
        let nothing = INPUT { r#type: INPUT_MOUSE, ..Default::default() };
        SendInput(&[nothing], size_of::<INPUT>() as i32);
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let mut shown = false;
        if !picked.is_empty() {
            // Asked of Windows, which finds View's window on the folder or opens one, and has
            // it pick the files out.
            let folder = ILCreateFromPathW(Wide::path(&dir).pcwstr());
            let whole: Vec<_> = picked.iter().map(|p| ILCreateFromPathW(Wide::path(p).pcwstr())).filter(|p| !p.is_null()).collect();
            let items: Vec<_> = whole.iter().map(|&p| ILFindLastID(p) as *const _).collect();
            if !folder.is_null() && !items.is_empty() {
                shown = SHOpenFolderAndSelectItems(folder, Some(&items), 0).is_ok();
            }
            for p in whole {
                ILFree(Some(p));
            }
            if !folder.is_null() {
                ILFree(Some(folder));
            }
        }
        if !shown {
            if let Ok(exe) = std::env::current_exe() {
                let _ = std::process::Command::new(exe).arg("--folder").arg(&dir).spawn();
            }
        }
        trace("folder watch: opened in View");
        CoUninitialize();
    });
}
