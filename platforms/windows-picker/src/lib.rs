//! Windows' Open and Save dialogs, handed to View.
//!
//! A program that wants a file asks Windows for its dialog by name (`FileOpenDialog` or
//! `FileSaveDialog`), and Windows loads whichever library is registered under that name into
//! the program. When "Use View for Open and Save dialogs" is on, that's this one.
//!
//! It runs inside other people's programs, so it does as little as it can and trusts nothing:
//!
//! - Every dialog made here has Windows' own dialog inside it. Whatever the program asks of
//!   this one is asked of that one too, so at any moment Windows' dialog is set up and ready
//!   to be shown instead.
//! - Only showing is different. View is started (`view.exe --pick`) with what was asked for,
//!   and what's picked there is handed back as the dialog's result.
//! - Windows' dialog is shown after all when the program has put controls of its own in the
//!   dialog (View has nowhere to draw them), when the switch has been turned off, when View
//!   can't be found or started, or when anything here goes wrong.
//!
//! What's asked of View, and what it answers, are two small text files: a line for each thing,
//! `name=value`. See `ask` here and `files_pick.rs` in View.

#![cfg(windows)]
#![allow(non_snake_case, clippy::not_unsafe_ptr_arg_deref)]

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::{CoTaskMemFree, IBindCtx, IClassFactory, IClassFactory_Impl};
use windows::Win32::System::LibraryLoader::{GetModuleFileNameW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::System::SystemInformation::{GetSystemDirectoryW, GetTickCount64};
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled};
use windows::Win32::UI::Shell::Common::{COMDLG_FILTERSPEC, ITEMIDLIST};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyDescriptionList, IPropertyStore};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

/// Where View says whether dialogs are its own, and which copy of it shows them.
const KEY: PCWSTR = w!("Software\\View\\Picker");

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn from_wide(units: &[u16]) -> String {
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}

/// Text Windows handed over, which may be nothing.
fn text(s: &PCWSTR) -> String {
    if s.is_null() { String::new() } else { unsafe { s.to_string() }.unwrap_or_default() }
}

fn setting(name: PCWSTR) -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut size = (buf.len() * 2) as u32;
    unsafe { RegGetValueW(HKEY_CURRENT_USER, KEY, name, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut c_void), Some(&mut size)) }.ok().ok()?;
    Some(from_wide(&buf)).filter(|s| !s.is_empty())
}

/// The program this is loaded in.
fn host() -> PathBuf {
    let mut buf = [0u16; 1024];
    let n = unsafe { GetModuleFileNameW(None, &mut buf) } as usize;
    PathBuf::from(String::from_utf16_lossy(&buf[..n.min(buf.len())]))
}

/// The View to show dialogs with, if they're View's to show: the switch is on, and that copy
/// is still there.
fn view() -> Option<PathBuf> {
    // A build for testing can be pointed at a copy of View without the switch.
    #[cfg(debug_assertions)]
    if let Some(exe) = std::env::var_os("VIEW_PICK_EXE") {
        return Some(PathBuf::from(exe));
    }
    if setting(w!("On")).as_deref() != Some("1") {
        return None;
    }
    let exe = PathBuf::from(setting(w!("Exe"))?);
    (exe.is_file() && !boxed_in()).then_some(exe)
}

/// Whether this program is one Windows keeps boxed in (an app from the Store): it can't
/// start View, or hand it anything, and has Windows' dialog.
fn boxed_in() -> bool {
    use windows::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TokenIsAppContainer};
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return true;
        }
        let (mut boxed, mut size) = (0u32, 0u32);
        let known = GetTokenInformation(token, TokenIsAppContainer, Some(&mut boxed as *mut u32 as *mut c_void), 4, &mut size).is_ok();
        let _ = CloseHandle(token);
        !known || boxed != 0
    }
}

/// A file or folder as Windows hands them about. One that isn't there yet (a name to save
/// under) is made from its path alone.
fn item(path: &str) -> Option<IShellItem> {
    let w = wide(path);
    unsafe {
        if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(w.as_ptr()), None::<&IBindCtx>) {
            return Some(item);
        }
        let list = SHSimpleIDListFromPath(PCWSTR(w.as_ptr()));
        if list.is_null() {
            return None;
        }
        let item = SHCreateItemFromIDList::<IShellItem>(list).ok();
        CoTaskMemFree(Some(list as *const c_void));
        item
    }
}

/// Where on a disk one of those is.
fn path_of(item: &IShellItem) -> Option<String> {
    unsafe {
        let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const c_void));
        path.filter(|p| !p.is_empty())
    }
}

fn several(items: &[IShellItem]) -> Result<IShellItemArray> {
    unsafe {
        let lists: Vec<*mut ITEMIDLIST> = items.iter().filter_map(|i| SHGetIDListFromObject(i).ok()).collect();
        let given: Vec<*const ITEMIDLIST> = lists.iter().map(|&p| p as *const ITEMIDLIST).collect();
        let array = if given.is_empty() { Err(E_FAIL.into()) } else { SHCreateShellItemArrayFromIDLists(&given) };
        for p in lists {
            CoTaskMemFree(Some(p as *const c_void));
        }
        array
    }
}

/// Windows' own dialog, made by its own library directly: asked for by name, it would be
/// this one again.
fn real(save: bool) -> Result<IFileDialog> {
    type Get = unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;
    unsafe {
        let mut dir = [0u16; 300];
        let n = GetSystemDirectoryW(Some(&mut dir)) as usize;
        let lib = LoadLibraryW(PCWSTR(wide(&format!("{}\\comdlg32.dll", String::from_utf16_lossy(&dir[..n.min(dir.len())]))).as_ptr()))?;
        let get: Get = std::mem::transmute(GetProcAddress(lib, s!("DllGetClassObject")).ok_or_else(|| Error::from(E_FAIL))?);
        let mut factory = std::ptr::null_mut();
        get(if save { &FileSaveDialog } else { &FileOpenDialog }, &IClassFactory::IID, &mut factory).ok()?;
        let factory = IClassFactory::from_raw(factory);
        factory.CreateInstance::<_, IFileDialog>(None)
    }
}

/// What came of asking View.
enum Asked {
    /// View couldn't be asked, or didn't answer: Windows' dialog is shown.
    Unable,
    Cancelled,
    /// The program closed the dialog itself, with this as the result.
    Closed(HRESULT),
    /// These paths, and the file type chosen (counted from one).
    Picked(Vec<String>, u32),
}

struct State {
    save: bool,
    /// Windows' own dialog, kept set up the same as this one.
    real: IFileDialog,
    real2: Option<IFileDialog2>,
    custom: Option<IFileDialogCustomize>,
    /// The file types to choose between: what each is called, and its patterns.
    types: RefCell<Vec<(String, String)>>,
    kind: Cell<u32>,
    title: RefCell<String>,
    ok: RefCell<String>,
    label: RefCell<String>,
    ext: RefCell<String>,
    /// The folder the program said to open in, whatever was open last.
    folder: RefCell<Option<String>>,
    events: RefCell<Vec<(u32, IFileDialogEvents)>>,
    /// The program has put controls of its own in the dialog.
    customised: Cell<bool>,
    /// What was picked in View.
    results: RefCell<Vec<IShellItem>>,
    /// View's process, while it's up.
    child: Cell<isize>,
    closed: Cell<Option<HRESULT>>,
}

impl State {
    fn new(save: bool, real: IFileDialog) -> State {
        State {
            save,
            real2: real.cast().ok(),
            custom: real.cast().ok(),
            real,
            types: RefCell::default(),
            kind: Cell::new(1),
            title: RefCell::default(),
            ok: RefCell::default(),
            label: RefCell::default(),
            ext: RefCell::default(),
            folder: RefCell::default(),
            events: RefCell::default(),
            customised: Cell::new(false),
            results: RefCell::default(),
            child: Cell::new(0),
            closed: Cell::new(None),
        }
    }

    fn custom(&self) -> Result<&IFileDialogCustomize> {
        self.customised.set(true);
        self.custom.as_ref().ok_or_else(|| E_NOINTERFACE.into())
    }

    fn show(&self, me: &IFileDialog, owner: HWND) -> Result<()> {
        self.results.borrow_mut().clear();
        self.closed.set(None);
        let asked = if self.customised.get() { None } else { view() };
        let Some(exe) = asked else { return unsafe { self.real.Show(Some(owner)) } };
        // Anything unexpected here is no reason for the program to go without its dialog.
        let shown = catch_unwind(AssertUnwindSafe(|| self.show_in_view(&exe, me, owner)));
        match shown {
            Ok(Some(result)) => result,
            _ => {
                self.results.borrow_mut().clear();
                unsafe { self.real.Show(Some(owner)) }
            }
        }
    }

    /// None if Windows' dialog should be shown after all.
    fn show_in_view(&self, exe: &Path, me: &IFileDialog, owner: HWND) -> Option<Result<()>> {
        let mut again: Option<(String, String)> = None;
        loop {
            match self.ask(exe, owner, again.take()) {
                Asked::Unable => return None,
                Asked::Cancelled => return Some(Err(HRESULT::from_win32(ERROR_CANCELLED.0).into())),
                Asked::Closed(hr) => return Some(hr.ok()),
                Asked::Picked(paths, kind) => {
                    let items: Vec<IShellItem> = paths.iter().filter_map(|p| item(p)).collect();
                    if items.is_empty() || items.len() != paths.len() {
                        return None;
                    }
                    let first = Path::new(&paths[0]);
                    let name = first.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let parent = first.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
                    unsafe {
                        // Windows' dialog is told too, so what the program asks next (the
                        // type chosen, the name typed, the folder) has the same answers.
                        if kind > 0 {
                            self.kind.set(kind);
                            let _ = self.real.SetFileTypeIndex(kind);
                        }
                        let _ = self.real.SetFileName(PCWSTR(wide(&name).as_ptr()));
                        if let Some(folder) = item(&parent) {
                            let _ = self.real.SetFolder(&folder);
                        }
                    }
                    *self.results.borrow_mut() = items;
                    // The program gets its say, as it would with Windows' dialog: it may
                    // turn the choice down, and then the user is asked again.
                    let listening: Vec<IFileDialogEvents> = self.events.borrow().iter().map(|(_, e)| e.clone()).collect();
                    let refused = listening.iter().any(|e| unsafe { (Interface::vtable(e).OnFileOk)(Interface::as_raw(e), Interface::as_raw(me)) } == S_FALSE);
                    if !refused {
                        return Some(Ok(()));
                    }
                    self.results.borrow_mut().clear();
                    again = Some((parent, name));
                }
            }
        }
    }

    /// Start View on what's wanted and wait for its answer, with the program's window out of
    /// use meanwhile, as it is under a dialog of its own. `again` is where to start when the
    /// program turned down what was picked last time: that folder, and that name.
    fn ask(&self, exe: &Path, owner: HWND, again: Option<(String, String)>) -> Asked {
        let one_line = |s: &str| s.replace(['\r', '\n'], " ");
        let options = unsafe { self.real.GetOptions() }.unwrap_or_default();
        let has = |o: FILEOPENDIALOGOPTIONS| options.0 & o.0 != 0;
        let root = if owner.is_invalid() { owner } else { unsafe { GetAncestor(owner, GA_ROOT) } };
        let temp = std::env::temp_dir();
        let stamp = format!("{}-{}", std::process::id(), unsafe { GetTickCount64() });
        let (request, answer) = (temp.join(format!("view-pick-{stamp}.txt")), temp.join(format!("view-pick-{stamp}-out.txt")));

        let mut ask = String::from("version=1\n");
        let mut say = |name: &str, value: &str| {
            if !value.is_empty() {
                ask.push_str(&format!("{name}={}\n", one_line(value)));
            }
        };
        say("mode", if has(FOS_PICKFOLDERS) { "folder" } else if self.save { "save" } else { "open" });
        say("multi", if has(FOS_ALLOWMULTISELECT) && !self.save { "1" } else { "" });
        say("overwrite", if has(FOS_OVERWRITEPROMPT) { "1" } else { "" });
        say("mustexist", if has(FOS_FILEMUSTEXIST) { "1" } else { "" });
        say("owner", &(root.0 as isize).to_string());
        say("app", &host().file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
        say("title", &self.title.borrow());
        say("ok", &self.ok.borrow());
        say("label", &self.label.borrow());
        say("ext", &self.ext.borrow());
        say("type", &self.kind.get().to_string());
        for (name, spec) in self.types.borrow().iter() {
            say("filter", &format!("{}\t{}", one_line(name).replace('\t', " "), spec));
        }
        // Where to start: where the program said, else wherever Windows' dialog would have.
        let (folder, name) = match again {
            Some((folder, name)) => (Some(folder), name),
            None => {
                let name = unsafe { self.real.GetFileName() }.ok().map(|n| unsafe {
                    let name = n.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(n.0 as *const c_void));
                    name
                });
                (self.folder.borrow().clone(), name.unwrap_or_default())
            }
        };
        say("folder", folder.as_deref().unwrap_or_default());
        say("fallback", &unsafe { self.real.GetFolder() }.ok().and_then(|f| path_of(&f)).unwrap_or_default());
        say("name", &name);
        say("out", &answer.to_string_lossy());
        // Set by View if it's done with here but has a copy, say, to finish before it ends.
        let free_name = format!("Local\\View.Pick.{stamp}");
        let free = unsafe { CreateEventW(None, true, false, PCWSTR(wide(&free_name).as_ptr())) }.unwrap_or_default();
        if !free.is_invalid() {
            say("free", &free_name);
        }
        let _free = Closing(free);
        if std::fs::write(&request, ask).is_err() {
            return Asked::Unable;
        }

        let mut command = wide(&format!("\"{}\" --pick \"{}\"", exe.display(), request.display()));
        let startup = STARTUPINFOW { cb: size_of::<STARTUPINFOW>() as u32, ..Default::default() };
        let mut started = PROCESS_INFORMATION::default();
        if unsafe { CreateProcessW(None, Some(PWSTR(command.as_mut_ptr())), None, None, false, PROCESS_CREATION_FLAGS(0), None, None, &startup, &mut started) }.is_err() {
            let _ = std::fs::remove_file(&request);
            return Asked::Unable;
        }
        // The program's window is out of use while View is up, and afterwards is as it was:
        // some programs put their own window out of use around a dialog themselves.
        let usable = !root.is_invalid() && unsafe { IsWindowEnabled(root) }.as_bool();
        unsafe {
            let _ = CloseHandle(started.hThread);
            let _ = AllowSetForegroundWindow(started.dwProcessId);
            if usable {
                let _ = EnableWindow(root, false);
            }
        }
        self.child.set(started.hProcess.0 as isize);
        let waited = wait(started.hProcess, free, started.dwProcessId);
        self.child.set(0);
        let mut code = 2u32;
        unsafe {
            let _ = GetExitCodeProcess(started.hProcess, &mut code);
            let _ = CloseHandle(started.hProcess);
            if !root.is_invalid() {
                // View gave the window back as it closed, to leave it in front. One that was
                // out of use before goes back to being so.
                let _ = EnableWindow(root, usable);
                if usable {
                    let _ = SetForegroundWindow(root);
                }
            }
        }
        let quit = matches!(waited, Waited::Quit);
        if matches!(waited, Waited::Stuck) {
            let _ = std::fs::remove_file(&request);
            let _ = std::fs::remove_file(&answer);
            return Asked::Unable;
        }
        let answered = std::fs::read_to_string(&answer).unwrap_or_default();
        if matches!(waited, Waited::Freed) {
            code = if answered.is_empty() { 1 } else { 0 };
        }
        let _ = std::fs::remove_file(&request);
        let _ = std::fs::remove_file(&answer);
        if let Some(hr) = self.closed.take() {
            return Asked::Closed(hr);
        }
        if quit || code == 1 {
            return Asked::Cancelled;
        }
        let mut lines = answered.lines();
        if code != 0 || lines.next() != Some("ok") {
            return Asked::Unable;
        }
        let kind = lines.next().and_then(|l| l.strip_prefix("type=")).and_then(|n| n.parse().ok()).unwrap_or(0);
        let paths: Vec<String> = lines.filter(|l| !l.is_empty()).map(str::to_string).collect();
        if paths.is_empty() { Asked::Unable } else { Asked::Picked(paths, kind) }
    }

    fn close(&self, hr: HRESULT) -> Result<()> {
        let child = self.child.get();
        if child != 0 {
            self.closed.set(Some(hr));
            unsafe {
                let _ = TerminateProcess(HANDLE(child as *mut c_void), 3);
            }
            return Ok(());
        }
        unsafe { self.real.Close(hr) }
    }

    fn result(&self) -> Result<IShellItem> {
        match self.results.borrow().first() {
            Some(item) => Ok(item.clone()),
            None => unsafe { self.real.GetResult() },
        }
    }
}

/// A handle, closed when it's done with.
struct Closing(HANDLE);

impl Drop for Closing {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// How waiting for View ended.
enum Waited {
    /// View closed, having been answered or not.
    Closed,
    /// View's window closed, and the process has work of its own to finish.
    Freed,
    /// The program was told to quit meanwhile.
    Quit,
    /// View never put a window up.
    Stuck,
}

/// How long View has to put its window up. It takes a fraction of a second; a View that
/// hasn't managed in this long isn't going to, and the program mustn't be left waiting on it
/// with its own window out of use.
const PATIENCE_MS: u64 = 15_000;

/// Wait for View to finish, letting the program's own messages through meanwhile so that it
/// goes on drawing itself.
fn wait(process: HANDLE, free: HANDLE, pid: u32) -> Waited {
    let both = [process, free];
    let handles = if free.is_invalid() { &both[..1] } else { &both[..] };
    let messages = WAIT_EVENT(WAIT_OBJECT_0.0 + handles.len() as u32);
    let started = unsafe { GetTickCount64() };
    let mut up = false;
    loop {
        let woken = unsafe { MsgWaitForMultipleObjects(Some(handles), false, if up { INFINITE } else { 250 }, QS_ALLINPUT) };
        if woken == WAIT_OBJECT_0 || woken == WAIT_FAILED {
            return Waited::Closed;
        }
        if woken != messages && woken != WAIT_TIMEOUT {
            return Waited::Freed;
        }
        let mut msg = MSG::default();
        while woken != WAIT_TIMEOUT && unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            if msg.message == WM_QUIT {
                // The program's to act on, once it's back in its own loop.
                unsafe {
                    let _ = TerminateProcess(process, 3);
                    PostQuitMessage(msg.wParam.0 as i32);
                }
                return Waited::Quit;
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if !up {
            up = has_window(pid);
            if !up && unsafe { GetTickCount64() } - started > PATIENCE_MS {
                unsafe {
                    let _ = TerminateProcess(process, 3);
                }
                return Waited::Stuck;
            }
        }
    }
}

/// Whether a process has a window on screen.
fn has_window(pid: u32) -> bool {
    extern "system" fn each(hwnd: HWND, found: LPARAM) -> BOOL {
        let found = unsafe { &mut *(found.0 as *mut (u32, bool)) };
        let mut owner = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut owner)) };
        if owner == found.0 && unsafe { IsWindowVisible(hwnd) }.as_bool() {
            found.1 = true;
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut found = (pid, false);
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut found as *mut (u32, bool) as isize));
    }
    found.1
}

/// Everything the two dialogs have in common, which is nearly everything: asked of Windows'
/// dialog as it's asked, with a note kept of what View will need.
macro_rules! dialog {
    ($imp:ident, $main:ident) => {
        impl IModalWindow_Impl for $imp {
            fn Show(&self, owner: HWND) -> Result<()> {
                let me: IFileDialog = self.to_interface::<$main>().cast()?;
                self.state.show(&me, owner)
            }
        }

        impl IFileDialog_Impl for $imp {
            fn SetFileTypes(&self, count: u32, specs: *const COMDLG_FILTERSPEC) -> Result<()> {
                if specs.is_null() {
                    return Err(E_INVALIDARG.into());
                }
                let specs = unsafe { std::slice::from_raw_parts(specs, count as usize) };
                unsafe { self.state.real.SetFileTypes(specs) }?;
                *self.state.types.borrow_mut() = specs.iter().map(|s| (text(&s.pszName), text(&s.pszSpec))).collect();
                Ok(())
            }
            fn SetFileTypeIndex(&self, index: u32) -> Result<()> {
                self.state.kind.set(index.max(1));
                unsafe { self.state.real.SetFileTypeIndex(index) }
            }
            fn GetFileTypeIndex(&self) -> Result<u32> {
                unsafe { self.state.real.GetFileTypeIndex() }
            }
            fn Advise(&self, events: Ref<IFileDialogEvents>) -> Result<u32> {
                let cookie = unsafe { self.state.real.Advise(events.as_ref()) }?;
                if let Some(events) = events.as_ref() {
                    self.state.events.borrow_mut().push((cookie, events.clone()));
                }
                Ok(cookie)
            }
            fn Unadvise(&self, cookie: u32) -> Result<()> {
                self.state.events.borrow_mut().retain(|(c, _)| *c != cookie);
                unsafe { self.state.real.Unadvise(cookie) }
            }
            fn SetOptions(&self, options: FILEOPENDIALOGOPTIONS) -> Result<()> {
                unsafe { self.state.real.SetOptions(options) }
            }
            fn GetOptions(&self) -> Result<FILEOPENDIALOGOPTIONS> {
                unsafe { self.state.real.GetOptions() }
            }
            fn SetDefaultFolder(&self, folder: Ref<IShellItem>) -> Result<()> {
                unsafe { self.state.real.SetDefaultFolder(folder.as_ref()) }
            }
            fn SetFolder(&self, folder: Ref<IShellItem>) -> Result<()> {
                *self.state.folder.borrow_mut() = folder.as_ref().and_then(path_of);
                unsafe { self.state.real.SetFolder(folder.as_ref()) }
            }
            fn GetFolder(&self) -> Result<IShellItem> {
                unsafe { self.state.real.GetFolder() }
            }
            fn GetCurrentSelection(&self) -> Result<IShellItem> {
                match self.state.results.borrow().first() {
                    Some(item) => Ok(item.clone()),
                    None => unsafe { self.state.real.GetCurrentSelection() },
                }
            }
            fn SetFileName(&self, name: &PCWSTR) -> Result<()> {
                unsafe { self.state.real.SetFileName(*name) }
            }
            fn GetFileName(&self) -> Result<PWSTR> {
                unsafe { self.state.real.GetFileName() }
            }
            fn SetTitle(&self, title: &PCWSTR) -> Result<()> {
                *self.state.title.borrow_mut() = text(title);
                unsafe { self.state.real.SetTitle(*title) }
            }
            fn SetOkButtonLabel(&self, label: &PCWSTR) -> Result<()> {
                *self.state.ok.borrow_mut() = text(label);
                unsafe { self.state.real.SetOkButtonLabel(*label) }
            }
            fn SetFileNameLabel(&self, label: &PCWSTR) -> Result<()> {
                *self.state.label.borrow_mut() = text(label);
                unsafe { self.state.real.SetFileNameLabel(*label) }
            }
            fn GetResult(&self) -> Result<IShellItem> {
                self.state.result()
            }
            fn AddPlace(&self, place: Ref<IShellItem>, at: FDAP) -> Result<()> {
                unsafe { self.state.real.AddPlace(place.as_ref(), at) }
            }
            fn SetDefaultExtension(&self, ext: &PCWSTR) -> Result<()> {
                *self.state.ext.borrow_mut() = text(ext);
                unsafe { self.state.real.SetDefaultExtension(*ext) }
            }
            fn Close(&self, hr: HRESULT) -> Result<()> {
                self.state.close(hr)
            }
            fn SetClientGuid(&self, guid: *const GUID) -> Result<()> {
                unsafe { self.state.real.SetClientGuid(guid) }
            }
            fn ClearClientData(&self) -> Result<()> {
                unsafe { self.state.real.ClearClientData() }
            }
            fn SetFilter(&self, filter: Ref<IShellItemFilter>) -> Result<()> {
                unsafe { self.state.real.SetFilter(filter.as_ref()) }
            }
        }

        impl IFileDialog2_Impl for $imp {
            fn SetCancelButtonLabel(&self, label: &PCWSTR) -> Result<()> {
                match &self.state.real2 {
                    Some(real) => unsafe { real.SetCancelButtonLabel(*label) },
                    None => Err(E_NOTIMPL.into()),
                }
            }
            fn SetNavigationRoot(&self, root: Ref<IShellItem>) -> Result<()> {
                match &self.state.real2 {
                    Some(real) => unsafe { real.SetNavigationRoot(root.as_ref()) },
                    None => Err(E_NOTIMPL.into()),
                }
            }
        }

        // Controls of the program's own. They're given to Windows' dialog, which is the one
        // that will be shown: View has nowhere to put them.
        impl IFileDialogCustomize_Impl for $imp {
            fn EnableOpenDropDown(&self, id: u32) -> Result<()> {
                unsafe { self.state.custom()?.EnableOpenDropDown(id) }
            }
            fn AddMenu(&self, id: u32, label: &PCWSTR) -> Result<()> {
                unsafe { self.state.custom()?.AddMenu(id, *label) }
            }
            fn AddPushButton(&self, id: u32, label: &PCWSTR) -> Result<()> {
                unsafe { self.state.custom()?.AddPushButton(id, *label) }
            }
            fn AddComboBox(&self, id: u32) -> Result<()> {
                unsafe { self.state.custom()?.AddComboBox(id) }
            }
            fn AddRadioButtonList(&self, id: u32) -> Result<()> {
                unsafe { self.state.custom()?.AddRadioButtonList(id) }
            }
            fn AddCheckButton(&self, id: u32, label: &PCWSTR, checked: BOOL) -> Result<()> {
                unsafe { self.state.custom()?.AddCheckButton(id, *label, checked.as_bool()) }
            }
            fn AddEditBox(&self, id: u32, text: &PCWSTR) -> Result<()> {
                unsafe { self.state.custom()?.AddEditBox(id, *text) }
            }
            fn AddSeparator(&self, id: u32) -> Result<()> {
                unsafe { self.state.custom()?.AddSeparator(id) }
            }
            fn AddText(&self, id: u32, text: &PCWSTR) -> Result<()> {
                unsafe { self.state.custom()?.AddText(id, *text) }
            }
            fn SetControlLabel(&self, id: u32, label: &PCWSTR) -> Result<()> {
                unsafe { self.state.custom()?.SetControlLabel(id, *label) }
            }
            fn GetControlState(&self, id: u32) -> Result<CDCONTROLSTATEF> {
                unsafe { self.state.custom()?.GetControlState(id) }
            }
            fn SetControlState(&self, id: u32, state: CDCONTROLSTATEF) -> Result<()> {
                unsafe { self.state.custom()?.SetControlState(id, state) }
            }
            fn GetEditBoxText(&self, id: u32) -> Result<*mut u16> {
                unsafe { self.state.custom()?.GetEditBoxText(id) }
            }
            fn SetEditBoxText(&self, id: u32, text: &PCWSTR) -> Result<()> {
                unsafe { self.state.custom()?.SetEditBoxText(id, *text) }
            }
            fn GetCheckButtonState(&self, id: u32) -> Result<BOOL> {
                unsafe { self.state.custom()?.GetCheckButtonState(id) }
            }
            fn SetCheckButtonState(&self, id: u32, checked: BOOL) -> Result<()> {
                unsafe { self.state.custom()?.SetCheckButtonState(id, checked.as_bool()) }
            }
            fn AddControlItem(&self, id: u32, item: u32, label: &PCWSTR) -> Result<()> {
                unsafe { self.state.custom()?.AddControlItem(id, item, *label) }
            }
            fn RemoveControlItem(&self, id: u32, item: u32) -> Result<()> {
                unsafe { self.state.custom()?.RemoveControlItem(id, item) }
            }
            fn RemoveAllControlItems(&self, id: u32) -> Result<()> {
                unsafe { self.state.custom()?.RemoveAllControlItems(id) }
            }
            fn GetControlItemState(&self, id: u32, item: u32) -> Result<CDCONTROLSTATEF> {
                unsafe { self.state.custom()?.GetControlItemState(id, item) }
            }
            fn SetControlItemState(&self, id: u32, item: u32, state: CDCONTROLSTATEF) -> Result<()> {
                unsafe { self.state.custom()?.SetControlItemState(id, item, state) }
            }
            fn GetSelectedControlItem(&self, id: u32) -> Result<u32> {
                unsafe { self.state.custom()?.GetSelectedControlItem(id) }
            }
            fn SetSelectedControlItem(&self, id: u32, item: u32) -> Result<()> {
                unsafe { self.state.custom()?.SetSelectedControlItem(id, item) }
            }
            fn StartVisualGroup(&self, id: u32, label: &PCWSTR) -> Result<()> {
                unsafe { self.state.custom()?.StartVisualGroup(id, *label) }
            }
            fn EndVisualGroup(&self) -> Result<()> {
                unsafe { self.state.custom()?.EndVisualGroup() }
            }
            fn MakeProminent(&self, id: u32) -> Result<()> {
                unsafe { self.state.custom()?.MakeProminent(id) }
            }
            fn SetControlItemText(&self, id: u32, item: u32, label: &PCWSTR) -> Result<()> {
                unsafe { self.state.custom()?.SetControlItemText(id, item, *label) }
            }
        }
    };
}

#[implement(IFileOpenDialog, IFileDialog2, IFileDialogCustomize)]
struct OpenDialog {
    state: State,
    real: Option<IFileOpenDialog>,
}

#[implement(IFileSaveDialog, IFileDialog2, IFileDialogCustomize)]
struct SaveDialog {
    state: State,
    real: Option<IFileSaveDialog>,
}

dialog!(OpenDialog_Impl, IFileOpenDialog);
dialog!(SaveDialog_Impl, IFileSaveDialog);

impl IFileOpenDialog_Impl for OpenDialog_Impl {
    fn GetResults(&self) -> Result<IShellItemArray> {
        let picked = self.state.results.borrow();
        if !picked.is_empty() {
            return several(&picked);
        }
        match &self.real {
            Some(real) => unsafe { real.GetResults() },
            None => Err(E_FAIL.into()),
        }
    }
    fn GetSelectedItems(&self) -> Result<IShellItemArray> {
        let picked = self.state.results.borrow();
        if !picked.is_empty() {
            return several(&picked);
        }
        match &self.real {
            Some(real) => unsafe { real.GetSelectedItems() },
            None => Err(E_FAIL.into()),
        }
    }
}

impl SaveDialog_Impl {
    fn real(&self) -> Result<&IFileSaveDialog> {
        self.real.as_ref().ok_or_else(|| E_NOTIMPL.into())
    }
}

impl IFileSaveDialog_Impl for SaveDialog_Impl {
    fn SetSaveAsItem(&self, item: Ref<IShellItem>) -> Result<()> {
        // A file to save over: its folder is where to start. Its name Windows' dialog keeps.
        if let Some(parent) = item.as_ref().and_then(path_of).and_then(|p| Path::new(&p).parent().map(|d| d.to_string_lossy().into_owned())) {
            *self.state.folder.borrow_mut() = Some(parent);
        }
        unsafe { self.real()?.SetSaveAsItem(item.as_ref()) }
    }
    fn SetProperties(&self, store: Ref<IPropertyStore>) -> Result<()> {
        unsafe { self.real()?.SetProperties(store.as_ref()) }
    }
    fn SetCollectedProperties(&self, list: Ref<IPropertyDescriptionList>, append: BOOL) -> Result<()> {
        unsafe { self.real()?.SetCollectedProperties(list.as_ref(), append.as_bool()) }
    }
    fn GetProperties(&self) -> Result<IPropertyStore> {
        unsafe { self.real()?.GetProperties() }
    }
    fn ApplyProperties(&self, item: Ref<IShellItem>, store: Ref<IPropertyStore>, hwnd: HWND, sink: Ref<IFileOperationProgressSink>) -> Result<()> {
        unsafe { self.real()?.ApplyProperties(item.as_ref(), store.as_ref(), hwnd, sink.as_ref()) }
    }
}

#[implement(IClassFactory)]
struct Factory {
    save: bool,
}

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(&self, outer: Ref<IUnknown>, iid: *const GUID, object: *mut *mut c_void) -> Result<()> {
        if object.is_null() || iid.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe { *object = std::ptr::null_mut() };
        if outer.is_some() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let real = real(self.save)?;
        let made: IUnknown = if self.save {
            IFileSaveDialog::from(SaveDialog { real: real.cast().ok(), state: State::new(true, real) }).into()
        } else {
            IFileOpenDialog::from(OpenDialog { real: real.cast().ok(), state: State::new(false, real) }).into()
        };
        unsafe { made.query(iid, object).ok() }
    }

    fn LockServer(&self, _: BOOL) -> Result<()> {
        Ok(())
    }
}

/// Windows asking for one of the two dialogs.
#[unsafe(no_mangle)]
pub extern "system" fn DllGetClassObject(class: *const GUID, iid: *const GUID, object: *mut *mut c_void) -> HRESULT {
    if class.is_null() || iid.is_null() || object.is_null() {
        return E_POINTER;
    }
    unsafe {
        *object = std::ptr::null_mut();
        let save = match *class {
            c if c == FileOpenDialog => false,
            c if c == FileSaveDialog => true,
            _ => return CLASS_E_CLASSNOTAVAILABLE,
        };
        let factory: IClassFactory = Factory { save }.into();
        factory.query(iid, object)
    }
}

/// Never: a dialog made here may still be in a program's hands.
#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    S_FALSE
}
