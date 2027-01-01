//! Small helpers: wide strings, where settings live, the machine's memory.

use std::path::{Path, PathBuf};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::core::{PCWSTR, w};

/// A NUL-terminated UTF-16 copy of `s`.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn wide_path(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

/// Keeps a wide string alive for as long as the `PCWSTR` is used.
pub struct Wide(pub Vec<u16>);

impl Wide {
    pub fn new(s: &str) -> Wide {
        Wide(wide(s))
    }
    pub fn path(p: &Path) -> Wide {
        Wide(wide_path(p))
    }
    pub fn pcwstr(&self) -> PCWSTR {
        PCWSTR(self.0.as_ptr())
    }
}

/// UTF-16 up to the first NUL, as a String.
pub fn from_wide(units: &[u16]) -> String {
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}

/// Whether this copy is the portable one: its file name says so, as in `View-1.0.0-Portable.exe`.
pub fn is_portable() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.file_stem().map(|s| s.to_string_lossy().to_ascii_lowercase()))
        .is_some_and(|stem| stem.contains("portable"))
}

/// Which Windows this is, such as "Windows 11 (build 26200)". Looked up once.
pub fn windows_name() -> &'static str {
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(|| {
        let mut text = [0u16; 16];
        let mut size = std::mem::size_of_val(&text) as u32;
        let key = w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion");
        let read = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, key, w!("CurrentBuildNumber"), RRF_RT_REG_SZ, None, Some(text.as_mut_ptr() as *mut _), Some(&mut size)) };
        view_core::report::windows_name(read.is_ok().then(|| from_wide(&text)).and_then(|build| build.parse().ok()))
    })
}

static ADMIN_WINDOW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether this is the window "Open as administrator" brings up, which is careful about what
/// it starts.
pub fn admin_window() -> bool {
    ADMIN_WINDOW.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn set_admin_window() {
    ADMIN_WINDOW.store(elevated(), std::sync::atomic::Ordering::Relaxed);
}

/// Whether this process has an administrator's rights.
pub fn elevated() -> bool {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    static ELEVATED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ELEVATED.get_or_init(|| unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let (mut out, mut len) = (TOKEN_ELEVATION::default(), 0);
        let ok = GetTokenInformation(token, TokenElevation, Some(&mut out as *mut _ as *mut _), size_of::<TOKEN_ELEVATION>() as u32, &mut len).is_ok();
        let _ = CloseHandle(token);
        ok && out.TokenIsElevated != 0
    })
}

/// Whether this folder would refuse the user as an administrator too, going by its permissions.
/// False wherever that can't be told for sure: they can't be read, they have conditions in them,
/// or the user isn't one.
pub fn shut_to_admins(dir: &Path) -> bool {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::*;
    use windows::Win32::Storage::FileSystem::{FILE_ALL_ACCESS, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_LIST_DIRECTORY};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    /// Closed when it's let go of.
    struct Open(HANDLE);
    impl Drop for Open {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
    // A link's own permissions say nothing of the folder it leads to.
    if !std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) {
        return false;
    }
    let ask = || unsafe {
        let what = (OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION).0;
        // As long as permissions can be. In eights of bytes, for them to lie straight in memory.
        let mut room = vec![0u64; 16 * 1024];
        let rules = PSECURITY_DESCRIPTOR(room.as_mut_ptr() as *mut _);
        let mut len = 0;
        // Not by opening the folder, which takes more rights than reading its permissions does.
        GetFileSecurityW(Wide::path(dir).pcwstr(), what, Some(rules), (room.len() * 8) as u32, &mut len).ok().ok()?;
        let (mut there, mut defaulted, mut list) = (windows::core::BOOL(0), windows::core::BOOL(0), std::ptr::null_mut());
        GetSecurityDescriptorDacl(rules, &mut there, &mut list, &mut defaulted).ok()?;
        // Plain yeses and noes only (0 and 1). A rule with a condition can hang on things that
        // aren't known here.
        for i in 0..list.as_ref()?.AceCount as u32 {
            let mut rule = std::ptr::null_mut();
            GetAce(list, i, &mut rule).ok()?;
            if (*(rule as *const ACE_HEADER)).AceType > 1 {
                return None;
            }
        }

        // An administrator's programs run without those rights until Windows has asked. What
        // they'd be with them can be looked at, though not used.
        let mut mine = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut mine).ok()?;
        let mine = Open(mine);
        let mut full = TOKEN_LINKED_TOKEN::default();
        GetTokenInformation(mine.0, TokenLinkedToken, Some(&mut full as *mut _ as *mut _), size_of::<TOKEN_LINKED_TOKEN>() as u32, &mut len).ok()?;
        let full = Open(full.LinkedToken);
        let mut admins = [0u64; 9];
        let sid = PSID(admins.as_mut_ptr() as *mut _);
        let mut size = size_of_val(&admins) as u32;
        CreateWellKnownSid(WinBuiltinAdministratorsSid, None, Some(sid), &mut size).ok()?;
        let mut is_admin = windows::core::BOOL(0);
        CheckTokenMembership(Some(full.0), sid, &mut is_admin).ok()?;
        if !is_admin.as_bool() {
            return None;
        }

        let kinds = GENERIC_MAPPING { GenericRead: FILE_GENERIC_READ.0, GenericWrite: FILE_GENERIC_WRITE.0, GenericExecute: FILE_GENERIC_EXECUTE.0, GenericAll: FILE_ALL_ACCESS.0 };
        let mut used = [0u64; 32];
        let mut size = size_of_val(&used) as u32;
        let (mut granted, mut yes) = (0, windows::core::BOOL(0));
        AccessCheck(rules, full.0, FILE_LIST_DIRECTORY.0, &kinds, Some(used.as_mut_ptr() as *mut _), &mut size, &mut granted, &mut yes).ok()?;
        Some(!yes.as_bool())
    };
    ask().unwrap_or(false)
}

/// A path as one argument on a command line. A path can't have a quote in it, but one that
/// ends in a backslash (`C:\`) would take the closing quote for a letter: that's doubled.
pub fn quoted(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    let (quote, slash) = (b'"' as u16, b'\\' as u16);
    let units: Vec<u16> = path.as_os_str().encode_wide().filter(|&u| u != quote).collect();
    let ends = units.iter().rev().take_while(|&&u| u == slash).count();
    let mut out = vec![quote];
    out.extend(units);
    out.extend(std::iter::repeat_n(slash, ends));
    out.push(quote);
    out
}

/// Where settings live. The portable copy keeps them in a "View settings" folder beside itself.
pub fn settings_dir() -> PathBuf {
    if is_portable() {
        if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.join("View settings"))) {
            return dir;
        }
    }
    std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("View")
}

pub fn settings_file() -> PathBuf {
    settings_dir().join("settings.json")
}

/// Where videos were left off, when the user asked for that to be remembered.
pub fn positions_file() -> PathBuf {
    settings_dir().join("positions.json")
}

/// Installed physical memory, in bytes.
pub fn total_memory() -> u64 {
    let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    if unsafe { GlobalMemoryStatusEx(&mut m) }.is_ok() { m.ullTotalPhys } else { 4 << 30 }
}

/// Memory free right now, in bytes.
pub fn available_memory() -> u64 {
    let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    if unsafe { GlobalMemoryStatusEx(&mut m) }.is_ok() { m.ullAvailPhys } else { 1 << 30 }
}

/// The main display's refresh rate, in frames a second. 60 if Windows won't say.
pub fn refresh_rate() -> f64 {
    use windows::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW};
    let mut mode = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
    let ok = unsafe { EnumDisplaySettingsW(PCWSTR::null(), ENUM_CURRENT_SETTINGS, &mut mode) }.as_bool();
    if ok && mode.dmDisplayFrequency > 1 { mode.dmDisplayFrequency as f64 } else { 60.0 }
}

/// Whether timings are being logged, for callers whose message costs something to put together.
pub fn tracing() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VIEW_TRACE").is_some())
}

/// Logs timings to `%TEMP%\view-trace.txt` when `VIEW_TRACE` is set. Off otherwise, and free.
pub fn trace(what: &str) {
    use std::sync::OnceLock;
    use std::time::Instant;
    static START: OnceLock<Option<Instant>> = OnceLock::new();
    let Some(start) = START.get_or_init(|| std::env::var_os("VIEW_TRACE").map(|_| process_start().unwrap_or_else(Instant::now))) else {
        return;
    };
    // The clock and the process too, so that windows that work together can be read side by side.
    let clock = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |t| t.as_secs_f64() * 1000.0);
    let line = format!("{:>8.2} ms  {}  @{} {clock:.2}\n", start.elapsed().as_secs_f64() * 1000.0, what, std::process::id());
    let path = std::env::temp_dir().join("view-trace.txt");
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(line.as_bytes());
    }
}

/// When the process started, as an `Instant`, so traces count the loader's time too.
fn process_start() -> Option<std::time::Instant> {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let (mut created, mut exit, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut created, &mut exit, &mut kernel, &mut user) }.ok()?;
    let now = unsafe { GetSystemTimePreciseAsFileTime() };
    let as_u64 = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
    let ago = as_u64(now).checked_sub(as_u64(created))?;
    std::time::Instant::now().checked_sub(std::time::Duration::from_nanos(ago * 100))
}

/// Seconds since 1970 as the date and time here: year, month, day, hour, minute. For the dates
/// in archives that keep them as UTC.
pub fn local_stamp(secs: i64) -> Option<(u16, u8, u8, u8, u8)> {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    let ticks = u64::try_from(secs.checked_add(11_644_473_600)?.checked_mul(10_000_000)?).ok()?;
    let ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    unsafe {
        FileTimeToSystemTime(&ft, &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).ok()?;
    }
    Some((local.wYear, local.wMonth as u8, local.wDay as u8, local.wHour as u8, local.wMinute as u8))
}

/// A file time in the user's own date and time format, in local time: "12/11/2026 22:40".
pub fn local_time(t: std::time::SystemTime) -> String {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::Globalization::{DATE_SHORTDATE, GetDateFormatEx, GetTimeFormatEx, TIME_NOSECONDS};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    let Ok(since) = t.duration_since(std::time::UNIX_EPOCH) else { return String::new() };
    let ticks = since.as_nanos() as u64 / 100 + 116_444_736_000_000_000;
    let ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    unsafe {
        if FileTimeToSystemTime(&ft, &mut utc).is_err() || SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_err() {
            return String::new();
        }
        let mut date = [0u16; 64];
        let mut time = [0u16; 64];
        GetDateFormatEx(PCWSTR::null(), DATE_SHORTDATE, Some(&local), PCWSTR::null(), Some(&mut date), PCWSTR::null());
        GetTimeFormatEx(PCWSTR::null(), TIME_NOSECONDS, Some(&local), PCWSTR::null(), Some(&mut time));
        format!("{} {}", from_wide(&date), from_wide(&time))
    }
}

/// View is two apps to the taskbar: the viewer, under the eye, and the file browser, under the
/// folder. Each kind of window stacks with its own kind.
///
/// Every window says which it is. One that didn't would be put by Windows with whichever
/// shortcut or pin of `view.exe` it found, and a pinned browser is one: a file opened from
/// the browser would then stack under the folder with it.
#[derive(Clone, Copy)]
pub enum Taskbar {
    Viewer,
    Files,
}

impl Taskbar {
    /// The app's ID. The installer's shortcuts, which open the browser, carry the browser's ID
    /// and its icon: the taskbar shows the icon of the shortcut it matches to an ID, over the
    /// one the window gives.
    fn id(self) -> &'static str {
        match self {
            Taskbar::Viewer => "Beroris.View",
            Taskbar::Files => "Beroris.View.Files",
        }
    }
}

/// Say which app this process's windows are, for those that don't say themselves: the boxes
/// Windows puts up for it, and anything else with a taskbar button.
pub fn taskbar_process(app: Taskbar) {
    unsafe {
        let _ = windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(Wide::new(app.id()).pcwstr());
    }
}

/// Say which app a window is, with the icon its taskbar button has however the taskbar groups
/// its buttons, and what pinning the button pins. `on` false takes it off again, as Windows
/// asks before the window goes.
pub fn taskbar_identity(hwnd: windows::Win32::Foundation::HWND, app: Taskbar, on: bool) {
    use windows::Win32::Foundation::PROPERTYKEY;
    use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0};
    use windows::Win32::System::Variant::VT_LPWSTR;
    use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
    use windows::Win32::UI::Shell::SHStrDupW;
    // System.AppUserModel: RelaunchCommand 2, RelaunchIconResource 3, RelaunchDisplayNameResource 4, ID 5.
    let key = |pid| PROPERTYKEY { fmtid: windows::core::GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3), pid };
    let Ok(exe) = std::env::current_exe() else { return };
    let exe = exe.to_string_lossy();
    // The icons are resources 3 and 2 in app.rc.
    let (command, icon) = match app {
        Taskbar::Viewer => (format!("\"{exe}\" --viewer"), format!("{exe},-3")),
        Taskbar::Files => (format!("\"{exe}\" --files"), format!("{exe},-2")),
    };
    // The relaunch details go before the ID, which the taskbar reads them by; off, the ID goes first.
    let mut values = vec![(2, command), (3, icon), (4, "View".to_string()), (5, app.id().to_string())];
    if !on {
        values.reverse();
    }
    unsafe {
        let Ok(store) = SHGetPropertyStoreForWindow::<IPropertyStore>(hwnd) else { return };
        for (pid, text) in values {
            // The taskbar only takes these as VT_LPWSTR, which PROPVARIANT's own From makes as BSTR.
            let mut value = PROPVARIANT::default();
            if on {
                let Ok(copy) = SHStrDupW(Wide::new(&text).pcwstr()) else { return };
                value = PROPVARIANT { Anonymous: PROPVARIANT_0 { Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 { vt: VT_LPWSTR, Anonymous: PROPVARIANT_0_0_0 { pwszVal: copy }, ..Default::default() }) } };
            }
            let _ = store.SetValue(&key(pid), &value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_says_which_it_is() {
        let name = windows_name();
        assert!(name.starts_with("Windows 1") && name.contains("(build "), "{name}");
    }

    #[test]
    fn a_path_is_one_argument_whatever_is_in_it() {
        let quoted = |path: &str| String::from_utf16(&quoted(Path::new(path))).unwrap();
        assert_eq!(quoted("C:\\a b\\it's & %PATH%"), "\"C:\\a b\\it's & %PATH%\"");
        assert_eq!(quoted("C:\\"), "\"C:\\\\\"");
        assert_eq!(quoted("C:\\x\" --files"), "\"C:\\x --files\"");
    }
}
