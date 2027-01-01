//! What an MP4, M4V or MOV holds besides its picture: how many sound tracks, and how many of
//! subtitles or chapters. Windows leaves out the ones it can't play when asked, so a video
//! that's about to be written again is looked through here for what would be lost.

use std::io::{Read, Seek, SeekFrom};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tracks {
    pub sound: usize,
    /// Subtitles, captions and chapter names.
    pub text: usize,
}

/// More parts than this at one level isn't a video worth reading on.
const MOST: usize = 20_000;

/// A part of the file: what it is, and where its contents start and end.
type Part = ([u8; 4], u64, u64);

/// The track counts, or `None` when it isn't such a file or says nothing about its tracks.
pub fn tracks(file: &mut (impl Read + Seek)) -> Option<Tracks> {
    let end = file.seek(SeekFrom::End(0)).ok()?;
    let (_, from, to) = find(file, 0, end, b"moov")?;
    let mut found = Tracks::default();
    let mut at = from;
    for _ in 0..MOST {
        let Some((kind, from, next)) = part(file, at, to) else { break };
        if kind == *b"trak" {
            match handler(file, from, next).as_ref() {
                Some(b"soun") => found.sound += 1,
                Some(b"text" | b"sbtl" | b"subt" | b"clcp" | b"subp") => found.text += 1,
                _ => {}
            }
        }
        at = next;
    }
    // Some programs keep the chapters in a list of their own, not a track.
    if find(file, from, to, b"udta").is_some_and(|(_, from, to)| find(file, from, to, b"chpl").is_some()) {
        found.text += 1;
    }
    Some(found)
}

/// What kind of track it is.
fn handler(file: &mut (impl Read + Seek), from: u64, to: u64) -> Option<[u8; 4]> {
    let (_, from, to) = find(file, from, to, b"mdia")?;
    let (_, from, to) = find(file, from, to, b"hdlr")?;
    if to - from < 12 {
        return None;
    }
    let mut kind = [0; 4];
    file.seek(SeekFrom::Start(from + 8)).ok()?;
    file.read_exact(&mut kind).ok()?;
    Some(kind)
}

fn find(file: &mut (impl Read + Seek), from: u64, to: u64, wanted: &[u8; 4]) -> Option<Part> {
    let mut at = from;
    for _ in 0..MOST {
        let found = part(file, at, to)?;
        if found.0 == *wanted {
            return Some(found);
        }
        at = found.2;
    }
    None
}

/// The part that starts at `at`, inside one that ends at `end`.
fn part(file: &mut (impl Read + Seek), at: u64, end: u64) -> Option<Part> {
    if end.checked_sub(at)? < 8 {
        return None;
    }
    let mut head = [0; 8];
    file.seek(SeekFrom::Start(at)).ok()?;
    file.read_exact(&mut head).ok()?;
    let kind = [head[4], head[5], head[6], head[7]];
    let (header, size) = match u32::from_be_bytes([head[0], head[1], head[2], head[3]]) {
        // To the end.
        0 => (8, end - at),
        1 => {
            let mut long = [0; 8];
            file.read_exact(&mut long).ok()?;
            (16, u64::from_be_bytes(long))
        }
        size => (8, size as u64),
    };
    let next = at.checked_add(size)?;
    (size >= header && next <= end).then_some((kind, at + header, next))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn a(kind: &[u8; 4], inside: &[u8]) -> Vec<u8> {
        let mut out = ((inside.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend(kind);
        out.extend(inside);
        out
    }

    fn track(kind: &[u8; 4]) -> Vec<u8> {
        let hdlr = a(b"hdlr", &[&[0; 8][..], kind, &[0; 13]].concat());
        a(b"trak", &[a(b"tkhd", &[0; 84]), a(b"mdia", &[a(b"mdhd", &[0; 24]), hdlr].concat())].concat())
    }

    fn count(file: Vec<u8>) -> Option<Tracks> {
        tracks(&mut Cursor::new(file))
    }

    #[test]
    fn sound_and_subtitles_are_counted() {
        // The layout phones write: the index after the picture, whose size takes 64 bits.
        let mut file = a(b"ftyp", b"qt  \0\0\0\0");
        file.extend([0, 0, 0, 1]);
        file.extend(b"mdat");
        file.extend(24u64.to_be_bytes());
        file.extend([7; 8]);
        file.extend(a(b"moov", &[a(b"mvhd", &[0; 100]), track(b"vide"), track(b"soun"), track(b"soun"), track(b"meta"), track(b"sbtl"), track(b"text")].concat()));
        assert_eq!(count(file), Some(Tracks { sound: 2, text: 2 }));
    }

    #[test]
    fn a_list_of_chapters_counts() {
        let listed = |kind| a(b"moov", &[track(b"vide"), a(b"udta", &[a(b"meta", &[0; 8]), a(kind, &[0; 20])].concat()), track(b"soun")].concat());
        assert_eq!(count(listed(b"chpl")), Some(Tracks { sound: 1, text: 1 }));
        assert_eq!(count(listed(b"name")), Some(Tracks { sound: 1, text: 0 }));
    }

    #[test]
    fn broken_files_say_nothing() {
        assert_eq!(count(Vec::new()), None);
        assert_eq!(count(b"not a video at all".to_vec()), None);
        // Sizes that are too small, or run past the end.
        assert_eq!(count(b"\0\0\0\x04moov\0\0\0\0".to_vec()), None);
        assert_eq!(count(b"\xff\xff\xff\xffmoov\0\0\0\0".to_vec()), None);
        assert_eq!(count(b"\0\0\0\x01moov\xff\xff\xff\xff\xff\xff\xff\xff".to_vec()), None);
        assert_eq!(count(a(b"moov", &a(b"trak", b""))), Some(Tracks::default()));
    }
}
