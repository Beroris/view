//! Which folders on a drive have changed since a moment noted earlier, from the list of changes
//! Windows keeps for every NTFS drive. It's read the way that needs no administrator: names are
//! left out, but which folder each change was in is there, and that's all that's wanted.
//!
//! It's asked only when a search starts. Nothing has to be left running to watch the drive.

use std::collections::HashSet;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, GetVolumeInformationByHandleW};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_UNPRIVILEGED_USN_JOURNAL, READ_USN_JOURNAL_DATA_V1, USN_JOURNAL_DATA_V0};

/// A moment in a drive's list of changes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Moment {
    pub volume: u32,
    /// Changes if the list is ever thrown away and begun again.
    pub journal: u64,
    pub next: i64,
}

struct Drive {
    folder: std::fs::File,
    now: Moment,
    /// How far back the list goes.
    first: i64,
}

fn ask<Q, A>(folder: &std::fs::File, code: u32, question: Option<&Q>, answer: *mut A, room: usize) -> Option<usize> {
    let mut got = 0u32;
    // Safe as long as `room` is what `answer` has: Windows writes no further.
    unsafe { DeviceIoControl(HANDLE(folder.as_raw_handle()), code, question.map(|q| q as *const Q as *const _), question.map_or(0, |_| size_of::<Q>() as u32), Some(answer as *mut _), room as u32, Some(&mut got), None) }.ok()?;
    Some(got as usize)
}

/// The drive a folder is on, if it's one that keeps such a list.
fn drive(folder: &str) -> Option<Drive> {
    let folder = std::fs::OpenOptions::new().access_mode(0x80).custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0).open(format!("{folder}\\")).ok()?;
    let (mut volume, mut system) = (0u32, [0u16; 32]);
    unsafe { GetVolumeInformationByHandleW(HANDLE(folder.as_raw_handle()), None, Some(&mut volume), None, None, Some(&mut system)) }.ok()?;
    // Others number their folders another way.
    if crate::util::from_wide(&system) != "NTFS" {
        return None;
    }
    let mut about = USN_JOURNAL_DATA_V0::default();
    let got = ask::<u8, _>(&folder, FSCTL_QUERY_USN_JOURNAL, None, &mut about, size_of_val(&about))?;
    (got >= size_of_val(&about)).then_some(Drive { folder, now: Moment { volume, journal: about.UsnJournalID, next: about.NextUsn }, first: about.FirstUsn })
}

/// This moment, on the drive a folder is on.
pub fn now(folder: &str) -> Option<Moment> {
    drive(folder).map(|d| d.now)
}

/// Windows' numbers for the folders something has changed in since a moment, and the moment
/// that takes it up to. Nothing if the list doesn't go back that far or isn't the same one.
pub fn changed(folder: &str, since: Moment) -> Option<(HashSet<u64>, Moment)> {
    let Drive { folder, now, first } = drive(folder)?;
    if (now.volume, now.journal) != (since.volume, since.journal) || since.next < first || since.next > now.next {
        return None;
    }
    let mut folders = HashSet::new();
    let mut from = since.next;
    let mut buffer = vec![0u64; 64 * 1024];
    while from < now.next {
        let question = READ_USN_JOURNAL_DATA_V1 { StartUsn: from, ReasonMask: u32::MAX, ReturnOnlyOnClose: 0, Timeout: 0, BytesToWaitFor: 0, UsnJournalID: since.journal, MinMajorVersion: 2, MaxMajorVersion: 2 };
        let got = ask(&folder, FSCTL_READ_UNPRIVILEGED_USN_JOURNAL, Some(&question), buffer.as_mut_ptr(), buffer.len() * 8)?;
        // First where to go on from, then the changes, each starting on an eight-byte boundary:
        // its length, then at 16 bytes in the number of the folder it was in.
        let words = &buffer[..got / 8];
        let next = *words.first()? as i64;
        let mut at = 1;
        while at + 3 <= words.len() {
            let length = (words[at] as u32 as usize) / 8;
            if length < 3 {
                break;
            }
            folders.insert(words[at + 2]);
            at += length;
        }
        if next <= from {
            break;
        }
        from = next;
    }
    Some((folders, now))
}
