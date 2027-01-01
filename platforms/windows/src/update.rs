//! New versions of View, from its releases on GitHub.
//!
//! View looks a few seconds after a window opens, at most once a day (the viewer's Options and
//! the file browser's settings have the switch).
//! A newer version downloads in the background and is checked against the size and SHA-256
//! GitHub lists for it. Its SHA-256 is written down in View's settings folder and checked again
//! right before it's installed; a file View has no note of is never installed. It installs itself
//! when View is closed, or straight away from the menu, which opens the same file again in the new
//! version:
//!
//! - The installed copy runs the new Setup with no window. Setup closes View as `--quit` does
//!   and replaces the exe.
//! - The portable copy swaps its own exe for the new one under the same name, so shortcuts to it
//!   and its "View settings" folder keep working.
//! - Any other copy, such as a build from source, links to the release page instead.
//!
//! The check asks GitHub for the latest release and nothing else, with no cookies and no Windows
//! sign-in. Downloads come only from github.com. Network work runs on a thread of its own, which
//! posts what it found to the window. The Space preview never looks, nor does a dialog shown for
//! another program: only View's own windows do, the viewer's and the file browser's.

use crate::util;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use view_core::update::{self as feed, Download, Kind, Release};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetPropW, PostMessageW, WM_APP};

/// The worker found something: `wparam` is a boxed [`Event`].
pub const WM_UPDATE: u32 = WM_APP + 11;

/// The version this copy compares against. A test build can pretend to be older.
pub const CURRENT: &str = match option_env!("VIEW_TEST_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};
/// Set on a window that's asked to close for Setup, or for View to be removed: a downloaded
/// version isn't to start another Setup then.
pub const QUITTING: windows::core::PCWSTR = windows::core::w!("View.Quitting");
/// For testing the whole path without publishing: a local copy of GitHub's answer, whose files'
/// addresses start `https://github.com/local/` and are read from beside it. Never set for a
/// release.
const TEST_FEED: Option<&str> = option_env!("VIEW_TEST_FEED");

const DAY: u64 = 24 * 60 * 60;
/// After a look that failed, the next one waits this long rather than a day.
const RETRY: u64 = 60 * 60;
/// The installed copy's download waits here, in Windows' temp folder.
const DOWNLOAD_FOLDER: &str = "View update";
/// Passed to the new version once it has replaced the old one.
pub const UPDATED_ARG: &str = "--updated";

/// Where an update has got to.
#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    Idle,
    Checking,
    UpToDate,
    /// A newer version is coming down.
    Downloading(String),
    /// Downloaded and checked: it installs when View closes, or now from the menu.
    Ready(String),
    /// Newer, but this copy can't install it: the release page has it.
    Available(String),
    Installing(String),
    Failed(String),
}

/// What choosing the menu's item should do.
pub enum Press {
    /// Install what's downloaded and open the file again.
    Install,
    /// Nothing more than these words.
    Say(String),
    Nothing,
}

pub struct Updater {
    kind: Kind,
    phase: Phase,
    /// The look was asked for from the menu, so its answer is said out loud.
    asked: bool,
    file: Option<PathBuf>,
    page: String,
}

/// What the worker found.
enum Event {
    Found(Release),
    UpToDate,
    Failed(String),
    Downloaded(PathBuf),
    DownloadFailed(String),
}

// --- On the window's thread -----------------------------------------------------------------

impl Updater {
    pub fn new() -> Updater {
        Updater { kind: this_copy(), phase: Phase::Idle, asked: false, file: None, page: feed::RELEASES_PAGE.to_string() }
    }

    /// The quiet look a little after a window opens. `wanted` is the switch in Options.
    pub fn start(&mut self, hwnd: HWND, wanted: bool) {
        if !wanted || self.phase != Phase::Idle {
            return;
        }
        // One that came down earlier, and couldn't be installed then, is still good.
        if let Some((version, file)) = waiting(self.kind) {
            self.phase = Phase::Ready(version);
            self.file = Some(file);
            return;
        }
        if due() {
            self.begin(hwnd, false);
        } else {
            // Not looking today, but an update may have just gone in: clear what it left.
            let kind = self.kind;
            let _ = std::thread::Builder::new().name("update".into()).spawn(move || clean_up(kind));
        }
    }

    /// The menu's item was chosen.
    pub fn press(&mut self, hwnd: HWND) -> Press {
        match &self.phase {
            Phase::Ready(_) => Press::Install,
            Phase::Available(_) => {
                self.open_page();
                Press::Nothing
            }
            Phase::Checking => Press::Say("Already looking for a new version".into()),
            Phase::Downloading(version) => Press::Say(format!("Already downloading View {version}")),
            Phase::Installing(version) => Press::Say(format!("Installing View {version}")),
            Phase::Idle | Phase::UpToDate | Phase::Failed(_) => {
                self.begin(hwnd, true);
                Press::Say("Looking for a new version\u{2026}".into())
            }
        }
    }

    fn begin(&mut self, hwnd: HWND, asked: bool) {
        if matches!(self.phase, Phase::Checking | Phase::Downloading(_) | Phase::Ready(_) | Phase::Installing(_)) {
            return;
        }
        self.phase = Phase::Checking;
        self.asked = asked;
        let kind = self.kind;
        let window = hwnd.0 as isize;
        let _ = std::thread::Builder::new().name("update".into()).spawn(move || {
            let post = |event: Event| unsafe {
                let pointer = Box::into_raw(Box::new(event));
                if PostMessageW(Some(HWND(window as *mut _)), WM_UPDATE, WPARAM(pointer as usize), LPARAM(0)).is_err() {
                    // The window has gone: nobody will take it.
                    drop(Box::from_raw(pointer));
                }
            };
            clean_up(kind);
            match check(kind) {
                Err(error) => post(Event::Failed(error)),
                Ok(None) => post(Event::UpToDate),
                Ok(Some(release)) => {
                    let download = release.download.clone().filter(|_| kind.installs_itself());
                    post(Event::Found(release));
                    if let Some(download) = download {
                        post(match fetch(kind, &download) {
                            Ok(file) => Event::Downloaded(file),
                            Err(error) => Event::DownloadFailed(error),
                        });
                    }
                }
            }
        });
    }

    /// The worker's news arrived. Gives a line to show, if it's worth one.
    pub fn on_message(&mut self, pointer: usize) -> Option<String> {
        if pointer == 0 {
            return None;
        }
        let event = *unsafe { Box::from_raw(pointer as *mut Event) };
        match event {
            Event::Found(release) => {
                self.page = release.page.clone();
                let version = release.version;
                if self.kind.installs_itself() && release.download.is_some() {
                    self.phase = Phase::Downloading(version.clone());
                    self.asked.then(|| format!("Downloading View {version}\u{2026}"))
                } else {
                    self.phase = Phase::Available(version.clone());
                    stamp(now());
                    Some(format!("View {version} is out. The menu has it."))
                }
            }
            Event::UpToDate => {
                self.phase = Phase::UpToDate;
                stamp(now());
                self.asked.then(|| format!("View {CURRENT} is the newest version"))
            }
            Event::Downloaded(file) => {
                let Phase::Downloading(version) = &self.phase else { return None };
                let version = version.clone();
                self.phase = Phase::Ready(version.clone());
                self.file = Some(file);
                stamp(now());
                Some(format!("View {version} is ready. It installs when you close View."))
            }
            Event::Failed(error) | Event::DownloadFailed(error) => {
                // No connection, or GitHub being busy, will pass: look again in an hour.
                stamp(now().saturating_sub(DAY - RETRY));
                if self.asked {
                    self.phase = Phase::Failed(error.clone());
                    Some(error)
                } else {
                    self.phase = Phase::Idle;
                    None
                }
            }
        }
    }

    /// Installs the downloaded version now, and has it open `reopen` again. Setup closes this
    /// View; for the portable copy, `Ok(true)` says this one should close itself. `files` has the
    /// file browser open again rather than the viewer, `reopen` being its folder.
    pub fn install_now(&mut self, reopen: Option<&Path>, files: bool) -> Result<bool, String> {
        let (Phase::Ready(version), Some(file)) = (&self.phase, &self.file) else {
            return Err("There's no update downloaded to install".into());
        };
        // Another window may have downloaded a newer one since.
        let (version, file) = waiting(self.kind).unwrap_or((version.clone(), file.clone()));
        // Held while it's started, so it can't be changed after it's been looked at.
        let held = match as_noted(self.kind, &note_file(), &version, &file) {
            Ok(held) => held,
            Err(error) => {
                self.phase = Phase::Failed(error.clone());
                self.file = None;
                return Err(error);
            }
        };
        let result = match self.kind {
            Kind::Installed => {
                let mut setup = std::process::Command::new(&file);
                setup.args(["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/REOPEN=1"]);
                if files {
                    setup.arg("/REOPENBROWSER=1");
                }
                if let Some(path) = reopen {
                    setup.arg(format!("/REOPENFILE={}", path.display()));
                }
                setup.current_dir(std::env::temp_dir()).spawn().map(|_| false).map_err(|_| "Couldn't start the installer. Try again.".to_string())
            }
            Kind::Portable => std::env::current_exe().map_err(|_| "Couldn't find where View is".to_string()).and_then(|exe| {
                swap_in(&exe, &file)?;
                let mut new = std::process::Command::new(&exe);
                new.arg(UPDATED_ARG);
                if files {
                    new.arg("--files");
                }
                if let Some(path) = reopen {
                    new.arg(path);
                }
                // The new version is in place either way, so opening View again starts it.
                new.spawn().map(|_| true).map_err(|_| "Updated. Open View again to start the new version.".to_string())
            }),
            Kind::Other => Err("This copy of View can't update itself".into()),
        };
        drop(held);
        match &result {
            Ok(_) => self.phase = Phase::Installing(version),
            Err(error) => {
                self.phase = Phase::Failed(error.clone());
                self.file = None;
            }
        }
        result
    }

    /// View's window is closing: what's downloaded goes in now, with nothing shown. Not while
    /// another View window is open, since Setup would close that too.
    pub fn install_on_close(&mut self, closing: HWND) {
        if !matches!(self.phase, Phase::Ready(_) | Phase::Idle | Phase::UpToDate) || !unsafe { GetPropW(closing, QUITTING) }.is_invalid() {
            return;
        }
        // The one there's a note of: another window may have downloaded it since this one looked,
        // and left it for whichever closes last.
        let Some((version, file)) = waiting(self.kind) else { return };
        if self.kind == Kind::Installed && another_window(closing) {
            return;
        }
        // Held while it's started, so it can't be changed after it's been looked at.
        let Ok(_held) = as_noted(self.kind, &note_file(), &version, &file) else { return };
        match self.kind {
            Kind::Installed => {
                let _ = std::process::Command::new(file).args(["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART"]).current_dir(std::env::temp_dir()).spawn();
            }
            Kind::Portable => {
                if let Ok(exe) = std::env::current_exe() {
                    let _ = swap_in(&exe, &file);
                }
            }
            Kind::Other => {}
        }
    }

    /// The new version's release page, with its notes.
    fn open_page(&self) {
        if self.page.starts_with(feed::DOWNLOADS_FROM) {
            crate::shell::open_default(Path::new(&self.page));
        }
    }

    /// The menu's item: what it says, and whether it can be chosen.
    pub fn menu_item(&self) -> (String, bool) {
        match &self.phase {
            Phase::Ready(version) => (format!("Install View {version} now"), true),
            Phase::Available(version) => (format!("Get View {version}\u{2026}"), true),
            Phase::Downloading(version) => (format!("Downloading View {version}\u{2026}"), false),
            Phase::Installing(version) => (format!("Installing View {version}\u{2026}"), false),
            Phase::Checking => ("Looking for updates\u{2026}".into(), false),
            Phase::Idle | Phase::UpToDate | Phase::Failed(_) => ("Check for updates".into(), true),
        }
    }

    /// The button in the file browser's settings: what it says, and whether it can be pressed.
    pub fn button(&self) -> (&'static str, bool) {
        match &self.phase {
            Phase::Ready(_) => ("Install now", true),
            Phase::Available(_) => ("Open its page", true),
            Phase::Downloading(_) => ("Downloading\u{2026}", false),
            Phase::Installing(_) => ("Installing\u{2026}", false),
            Phase::Checking => ("Checking\u{2026}", false),
            Phase::Idle | Phase::UpToDate | Phase::Failed(_) => ("Check for updates", true),
        }
    }

    /// What the file browser's settings say beside that button.
    pub fn status(&self) -> String {
        match &self.phase {
            Phase::Idle => "See if there's a newer version.".into(),
            Phase::Checking => "Looking for a newer version\u{2026}".into(),
            Phase::UpToDate => "This is the newest version.".into(),
            Phase::Downloading(version) => format!("Downloading View {version}\u{2026}"),
            Phase::Ready(version) => format!("View {version} is ready. View closes to install it, then opens again."),
            Phase::Available(version) => format!("View {version} is out. This copy can't install it itself."),
            Phase::Installing(version) => format!("Installing View {version}\u{2026}"),
            Phase::Failed(error) => error.clone(),
        }
    }

    /// The version that's out, where this copy can only point to its page.
    pub fn elsewhere(&self) -> Option<&str> {
        match &self.phase {
            Phase::Available(version) => Some(version),
            _ => None,
        }
    }
}

/// Whether View is to update by itself, as saved now: another window may have changed it since
/// this one read its settings. `known` is what this one read, for when the file can't be.
pub fn wanted(known: bool) -> bool {
    view_core::settings::Settings::saved(&util::settings_file()).map_or(known, |saved| saved.check_updates)
}

/// Saves that switch by itself, there and then, leaving everything else as it's saved.
pub fn want(on: bool) -> bool {
    let file = util::settings_file();
    let Some(mut saved) = view_core::settings::Settings::saved(&file) else { return false };
    saved.check_updates = on;
    saved.save(&file).is_ok()
}

/// Whether a View window other than `this` is open: a viewer, a file in a window of its own, or
/// the file browser, as itself or as another program's dialog.
fn another_window(this: HWND) -> bool {
    [crate::app::CLASS, crate::app::FILE_CLASS, crate::files::CLASS].iter().any(|class| {
        let class = util::Wide::new(class);
        let mut after = None;
        loop {
            match unsafe { FindWindowExW(None, after, class.pcwstr(), None) } {
                Ok(found) if found != this => return true,
                Ok(found) => after = Some(found),
                Err(_) => return false,
            }
        }
    })
}

// --- When it last looked ---------------------------------------------------------------------

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs())
}

/// Kept in a file of its own, so two View windows saving their settings can't undo it.
fn stamp_file() -> PathBuf {
    util::settings_dir().join("update-checked.txt")
}

fn stamp(at: u64) {
    let file = stamp_file();
    if let Some(folder) = file.parent() {
        let _ = std::fs::create_dir_all(folder);
    }
    let _ = std::fs::write(file, at.to_string());
}

/// A day since the last look, or never looked. A clock set back counts as due.
fn due() -> bool {
    let last = std::fs::read_to_string(stamp_file()).ok().and_then(|text| text.trim().parse::<u64>().ok());
    last.is_none_or(|at| now() < at || now() - at >= DAY)
}

// --- On the worker ---------------------------------------------------------------------------

fn check(kind: Kind) -> Result<Option<Release>, String> {
    let body = get(feed::LATEST_RELEASE, true, 1 << 20)?;
    feed::parse_release(&body, kind, CURRENT)
}

/// Downloads `download`, checks it, and puts it where this kind of copy installs it from.
fn fetch(kind: Kind, download: &Download) -> Result<PathBuf, String> {
    let destination = download_path(kind, download)?;
    let limit = if download.size > 0 { download.size as usize } else { 64 << 20 };
    let body = get(&download.url, false, limit).map_err(|error| {
        if error.starts_with("Couldn't reach") { "Couldn't download the update. Check your connection.".to_string() } else { error }
    })?;
    feed::check_download(&body, download)?;
    let cant_save = |folder: &Path| format!("Couldn't save the update in {}", folder.display());
    let folder = destination.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(folder).map_err(|_| cant_save(folder))?;
    let partial = sibling(&destination, ".part");
    std::fs::write(&partial, &body).map_err(|_| cant_save(folder))?;
    let _ = std::fs::remove_file(&destination);
    if std::fs::rename(&partial, &destination).is_err() {
        let _ = std::fs::remove_file(&partial);
        return Err(cant_save(folder));
    }
    let version = feed::parse_release_name(&download.name).ok_or("The release's file has an odd name")?;
    if write_note(&note_file(), &version, &feed::sha256_hex(&body)).is_err() {
        // It could never be installed without.
        let _ = std::fs::remove_file(&destination);
        return Err(cant_save(&util::settings_dir()));
    }
    Ok(destination)
}

/// Closes a WinHTTP handle when it goes.
struct Net(*mut core::ffi::c_void);

impl Drop for Net {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = windows::Win32::Networking::WinHttp::WinHttpCloseHandle(self.0);
            }
        }
    }
}

/// GETs `url` over HTTPS, following GitHub's redirects to its file servers, with no more than
/// `limit` bytes back. `api` asks for the API's JSON.
fn get(url: &str, api: bool, limit: usize) -> Result<Vec<u8>, String> {
    use windows::Win32::Networking::WinHttp::*;
    use windows::core::{PCWSTR, w};
    if let Some(feed_file) = TEST_FEED {
        return test_get(feed_file, url);
    }
    let offline = || "Couldn't reach GitHub. Check your connection.".to_string();
    let rest = url.strip_prefix("https://").ok_or_else(offline)?;
    let (host, path) = match rest.split_once('/') {
        Some((host, path)) => (host, format!("/{path}")),
        None => (rest, "/".to_string()),
    };
    unsafe {
        let agent = util::wide(&format!("View/{}", env!("CARGO_PKG_VERSION")));
        let session = Net(WinHttpOpen(PCWSTR(agent.as_ptr()), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0));
        if session.0.is_null() {
            return Err(offline());
        }
        // Each step gives up rather than wait for ever: resolving, connecting, sending, and each
        // read.
        let _ = WinHttpSetTimeouts(session.0, 10_000, 10_000, 15_000, 30_000);
        let host = util::wide(host);
        let connection = Net(WinHttpConnect(session.0, PCWSTR(host.as_ptr()), 443, 0));
        if connection.0.is_null() {
            return Err(offline());
        }
        let path = util::wide(&path);
        let request = Net(WinHttpOpenRequest(connection.0, w!("GET"), PCWSTR(path.as_ptr()), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE));
        if request.0.is_null() {
            return Err(offline());
        }
        let option = |option: u32, value: u32| {
            let _ = WinHttpSetOption(Some(request.0), option, Some(&value.to_le_bytes()));
        };
        option(WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_DISABLE_COOKIES);
        option(WINHTTP_OPTION_AUTOLOGON_POLICY, WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH);
        let headers: Vec<u16> = if api { "Accept: application/vnd.github+json\r\nX-GitHub-Api-Version: 2022-11-28\r\n" } else { "" }.encode_utf16().collect();
        WinHttpSendRequest(request.0, (!headers.is_empty()).then_some(&headers[..]), None, 0, 0, 0).map_err(|_| offline())?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(|_| offline())?;
        let (mut status, mut size) = (0u32, 4u32);
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut core::ffi::c_void),
            &mut size,
            std::ptr::null_mut(),
        )
        .map_err(|_| offline())?;
        match status {
            200 => {}
            404 => return Err("Couldn't find View's releases on GitHub".into()),
            403 | 429 => return Err("GitHub is busy. Try again later.".into()),
            other => return Err(format!("GitHub answered {other}. Try again later.")),
        }
        let mut body = Vec::new();
        let mut chunk = vec![0u8; 64 * 1024];
        loop {
            let mut read = 0u32;
            WinHttpReadData(request.0, chunk.as_mut_ptr() as *mut core::ffi::c_void, chunk.len() as u32, &mut read)
                .map_err(|_| "The download stopped. Check your connection and try again.".to_string())?;
            if read == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..read as usize]);
            if body.len() > limit {
                return Err("GitHub sent more than the release lists. Try again later.".into());
            }
        }
        Ok(body)
    }
}

/// [`get`] for a test build: GitHub's answer and the files come from a folder.
fn test_get(feed_file: &str, url: &str) -> Result<Vec<u8>, String> {
    std::thread::sleep(Duration::from_millis(300));
    let path = if url == feed::LATEST_RELEASE {
        PathBuf::from(feed_file)
    } else {
        let name = url.strip_prefix("https://github.com/local/").filter(|name| feed::is_plain_file_name(name)).ok_or("Not a test file.")?;
        Path::new(feed_file).with_file_name(name)
    };
    std::fs::read(path).map_err(|_| "Couldn't reach GitHub. Check your connection.".to_string())
}

// --- Installing -------------------------------------------------------------------------------

/// Where this kind of copy keeps the new version until it's installed.
fn download_path(kind: Kind, download: &Download) -> Result<PathBuf, String> {
    match kind {
        Kind::Installed => Ok(std::env::temp_dir().join(DOWNLOAD_FOLDER).join(&download.name)),
        // Beside the exe, so moving it into place can't fail for being on another drive. Its
        // name carries the version, so a later View knows what's waiting.
        Kind::Portable => {
            let exe = std::env::current_exe().map_err(|_| "Couldn't find where View is".to_string())?;
            let version = feed::parse_release_name(&download.name).ok_or("The release's file has an odd name")?;
            Ok(sibling(&exe, &format!(".{version}.new")))
        }
        Kind::Other => Err("This copy of View can't update itself".into()),
    }
}

/// A newer version already downloaded and checked, by an earlier View: the one there's a note
/// of. What the file holds is looked at when it's installed.
fn waiting(kind: Kind) -> Option<(String, PathBuf)> {
    let (version, _) = read_note(&note_file())?;
    if feed::parse_version(&version)? <= feed::parse_version(CURRENT)? {
        return None;
    }
    let file = match kind {
        Kind::Installed => std::env::temp_dir().join(DOWNLOAD_FOLDER).join(format!("View-{version}-Setup.exe")),
        Kind::Portable => sibling(&std::env::current_exe().ok()?, &format!(".{version}.new")),
        Kind::Other => return None,
    };
    file.is_file().then_some((version, file))
}

/// The note of what's been downloaded and checked: its version and its SHA-256, a line each.
fn note_file() -> PathBuf {
    util::settings_dir().join("update-ready.txt")
}

fn write_note(note: &Path, version: &str, sha256: &str) -> std::io::Result<()> {
    if let Some(folder) = note.parent() {
        std::fs::create_dir_all(folder)?;
    }
    std::fs::write(note, format!("{version}\n{sha256}\n"))
}

fn read_note(note: &Path) -> Option<(String, String)> {
    let text = std::fs::read_to_string(note).ok()?;
    let mut lines = text.lines().map(str::trim);
    let version = feed::parse_version(lines.next()?).map(|(a, b, c)| format!("{a}.{b}.{c}"))?;
    let sha256 = lines.next().filter(|hex| hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))?;
    Some((version, sha256.to_ascii_lowercase()))
}

/// The file, open, if it's still exactly what the note says was downloaded. Nothing can write to
/// it while it's held, nor put another in its place; the portable copy's can be moved, as it's
/// about to be. One that isn't goes from the note, so it's downloaded afresh next time.
fn as_noted(kind: Kind, note: &Path, version: &str, file: &Path) -> Result<std::fs::File, String> {
    use std::io::Read;
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ};
    let share = if kind == Kind::Portable { FILE_SHARE_READ | FILE_SHARE_DELETE } else { FILE_SHARE_READ };
    let look = || -> Option<std::fs::File> {
        let (_, sha256) = read_note(note).filter(|(noted, _)| noted == version)?;
        let mut held = std::fs::OpenOptions::new().read(true).share_mode(share.0).open(file).ok()?;
        let mut body = Vec::new();
        held.read_to_end(&mut body).ok()?;
        (feed::sha256_hex(&body) == sha256).then_some(held)
    };
    look().ok_or_else(|| {
        // Not a note of another version, which another window may have downloaded since.
        if read_note(note).is_some_and(|(noted, _)| noted == version) {
            let _ = std::fs::remove_file(note);
        }
        "The downloaded update has changed or gone, so it wasn't installed. Check for updates again.".to_string()
    })
}

/// `path` with `suffix` added to its whole file name.
fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    path.with_file_name(name)
}

/// Puts `new` where `exe` is, keeping the old one as "….old" until it has quit. Windows lets a
/// running exe be renamed, though not deleted.
fn swap_in(exe: &Path, new: &Path) -> Result<(), String> {
    let old = sibling(exe, ".old");
    let _ = std::fs::remove_file(&old);
    std::fs::rename(exe, &old).map_err(|_| "Couldn't make room for the new version".to_string())?;
    if std::fs::rename(new, exe).is_err() {
        let _ = std::fs::rename(&old, exe);
        return Err("Couldn't put the new version in place".into());
    }
    Ok(())
}

/// Clears what an update left: the old exe, a download that never finished, and the Setup that
/// ran. A newer version still waiting to go in is kept.
fn clean_up(kind: Kind) {
    let keep = waiting(kind).map(|(_, file)| file);
    match kind {
        Kind::Portable => {
            let Ok(exe) = std::env::current_exe() else { return };
            let (Some(folder), Some(name)) = (exe.parent(), exe.file_name()) else { return };
            let stem = format!("{}.", name.to_string_lossy());
            for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let ours = name.strip_prefix(&stem).is_some_and(|rest| rest == "old" || rest.ends_with(".new") || rest.ends_with(".new.part"));
                if ours && Some(entry.path()) != keep {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        _ => {
            for entry in std::fs::read_dir(std::env::temp_dir().join(DOWNLOAD_FOLDER)).into_iter().flatten().flatten() {
                if Some(entry.path()) != keep {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
    }
}

/// How this copy updates: by the portable name, or by being the copy Setup installed, which has
/// Setup's uninstaller beside it.
fn this_copy() -> Kind {
    if util::is_portable() {
        return Kind::Portable;
    }
    let installed = std::env::current_exe().ok().is_some_and(|exe| exe.parent().is_some_and(|folder| folder.join("unins000.exe").is_file()));
    if installed { Kind::Installed } else { Kind::Other }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_portable_swap_keeps_the_name() {
        let dir = std::env::temp_dir().join(format!("view-swap-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("View-1.1.0-Portable.exe");
        let new = sibling(&exe, ".1.2.0.new");
        std::fs::write(&exe, b"old").unwrap();
        std::fs::write(&new, b"new").unwrap();
        swap_in(&exe, &new).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
        assert_eq!(std::fs::read(sibling(&exe, ".old")).unwrap(), b"old");
        assert!(!new.exists());
        // Nothing to swap in: the old one stays where it was.
        assert!(swap_in(&exe, &new).is_err());
        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_the_file_that_was_downloaded_is_installed() {
        let dir = std::env::temp_dir().join(format!("view-note-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (note, file) = (dir.join("settings").join("update-ready.txt"), dir.join("View-1.1.0-Portable.exe.9.9.9.new"));
        std::fs::write(&file, b"MZ downloaded").unwrap();
        // Just there, with no note of it.
        assert!(as_noted(Kind::Portable, &note, "9.9.9", &file).is_err());
        write_note(&note, "9.9.9", &feed::sha256_hex(b"MZ downloaded")).unwrap();
        {
            let _held = as_noted(Kind::Portable, &note, "9.9.9", &file).unwrap();
            assert!(std::fs::write(&file, b"MZ something else").is_err(), "it can't be changed while it's held");
            // It can be swapped in.
            let exe = dir.join("View-1.1.0-Portable.exe");
            std::fs::write(&exe, b"old").unwrap();
            swap_in(&exe, &file).unwrap();
            assert_eq!(std::fs::read(&exe).unwrap(), b"MZ downloaded");
        }
        // Another version than the note's.
        std::fs::write(&file, b"MZ downloaded").unwrap();
        assert!(as_noted(Kind::Portable, &note, "9.9.8", &file).is_err());
        assert!(read_note(&note).is_some(), "another version's note is left alone");
        // Changed since: refused, and the note goes with it.
        write_note(&note, "9.9.9", &feed::sha256_hex(b"MZ downloaded")).unwrap();
        std::fs::write(&file, b"MZ something else").unwrap();
        assert!(as_noted(Kind::Portable, &note, "9.9.9", &file).is_err());
        assert_eq!(read_note(&note), None);
        // A note that makes no sense is none at all.
        for bad in ["", "9.9.9", "9.9.9\nabc", "..\\x\n0000000000000000000000000000000000000000000000000000000000000000"] {
            std::fs::write(&note, bad).unwrap();
            assert_eq!(read_note(&note), None, "{bad}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_setup_can_be_started_while_it_is_held() {
        let dir = std::env::temp_dir().join(format!("view-held-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (note, file) = (dir.join("update-ready.txt"), dir.join("View-9.9.9-Setup.exe"));
        std::fs::copy(crate::system::program("where.exe"), &file).unwrap();
        write_note(&note, "9.9.9", &feed::sha256_hex(&std::fs::read(&file).unwrap())).unwrap();
        let held = as_noted(Kind::Installed, &note, "9.9.9", &file).unwrap();
        assert!(std::fs::rename(&file, dir.join("aside.exe")).is_err(), "nothing else can take its place");
        let started = std::process::Command::new(&file).arg("/?").output();
        assert!(started.is_ok(), "{started:?}");
        drop(held);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_menu_says_where_it_has_got_to() {
        let mut updater = Updater { kind: Kind::Installed, phase: Phase::Idle, asked: false, file: None, page: String::new() };
        assert_eq!(updater.menu_item(), ("Check for updates".to_string(), true));
        updater.phase = Phase::Downloading("9.0.0".into());
        assert!(!updater.menu_item().1);
        updater.phase = Phase::Ready("9.0.0".into());
        assert_eq!(updater.menu_item(), ("Install View 9.0.0 now".to_string(), true));
        // Ready, but with no file there's nothing to run.
        assert!(updater.install_now(None, false).is_err());
    }

    #[test]
    fn the_settings_button_can_be_pressed_only_when_there_is_something_to_do() {
        let mut updater = Updater { kind: Kind::Installed, phase: Phase::Idle, asked: false, file: None, page: String::new() };
        let version = || "9.0.0".to_string();
        for (phase, says, can) in [
            (Phase::Idle, "Check for updates", true),
            (Phase::Checking, "Checking\u{2026}", false),
            (Phase::UpToDate, "Check for updates", true),
            (Phase::Downloading(version()), "Downloading\u{2026}", false),
            (Phase::Ready(version()), "Install now", true),
            (Phase::Available(version()), "Open its page", true),
            (Phase::Installing(version()), "Installing\u{2026}", false),
            (Phase::Failed("No connection".into()), "Check for updates", true),
        ] {
            updater.phase = phase;
            assert_eq!(updater.button(), (says, can));
            assert_eq!(updater.menu_item().1, can);
            assert!(!updater.status().is_empty());
        }
        assert_eq!(updater.status(), "No connection");
    }

    /// Asks GitHub for real, and downloads and checks the latest release's portable exe. Run by
    /// hand: `cargo test -p view-windows -- --ignored the_real_release`.
    #[test]
    #[ignore]
    fn the_real_release_downloads_and_checks_out() {
        let body = get(feed::LATEST_RELEASE, true, 1 << 20).expect("GitHub answers");
        let release = feed::parse_release(&body, Kind::Portable, "0.0.1").expect("it makes sense").expect("newer than 0.0.1");
        let download = release.download.expect("a portable exe");
        assert!(download.sha256.is_some(), "GitHub lists a digest for {}", download.name);
        let file = get(&download.url, false, download.size as usize).expect("it downloads, following GitHub's redirect");
        feed::check_download(&file, &download).expect("it's the file the release lists");
    }
}
