// The Windows app. Included by main.rs, which is all there is of this crate on other systems.

mod app;
mod cmd;
mod copying;
mod doc;
mod editing;
mod editor;
mod explorer;
mod fileops;
mod files;
mod folderwatch;
mod search;
mod filetypes;
mod gfx;
mod inuse;
mod journal;
mod link;
mod media;
mod menu;
mod model;
mod ocr;
mod pasted;
mod pdf;
mod pick;
mod rich;
mod saving;
mod popup;
mod shell;
mod shellwin;
mod spacebar;
mod system;
mod text;
mod thumbs;
mod trim;
mod theme;
mod ui;
mod update;
mod util;
mod wic;
mod words;
mod worker;

use std::path::PathBuf;
use util::{Wide, trace};
use view_core::cache::Quality;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx};
use windows::Win32::UI::WindowsAndMessaging::*;

fn main() {
    // First, before anything can have Windows load one.
    system::only_system_dlls();
    trace("start");
    // `--admin <folder> --back <folders> --forward <folders>`: the window "Open as administrator" brings up. Only ever a window of
    // its own on that folder: nothing is handed to or taken from the Views already open. Read
    // before the rest, which can't take a name that isn't proper text.
    let mut given = std::env::args_os().skip(1);
    if given.next().is_some_and(|a| a == "--admin") {
        util::set_admin_window();
        let _running = unsafe { windows::Win32::System::Threading::CreateMutexW(None, false, windows::core::w!("Local\\View.Running")) };
        let settings = view_core::settings::Settings::load(&util::settings_file());
        std::process::exit(files::run_admin(given, settings, files::begin_device()));
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--quit") {
        // Setup goes by this: 3 means someone has said to keep a window open.
        if !quit_all() {
            std::process::exit(3);
        }
        return;
    }
    // From the installer: tell Windows about the file types View opens, or forget them again.
    if args.iter().any(|a| a == "--register") {
        filetypes::register(view_core::settings::Settings::load(&util::settings_file()).file_icons);
        return;
    }
    // `--folders on` or `off`: have Windows open folders in this View, or give them back to
    // File Explorer. What the switch in the file browser's settings does.
    if let Some(i) = args.iter().position(|a| a == "--folders") {
        filetypes::take_folders(args.get(i + 1).is_some_and(|a| a == "on"));
        return;
    }
    // `--win-e on` or `off`: the same for Win+E.
    if let Some(i) = args.iter().position(|a| a == "--win-e") {
        filetypes::take_win_e(args.get(i + 1).is_some_and(|a| a == "on"));
        return;
    }
    // `--picker on` or `off`: have other programs' Open and Save dialogs shown by this View,
    // or give them back to Windows. What the switch in the file browser's settings does.
    if let Some(i) = args.iter().position(|a| a == "--picker") {
        filetypes::take_dialogs(args.get(i + 1).is_some_and(|a| a == "on"));
        return;
    }
    if args.iter().any(|a| a == "--unregister") {
        filetypes::unregister();
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--decode-bench") {
        std::process::exit(bench::decode(&args[i + 1..]));
    }
    if let Some(i) = args.iter().position(|a| a == "--selection-test") {
        // Development aid: what Space preview would show for an Explorer window.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let hwnd = windows::Win32::Foundation::HWND(args.get(i + 1).and_then(|h| h.parse::<isize>().ok()).unwrap_or(0) as *mut _);
        let t = std::time::Instant::now();
        let found = explorer::selected_file(hwnd);
        let _ = std::fs::write(std::env::temp_dir().join("view-bench.txt"), format!("{found:?} in {:.1} ms
", t.elapsed().as_secs_f64() * 1000.0));
        return;
    }
    if args.iter().any(|a| a == "--space-preview") {
        std::process::exit(spacebar::run());
    }
    // The helper that catches folders File Explorer opened anyway, while View opens folders.
    if args.iter().any(|a| a == "--folder-watch") {
        std::process::exit(folderwatch::run());
    }
    // `--pick <request>`: another program's Open or Save dialog, shown by the file browser.
    // The program is waiting on how this ends: see `files_pick.rs`.
    if let Some(i) = args.iter().position(|a| a == "--pick") {
        let _running = unsafe { windows::Win32::System::Threading::CreateMutexW(None, false, windows::core::w!("Local\\View.Running")) };
        let request = args.get(i + 1).map(PathBuf::from).unwrap_or_default();
        std::process::exit(files::pick(&request, view_core::settings::Settings::load(&util::settings_file())));
    }
    // `--peek <explorer window> <file> [<beside it>...]`: the Space preview, started by the helper.
    let peek = args.iter().position(|a| a == "--peek").and_then(|i| args.get(i + 1)).and_then(|h| h.parse::<isize>().ok()).map(|h| windows::Win32::Foundation::HWND(h as *mut _));
    // `--pane <browser window>`: the file browser's preview pane, a window inside the browser's
    // own, shown the way the Space preview shows a file.
    let pane = args.iter().position(|a| a == "--pane").and_then(|i| args.get(i + 1)).and_then(|h| h.parse::<isize>().ok()).map(|h| windows::Win32::Foundation::HWND(h as *mut _));
    let peek = pane.or(peek);
    // Held for as long as any View runs (several can), so the installer can tell when the last one
    // has gone after asking them to quit. Deliberately never closed.
    let _running = unsafe { windows::Win32::System::Threading::CreateMutexW(None, false, windows::core::w!("Local\\View.Running")) };
    let fullscreen = args.iter().any(|a| a == "--fullscreen");
    let path = match peek {
        Some(_) => args.iter().skip_while(|a| *a != "--peek").nth(2).map(PathBuf::from),
        None => args.iter().enumerate().find(|(i, a)| !a.starts_with("--") && (*i == 0 || args[i - 1] != "--at")).map(|(_, a)| PathBuf::from(a)),
    };

    let settings = view_core::settings::Settings::load(&util::settings_file());
    // One browser window, with folders opened from elsewhere as tabs in it, unless it's to be a
    // window each. `--new-window` is View's own "New window".
    let one = !settings.files.new_windows && !args.iter().any(|a| a == "--new-window" || a == update::UPDATED_ARG);
    // `--folder <what>`: Windows opening a folder, when View is what opens them. Windows calls
    // more things folders than are on a disk (This PC, Control Panel, the Recycle Bin): those
    // are File Explorer's still.
    if let Some(i) = args.iter().position(|a| a == "--folder") {
        let asked = args.get(i + 1).cloned().unwrap_or_default();
        let dir = filetypes::folder_asked(&asked);
        if dir.is_dir() {
            // Spelled the one way, so a file asked for in it later is known to be in it.
            let dir = std::path::absolute(&dir).unwrap_or(dir);
            if one {
                link::opening();
            }
            // With a window for each, or one on it already among several, that's the one.
            let open = link::browsers().len();
            if one && open == 1 && link::hand_over(Some(&dir)) {
                return;
            }
            // Most often a new window is needed: what it takes longest over starts now, while
            // the windows there are get asked after.
            let device = files::begin_device();
            // A browser window already on it comes forward, as File Explorer's would. Windows
            // keeps the list of what's open on what and is slow to ask, so it isn't for nothing.
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
                if let Some(there) = files::any_open().then(|| shellwin::showing(&dir)).flatten().filter(|&w| files::is_browser(w)) {
                    if IsIconic(there).as_bool() {
                        let _ = ShowWindow(there, SW_RESTORE);
                    }
                    let _ = SetForegroundWindow(there);
                    // Not to end in the middle of loading a driver.
                    let _ = device.join();
                    return;
                }
            }
            trace("no window on it yet");
            if one && open > 1 && link::hand_over(Some(&dir)) {
                let _ = device.join();
                return;
            }
            std::process::exit(files::run(Some(dir), settings, device));
        }
        filetypes::hand_to_explorer(&asked);
        return;
    }
    // The file browser: asked for, handed a folder rather than a file, or nothing in particular
    // (the exe started by itself). It's what View is; the viewer is for looking at a file.
    let viewer = args.iter().any(|a| a == "--viewer");
    if peek.is_none() && pane.is_none() && (args.iter().any(|a| a == "--files") || (path.is_none() && !viewer) || path.as_deref().is_some_and(|p| p.is_dir())) {
        if one {
            link::opening();
        }
        if one && link::hand_over(path.as_deref()) {
            return;
        }
        std::process::exit(files::run(path, settings, files::begin_device()));
    }
    // Everything from here on is the viewer, which is an app of its own on the taskbar.
    util::taskbar_process(util::Taskbar::Viewer);
    // A model, a document, text or a font: shown the way the preview shows them, in a window of
    // its own. The main window is for pictures and what plays.
    let standalone = peek.is_none() && path.as_deref().is_some_and(app::shows_on_its_own);
    let peek = if standalone { Some(windows::Win32::Foundation::HWND(std::ptr::null_mut())) } else { peek };

    // Start the slow parts at once, side by side: decoding the image and loading the GPU driver.
    let (rect, _) = app::initial_rect(&settings);
    let screen = app::monitor_size(&rect);
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(2, 4) - 1;
    let pool = worker::Pool::new(threads.max(2));
    if let Some(p) = &path {
        let p = std::path::absolute(p).unwrap_or(p.clone());
        let pixels = screen.0 as u64 * screen.1 as u64;
        if !app::is_media(&p) && !standalone {
            pool.submit(worker::Job { path: p, task: worker::Task::Decode(Quality::Screen), priority: 0, screen, max_pixels: pixels, ahead: false });
        }
    }
    let d3d = std::thread::Builder::new().name("gpu".into()).spawn(gfx::create_d3d).expect("thread");

    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        // OLE too, for dragging files out of the window.
        let _ = windows::Win32::System::Ole::OleInitialize(None);
    }
    let at = args.iter().position(|a| a == "--at").and_then(|i| args.get(i + 1)).and_then(|t| t.parse::<f64>().ok());
    let updated = args.iter().any(|a| a == update::UPDATED_ARG);
    // After the file the preview is for, the ones either side of it.
    let beside: Vec<PathBuf> = args.iter().skip_while(|a| *a != "--peek").skip(3).map(PathBuf::from).collect();
    let start = app::Start { beside, path: path.filter(|_| pane.is_none()), settings, pool, screen, d3d, fullscreen, peek, at, updated, standalone, pane: pane.is_some() };
    if app::create(start).is_none() {
        return;
    }
    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// Close every View window, the Space preview and the helpers, and wait (up to a few seconds)
/// for them to go. A file browser with a copy, say, to finish is given as long as that takes,
/// up to half an hour, and so is a question about changes that aren't saved: whoever asked is about
/// to replace or remove View, which can't be done under it. False if a window with a file in it is still open.
fn quit_all() -> bool {
    let classes = [app::CLASS, app::FILE_CLASS, files::CLASS, spacebar::PEEK_CLASS, spacebar::CLASS, folderwatch::CLASS];
    let mut asked: Vec<HWND> = Vec::new();
    // How many turns it's been since anything was asked or being worked on.
    let mut idle = 0;
    for _ in 0..18_000 {
        let found: Vec<(&str, HWND)> = classes.iter().flat_map(|class| windows_of(class).into_iter().map(|w| (*class, w))).collect();
        if found.is_empty() {
            return true;
        }
        let asking = |w: HWND| !unsafe { GetPropW(w, app::ASKING) }.is_invalid();
        idle = if files::any_finishing() || found.iter().any(|(_, w)| asking(*w)) { 0 } else { idle + 1 };
        if idle > 50 {
            break;
        }
        for (class, hwnd) in found {
            // A window with a file in it is asked once: it may have a question to put, and
            // asking again would bring that back after every answer. One that has a question up
            // already is asked after that's answered.
            if class == app::FILE_CLASS || class == app::CLASS {
                if asked.contains(&hwnd) || asking(hwnd) {
                    continue;
                }
                asked.push(hwnd);
                idle = 0;
            }
            unsafe {
                let _ = SetPropW(hwnd, update::QUITTING, Some(windows::Win32::Foundation::HANDLE(1 as *mut _)));
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    windows_of(app::FILE_CLASS).is_empty() && windows_of(app::CLASS).is_empty()
}

fn windows_of(class: &str) -> Vec<HWND> {
    let class = Wide::new(class);
    let mut found = Vec::new();
    while let Ok(next) = unsafe { FindWindowExW(None, found.last().copied(), class.pcwstr(), None) } {
        found.push(next);
    }
    found
}

/// Timing decodes from the command line, for measuring: `view.exe --decode-bench <file>...`.
mod bench {
    use crate::wic::{Request, Wic};
    use std::sync::atomic::AtomicBool;
    use std::time::Instant;

    pub fn decode(files: &[String]) -> i32 {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let Some(wic) = Wic::new() else { return 2 };
        let mut out = String::new();
        let cancel = AtomicBool::new(false);
        for f in files {
            let path = std::path::Path::new(f);
            for (name, req) in [
                ("screen", Request { max_width: 2560, max_height: 1440, max_pixels: 2560 * 1440, slack: 2.25, background: false, still: false, ahead: false }),
                ("full", Request { max_width: 0, max_height: 0, max_pixels: 268_435_456, slack: 1.0, background: false, still: false, ahead: false }),
            ] {
                let mut best = f64::MAX;
                let mut size = (0, 0);
                let mut err = None;
                for _ in 0..5 {
                    let t = Instant::now();
                    match crate::worker::decode(Some(&wic), path, req, &cancel) {
                        Ok(p) => size = (p.frames[0].bitmap.width, p.frames[0].bitmap.height),
                        Err(e) => err = Some(e.message()),
                    }
                    best = best.min(t.elapsed().as_secs_f64() * 1000.0);
                }
                match err {
                    Some(e) => out.push_str(&format!("{f}\t{name}\tERROR {e}\n")),
                    None => out.push_str(&format!("{f}\t{name}\t{}x{}\t{best:.1} ms\n", size.0, size.1)),
                }
            }
        }
        let _ = std::fs::write(std::env::temp_dir().join("view-bench.txt"), &out);
        0
    }
}
