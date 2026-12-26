//! Which program has a file open, for saying so when it's in the way: Windows only says that
//! one does. It's asked of Windows' Restart Manager, which installers use for the same thing.

use crate::util::{from_wide, wide_path};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::RestartManager::*;
use windows::core::{PCWSTR, PWSTR};

/// Whether something has a file open in a way that keeps it from being moved or deleted.
fn held(path: &Path) -> bool {
    let w = wide_path(path);
    unsafe {
        match CreateFileW(PCWSTR(w.as_ptr()), DELETE.0, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, None, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, None) {
            Ok(handle) => {
                let _ = CloseHandle(handle);
                false
            }
            Err(e) => e.code() == ERROR_SHARING_VIOLATION.to_hresult(),
        }
    }
}

/// The files held open at `path`: itself, or for a folder any inside it, as many as can be
/// looked at by `until`. Links aren't followed.
fn held_at(path: &Path, until: Instant) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut waiting = vec![path.to_path_buf()];
    while let Some(at) = waiting.pop() {
        if found.len() >= 8 || Instant::now() > until {
            break;
        }
        let Ok(kind) = std::fs::symlink_metadata(&at).map(|m| m.file_type()) else { continue };
        if kind.is_dir() {
            waiting.extend(std::fs::read_dir(&at).into_iter().flatten().flatten().map(|e| e.path()));
        } else if held(&at) {
            found.push(at);
        }
    }
    found
}

/// What the programs with any of these open are called.
fn holders(files: &[PathBuf]) -> Vec<String> {
    let wide: Vec<Vec<u16>> = files.iter().map(|f| wide_path(f)).collect();
    let names: Vec<PCWSTR> = wide.iter().map(|w| PCWSTR(w.as_ptr())).collect();
    let mut out: Vec<String> = Vec::new();
    unsafe {
        let mut session = 0u32;
        let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
        if RmStartSession(&mut session, None, PWSTR(key.as_mut_ptr())) != ERROR_SUCCESS {
            return out;
        }
        if RmRegisterResources(session, Some(&names), None, None) == ERROR_SUCCESS {
            let mut info = vec![RM_PROCESS_INFO::default(); 16];
            let (mut needed, mut count, mut why) = (0u32, info.len() as u32, 0u32);
            if RmGetList(session, &mut needed, &mut count, Some(info.as_mut_ptr()), &mut why) == ERROR_SUCCESS {
                for app in &info[..count as usize] {
                    let name = from_wide(&app.strAppName).trim().to_string();
                    if !name.is_empty() && !out.contains(&name) {
                        out.push(name);
                    }
                }
            }
        }
        let _ = RmEndSession(session);
    }
    out
}

fn listed(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

fn name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string())
}

/// What there is to say about these being in the way of what was going to be `done` to them.
fn says(kept: &[(PathBuf, Vec<PathBuf>)], apps: &[String], done: &str) -> String {
    let apps = if apps.is_empty() { "another app".to_string() } else { listed(apps) };
    match kept {
        [(path, files)] if files.first() == Some(path) => format!("{} is open in {apps}, so it wasn't {done}", name(path)),
        [(path, files)] => format!("{} in {} is open in {apps}, so it wasn't {done}", files.first().map(|f| name(f)).unwrap_or_default(), name(path)),
        _ => format!("{} items are open in {apps}, so they weren't {done}", kept.len()),
    }
}

/// Take out of `paths` any that a program has open, and say which program. View's own preview
/// is letting go of a file as it's deleted, and gets a moment to. Files on other computers are
/// left for Windows to find out about: asking takes as long as doing.
pub fn without(paths: Vec<PathBuf>, done: &str) -> (Vec<PathBuf>, Option<String>) {
    without_in(paths, done, Duration::from_millis(300))
}

/// The same, with how long may go on looking. What isn't got to by then counts as free, and
/// Windows finds out.
fn without_in(paths: Vec<PathBuf>, done: &str, look: Duration) -> (Vec<PathBuf>, Option<String>) {
    let start = Instant::now();
    loop {
        let until = Instant::now() + look;
        let (mut free, mut kept) = (Vec::new(), Vec::new());
        for path in &paths {
            let files = if Instant::now() > until || crate::fileops::remote(path) { Vec::new() } else { held_at(path, until) };
            if files.is_empty() {
                free.push(path.clone());
            } else {
                kept.push((path.clone(), files));
            }
        }
        if kept.is_empty() {
            return (free, None);
        }
        let files: Vec<PathBuf> = kept.iter().flat_map(|(_, f)| f.iter().cloned()).collect();
        let apps = holders(&files);
        let ours = apps.iter().any(|a| a == "View" || a.starts_with("View-") || a.starts_with("view.exe"));
        if (ours || apps.is_empty()) && start.elapsed() < Duration::from_millis(1200) {
            std::thread::sleep(Duration::from_millis(60));
            continue;
        }
        return (free, Some(says(&kept, &apps, done)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With all the time it could want, however busy the PC is.
    fn without(paths: Vec<PathBuf>, done: &str) -> (Vec<PathBuf>, Option<String>) {
        without_in(paths, done, Duration::from_secs(20))
    }

    #[test]
    fn a_file_in_use_is_kept_back_and_the_program_named() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("view in use {}", std::process::id()));
        std::fs::create_dir_all(dir.join("inner")).unwrap();
        let (busy, free) = (dir.join("inner\\busy.txt"), dir.join("free.txt"));
        std::fs::write(&free, "x").unwrap();
        // Shared for reading only, as an editor holds a document.
        let open = std::fs::OpenOptions::new().write(true).create(true).truncate(true).share_mode(1).open(&busy).unwrap();
        let (left, note) = without(vec![busy.clone(), free.clone()], "deleted");
        assert_eq!(left, [free.clone()]);
        let note = note.unwrap();
        assert!(note.starts_with("busy.txt is open in ") && note.ends_with(", so it wasn't deleted"), "{note}");
        // This very program is the one that has it, so Windows can say so.
        assert!(!note.contains("another app"), "{note}");
        // A folder is held by what's in it.
        let (left, note) = without(vec![dir.join("inner")], "moved");
        assert!(left.is_empty() && note.unwrap().starts_with("busy.txt in inner is open in "));
        drop(open);
        assert_eq!(without(vec![busy, free], "deleted").1, None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn several_programs_are_listed_in_words() {
        let n = |s: &[&str]| listed(&s.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(n(&["Word"]), "Word");
        assert_eq!(n(&["Word", "Excel", "Paint"]), "Word, Excel and Paint");
    }
}
