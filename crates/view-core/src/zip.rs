//! Zip files: the list of what's in one, from its central directory, and the files themselves,
//! inflated with `miniz_oxide`. Enough for previews of zips and of the formats built on them
//! (Word, Excel and PowerPoint files, 3MF models), not a general archiver: no encryption, no
//! methods but stored and deflated.

/// The most one file in a zip may unpack to, so a small zip can't fill memory.
pub const MAX_PART: usize = 512 << 20;

/// The biggest central directory listed when reading a zip from a file.
const MAX_DIRECTORY: u64 = 256 << 20;

/// How deep an archive's folders are shown.
const MAX_DEPTH: usize = 64;

/// A moment as an archive records it: year, month, day, hour, minute.
pub type Stamp = (u16, u8, u8, u8, u8);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The path inside the zip, with forward slashes. Folders end with one.
    pub name: String,
    pub method: u16,
    /// Bytes stored in the zip, and bytes once unpacked.
    pub packed: u64,
    pub size: u64,
    /// When it was last changed, as the zip recorded it: year, month, day, hour, minute.
    pub modified: Option<(u16, u8, u8, u8, u8)>,
    /// Locked with a password.
    pub encrypted: bool,
    offset: u64,
}

impl Entry {
    pub fn is_dir(&self) -> bool {
        self.name.ends_with('/')
    }
}

fn u16_at(b: &[u8], i: usize) -> Option<u16> {
    b.get(i..i + 2).map(|x| u16::from_le_bytes([x[0], x[1]]))
}

fn u32_at(b: &[u8], i: usize) -> Option<u32> {
    b.get(i..i + 4).map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]))
}

fn u64_at(b: &[u8], i: usize) -> Option<u64> {
    b.get(i..i + 8).map(|x| u64::from_le_bytes(x.try_into().unwrap()))
}

/// The time and date fields of a zip entry, which count from 1980 in two-second steps.
pub(crate) fn dos_time(time: u16, date: u16) -> Option<Stamp> {
    let (day, month, year) = ((date & 31) as u8, ((date >> 5) & 15) as u8, 1980 + (date >> 9));
    let (minute, hour) = (((time >> 5) & 63) as u8, (time >> 11) as u8);
    (date != 0 && (1..=12).contains(&month) && (1..=31).contains(&day) && hour < 24 && minute < 60).then_some((year, month, day, hour, minute))
}

/// Whether these bytes start like a zip.
pub fn is_zip(data: &[u8]) -> bool {
    data.starts_with(b"PK\x03\x04") || data.starts_with(b"PK\x05\x06")
}

/// The files in a zip, from its central directory. `None` if it isn't one or it's damaged.
pub fn entries(data: &[u8]) -> Option<Vec<Entry>> {
    let (count, dir, _) = directory(data, 0, &mut |_| None)?;
    parse_directory(data.get(usize::try_from(dir).ok()?..)?, count)
}

/// Where the central directory is, from the end of a zip: how many entries it has, where it
/// starts and how long it is. `tail` is the file from `base` on, holding at least its last
/// 64 KB or so. `far` reads the 56 bytes at an offset before `base`, for a Zip64 record that
/// starts further back than the tail reaches.
fn directory(tail: &[u8], base: u64, far: &mut dyn FnMut(u64) -> Option<Vec<u8>>) -> Option<(u64, u64, u64)> {
    let floor = tail.len().saturating_sub(22 + 65535);
    let end = (floor..=tail.len().checked_sub(22)?).rev().find(|&i| u32_at(tail, i) == Some(0x0605_4b50))?;
    let mut count = u16_at(tail, end + 10)? as u64;
    let mut size = u32_at(tail, end + 12)? as u64;
    let mut dir = u32_at(tail, end + 16)? as u64;
    // Zip64: the real numbers are in a record of their own.
    if (count == 0xFFFF || size == 0xFFFF_FFFF || dir == 0xFFFF_FFFF) && end >= 20 && u32_at(tail, end - 20) == Some(0x0706_4b50) {
        let at = u64_at(tail, end - 12)?;
        let record = match at.checked_sub(base).and_then(|a| usize::try_from(a).ok()) {
            Some(a) => tail.get(a..a.saturating_add(56)).map(<[u8]>::to_vec),
            None => far(at),
        };
        if let Some(r) = record.filter(|r| u32_at(r, 0) == Some(0x0606_4b50)) {
            count = u64_at(&r, 32)?;
            size = u64_at(&r, 40)?;
            dir = u64_at(&r, 48)?;
        }
    }
    Some((count, dir, size))
}

/// A zip's entries read from the file a piece at a time: its end, then its central directory,
/// and nothing of the files themselves, so a big zip lists as quickly as a small one.
pub fn entries_from<R: std::io::Read + std::io::Seek>(file: &mut R) -> Option<Vec<Entry>> {
    use std::io::{Read, SeekFrom};
    let len = file.seek(SeekFrom::End(0)).ok()?;
    let base = len.saturating_sub(22 + 65535 + 76);
    let mut tail = Vec::new();
    file.seek(SeekFrom::Start(base)).ok()?;
    (&mut *file).take(len - base).read_to_end(&mut tail).ok()?;
    let (count, dir, size) = directory(&tail, base, &mut |at| {
        let mut r = Vec::new();
        file.seek(SeekFrom::Start(at)).ok()?;
        (&mut *file).take(56).read_to_end(&mut r).ok()?;
        Some(r)
    })?;
    // Past what any real directory needs (a million entries with long names), or past the end
    // of the file, the end record is damaged: reading that much could only fill memory.
    if size > MAX_DIRECTORY || dir.checked_add(size)? > len {
        return None;
    }
    // Most of the time the directory is already in the tail that was read.
    if dir >= base {
        let from = (dir - base) as usize;
        return parse_directory(tail.get(from..from + size as usize)?, count);
    }
    let mut d = Vec::new();
    file.seek(SeekFrom::Start(dir)).ok()?;
    (&mut *file).take(size).read_to_end(&mut d).ok()?;
    parse_directory(&d, count)
}

/// The entries of a central directory, which starts `data`.
fn parse_directory(data: &[u8], count: u64) -> Option<Vec<Entry>> {
    let mut out = Vec::new();
    let mut i = 0;
    for _ in 0..count.min(1_000_000) {
        if u32_at(data, i) != Some(0x0201_4b50) {
            break;
        }
        let flags = u16_at(data, i + 8)?;
        let method = u16_at(data, i + 10)?;
        let modified = dos_time(u16_at(data, i + 12)?, u16_at(data, i + 14)?);
        let mut packed = u32_at(data, i + 20)? as u64;
        let mut size = u32_at(data, i + 24)? as u64;
        let (n, e, c) = (u16_at(data, i + 28)? as usize, u16_at(data, i + 30)? as usize, u16_at(data, i + 32)? as usize);
        let mut offset = u32_at(data, i + 42)? as u64;
        let raw = data.get(i + 46..i + 46 + n)?;
        // Bit 11 says UTF-8; older zips use the DOS code page, which for plain names is the same.
        let name = if flags & 0x800 != 0 || std::str::from_utf8(raw).is_ok() { String::from_utf8_lossy(raw).into_owned() } else { raw.iter().map(|&b| cp437(b)).collect() };
        let name = name.replace('\\', "/");
        // Sizes too big for 32 bits are in the "extra" field, in this order.
        let extra = data.get(i + 46 + n..i + 46 + n + e)?;
        let mut k = 0;
        while k + 4 <= extra.len() {
            let (id, len) = (u16_at(extra, k)?, u16_at(extra, k + 2)? as usize);
            if id == 1 {
                let mut at = k + 4;
                if size == 0xFFFF_FFFF {
                    size = u64_at(extra, at).unwrap_or(size);
                    at += 8;
                }
                if packed == 0xFFFF_FFFF {
                    packed = u64_at(extra, at).unwrap_or(packed);
                    at += 8;
                }
                if offset == 0xFFFF_FFFF {
                    offset = u64_at(extra, at).unwrap_or(offset);
                }
            }
            k += 4 + len;
        }
        out.push(Entry { name, method, packed, size, modified, encrypted: flags & 1 != 0, offset });
        i += 46 + n + e + c;
    }
    // Entries promised and none found where they should be: not an empty zip, a damaged one. One
    // cut off partway still lists what it has.
    if out.is_empty() && count > 0 {
        return None;
    }
    Some(out)
}

/// A byte of the DOS code page zips used before UTF-8: ASCII as is, the rest as the nearest
/// letter where there is one.
pub(crate) fn cp437(b: u8) -> char {
    const HIGH: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒáíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{A0}";
    if b < 0x80 { b as char } else { HIGH.chars().nth(b as usize - 0x80).unwrap_or('?') }
}

/// One file's bytes, unpacked.
pub fn read(data: &[u8], e: &Entry) -> Result<Vec<u8>, String> {
    let bad = || "The file is damaged.".to_string();
    if e.encrypted {
        return Err("The file is locked with a password.".into());
    }
    let offset = e.offset as usize;
    if u32_at(data, offset) != Some(0x0403_4b50) {
        return Err(bad());
    }
    let (n, x) = (u16_at(data, offset + 26).ok_or_else(bad)? as usize, u16_at(data, offset + 28).ok_or_else(bad)? as usize);
    let start = offset + 30 + n + x;
    let packed = data.get(start..start.checked_add(e.packed as usize).ok_or_else(bad)?).ok_or_else(bad)?;
    match e.method {
        0 => Ok(packed.to_vec()),
        8 => miniz_oxide::inflate::decompress_to_vec_with_limit(packed, MAX_PART).map_err(|_| bad()),
        _ => Err("The file is packed in a way View can't read.".into()),
    }
}

/// The entry with this path, ignoring case and a leading slash.
pub fn find<'a>(entries: &'a [Entry], name: &str) -> Option<&'a Entry> {
    let name = name.trim_start_matches('/');
    entries.iter().find(|e| e.name.eq_ignore_ascii_case(name))
}

/// A file's bytes as text, by its path in the zip.
pub fn read_text(data: &[u8], entries: &[Entry], name: &str) -> Option<String> {
    let bytes = read(data, find(entries, name)?).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// A line of a zip's contents, as a tree: a folder or a file.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    /// Its own name, without the folders it's in.
    pub name: String,
    pub depth: usize,
    pub folder: bool,
    /// Unpacked; for a folder, everything in it.
    pub size: u64,
    /// For a folder, the newest thing in it.
    pub modified: Option<(u16, u8, u8, u8, u8)>,
    /// For a folder: the index just past the last thing inside it.
    pub end: usize,
    /// For a folder: how many files are inside it, at any depth.
    pub files: usize,
    pub locked: bool,
}

/// What's in a zip, folders first and names in natural order, as the lines of a tree, each
/// folder followed by what's in it. With it, a line that sums it up.
pub struct Tree {
    pub nodes: Vec<Node>,
    pub summary: String,
    /// There was more than `max` lines' worth; the rest are left out.
    pub cut: bool,
}

/// Something to go in a tree, from any kind of archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// Its path inside the archive, with forward slashes. A folder's ends with one.
    pub name: String,
    pub size: u64,
    pub modified: Option<Stamp>,
    pub locked: bool,
}

struct Leaf {
    size: u64,
    modified: Option<Stamp>,
    locked: bool,
}

#[derive(Default)]
struct Dir {
    dirs: Vec<(String, Dir)>,
    files: Vec<(String, Leaf)>,
    // Where each folder is in `dirs`, so a folder holding a hundred thousand folders is still quick.
    index: std::collections::HashMap<String, usize>,
}

impl Dir {
    fn dir(&mut self, name: &str) -> &mut Dir {
        let i = match self.index.get(name) {
            Some(&i) => i,
            None => {
                self.index.insert(name.to_string(), self.dirs.len());
                self.dirs.push((name.to_string(), Dir::default()));
                self.dirs.len() - 1
            }
        };
        &mut self.dirs[i].1
    }

    /// Lay it out into `out`; returns its file count, size and newest date.
    fn flatten(&mut self, depth: usize, out: &mut Vec<Node>, max: usize) -> (usize, u64, Option<Stamp>) {
        self.dirs.sort_by(|a, b| crate::natural::compare(&a.0, &b.0));
        self.files.sort_by(|a, b| crate::natural::compare(&a.0, &b.0));
        let (mut files, mut size, mut newest) = (0, 0u64, None);
        for (name, d) in self.dirs.iter_mut() {
            let at = out.len();
            if at < max {
                out.push(Node { name: name.clone(), depth, folder: true, size: 0, modified: None, end: 0, files: 0, locked: false });
            }
            let (f, s, m) = d.flatten(depth + 1, out, max);
            let end = out.len();
            if let Some(n) = out.get_mut(at).filter(|_| at < max) {
                n.files = f;
                n.size = s;
                n.modified = m;
                n.end = end;
            }
            files += f;
            size = size.saturating_add(s);
            newest = newest.max(m);
        }
        for (name, e) in &self.files {
            if out.len() < max {
                out.push(Node { name: name.clone(), depth, folder: false, size: e.size, modified: e.modified, end: out.len() + 1, files: 0, locked: e.locked });
            }
            files += 1;
            size = size.saturating_add(e.size);
            newest = newest.max(e.modified);
        }
        (files, size, newest)
    }
}

/// A zip's contents as a tree, at most `max` lines of it. `None` if it isn't a zip.
pub fn tree(data: &[u8], max: usize) -> Option<Tree> {
    tree_of_entries(entries(data)?, max)
}

/// The same, read from a file a piece at a time with [`entries_from`].
pub fn tree_from<R: std::io::Read + std::io::Seek>(file: &mut R, max: usize) -> Option<Tree> {
    tree_of_entries(entries_from(file)?, max)
}

fn tree_of_entries(list: Vec<Entry>, max: usize) -> Option<Tree> {
    let packed: u64 = list.iter().filter(|e| !e.is_dir()).map(|e| e.packed).sum();
    let items: Vec<Item> = list.into_iter().map(|e| Item { name: e.name, size: e.size, modified: e.modified, locked: e.encrypted }).collect();
    Some(tree_of(&items, packed, max))
}

/// Any archive's contents as a tree, at most `max` lines of it, with `packed` the bytes they
/// take up in the archive. Mac clutter (`__MACOSX`, `.DS_Store`) is left out.
pub fn tree_of(items: &[Item], packed: u64, max: usize) -> Tree {
    let mut root = Dir::default();
    for e in items {
        let path = e.name.trim_start_matches('/');
        if path.starts_with("__MACOSX/") || path.rsplit('/').next() == Some(".DS_Store") {
            continue;
        }
        let mut parts: Vec<String> = path.trim_end_matches('/').split('/').filter(|p| !p.is_empty() && *p != ".").map(str::to_string).collect();
        // The tree is walked by recursion, so a name made of thousands of folders (a 64 KB
        // name can be) would run out of stack: past MAX_DEPTH, the rest is one long name.
        if parts.len() > MAX_DEPTH {
            let rest = parts.split_off(MAX_DEPTH - 1).join("/");
            parts.push(rest);
        }
        let Some((last, dirs)) = parts.split_last() else { continue };
        let mut d = &mut root;
        for p in dirs {
            d = d.dir(p);
        }
        if e.name.ends_with('/') {
            d.dir(last);
        } else {
            d.files.push((last.clone(), Leaf { size: e.size, modified: e.modified, locked: e.locked }));
        }
    }
    let mut nodes = Vec::new();
    let (files, size, _) = root.flatten(0, &mut nodes, max);
    let folders = count_folders(&root);
    let count = |n: usize, one: &str, many: &str| if n == 1 { format!("1 {one}") } else { format!("{n} {many}") };
    let mut summary = count(files, "file", "files");
    if folders > 0 {
        summary.push_str(&format!(" in {}", count(folders, "folder", "folders")));
    }
    if files > 0 {
        summary.push_str(&format!("  ·  {}", crate::human_bytes(size)));
        if packed < size {
            summary.push_str(&format!(", {} packed", crate::human_bytes(packed)));
        }
    }
    let cut = files + folders > nodes.len();
    Tree { nodes, summary, cut }
}

fn count_folders(d: &Dir) -> usize {
    d.dirs.iter().map(|(_, sub)| 1 + count_folders(sub)).sum()
}

/// An archive's date as Explorer shows it in short: "2 Mar 2024".
pub fn date_text(m: Stamp) -> String {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    format!("{} {} {}", m.2, MONTHS[(m.1 as usize).clamp(1, 12) - 1], m.0)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A zip holding `files`, the first stored and the rest deflated.
    pub fn zip(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut dir = Vec::new();
        for (i, (name, body)) in files.iter().enumerate() {
            let (method, packed) = if i == 0 { (0u16, body.to_vec()) } else { (8u16, miniz_oxide::deflate::compress_to_vec(body, 6)) };
            let offset = out.len() as u32;
            // 14:30 on 2 March 2024.
            let (time, date) = ((14u16 << 11) | (30 << 5), ((2024u16 - 1980) << 9) | (3 << 5) | 2);
            out.extend(0x0403_4b50u32.to_le_bytes());
            out.extend([20, 0, 0, 0]);
            out.extend(method.to_le_bytes());
            out.extend(time.to_le_bytes());
            out.extend(date.to_le_bytes());
            out.extend([0u8; 4]); // crc
            out.extend((packed.len() as u32).to_le_bytes());
            out.extend((body.len() as u32).to_le_bytes());
            out.extend((name.len() as u16).to_le_bytes());
            out.extend(0u16.to_le_bytes());
            out.extend(name.as_bytes());
            out.extend(&packed);
            dir.extend(0x0201_4b50u32.to_le_bytes());
            dir.extend([20, 0, 20, 0, 0, 0]);
            dir.extend(method.to_le_bytes());
            dir.extend(time.to_le_bytes());
            dir.extend(date.to_le_bytes());
            dir.extend([0u8; 4]);
            dir.extend((packed.len() as u32).to_le_bytes());
            dir.extend((body.len() as u32).to_le_bytes());
            dir.extend((name.len() as u16).to_le_bytes());
            dir.extend([0u8; 12]); // extra, comment, disk, attributes
            dir.extend(offset.to_le_bytes());
            dir.extend(name.as_bytes());
        }
        let at = out.len() as u32;
        out.extend(&dir);
        out.extend(0x0605_4b50u32.to_le_bytes());
        out.extend([0u8; 4]);
        out.extend((files.len() as u16).to_le_bytes());
        out.extend((files.len() as u16).to_le_bytes());
        out.extend((dir.len() as u32).to_le_bytes());
        out.extend(at.to_le_bytes());
        out.extend([0u8; 2]);
        out
    }

    #[test]
    fn lists_and_reads_stored_and_deflated_files() {
        let data = zip(&[("a.txt", b"hello"), ("dir/", b""), ("dir/b.txt", &b"world ".repeat(100))]);
        assert!(is_zip(&data));
        let list = entries(&data).unwrap();
        assert_eq!(list.len(), 3);
        assert!(list[1].is_dir());
        assert_eq!(list[2].size, 600);
        assert!(list[2].packed < 600);
        assert_eq!(list[0].modified, Some((2024, 3, 2, 14, 30)));
        assert_eq!(read(&data, &list[0]).unwrap(), b"hello");
        assert_eq!(read_text(&data, &list, "/DIR/B.TXT").unwrap().len(), 600);
        assert!(entries(b"not a zip at all, just some words").is_none());
    }

    #[test]
    fn listed_from_a_file_the_same_as_from_memory() {
        let names: Vec<(String, Vec<u8>)> = (0..3000).map(|i| (format!("folder {}/file {i}.txt", i % 7), vec![b'x'; i % 50])).collect();
        let parts: Vec<(&str, &[u8])> = names.iter().map(|(n, d)| (n.as_str(), d.as_slice())).collect();
        // Big enough that its directory starts well before the last 64 KB.
        let data = zip(&parts);
        assert!(data.len() > 200_000);
        let from_file = entries_from(&mut std::io::Cursor::new(&data)).unwrap();
        assert_eq!(from_file, entries(&data).unwrap());
        assert_eq!(from_file.len(), 3000);
        let small = zip(&[("a.txt", b"hello")]);
        assert_eq!(entries_from(&mut std::io::Cursor::new(&small)).unwrap(), entries(&small).unwrap());
        assert!(entries_from(&mut std::io::Cursor::new(b"not a zip at all")).is_none());
        // A damaged end record claiming a directory far bigger than the file: nothing is read.
        let mut broken = data.clone();
        let end = broken.len() - 22;
        broken[end + 12..end + 16].copy_from_slice(&u32::MAX.to_le_bytes());
        broken[end + 16..end + 20].copy_from_slice(&0u32.to_le_bytes());
        assert!(entries_from(&mut std::io::Cursor::new(&broken)).is_none());
    }

    #[test]
    fn thousands_of_folders_deep_dont_run_out_of_stack() {
        let name = "d/".repeat(30_000) + "file.txt";
        let t = tree_of(&[Item { name, size: 1, modified: None, locked: false }], 1, 100);
        assert_eq!(t.nodes.len(), MAX_DEPTH.min(100));
    }

    #[test]
    fn a_tree_of_folders_and_files() {
        let data = zip(&[
            ("b.txt", b"hello"),
            ("photos/2024/z.jpg", b"123"),
            ("photos/a10.jpg", b"1234"),
            ("photos/a9.jpg", b"12"),
            ("empty/", b""),
            ("__MACOSX/photos/._a9.jpg", b"junk"),
            ("photos/.DS_Store", b"junk"),
        ]);
        let t = tree(&data, 100).unwrap();
        let lines: Vec<String> = t.nodes.iter().map(|n| format!("{}{}{}", "  ".repeat(n.depth), n.name, if n.folder { "/" } else { "" })).collect();
        assert_eq!(lines, ["empty/", "photos/", "  2024/", "    z.jpg", "  a9.jpg", "  a10.jpg", "b.txt"]);
        let photos = &t.nodes[1];
        assert_eq!((photos.files, photos.size, photos.end), (3, 9, 6));
        assert_eq!(t.nodes[2].end, 4);
        assert_eq!(t.nodes[0].end, 1);
        assert!(t.summary.starts_with("4 files in 3 folders  ·  14 bytes"), "{}", t.summary);
        assert!(!t.cut);
        let small = tree(&data, 3).unwrap();
        assert_eq!(small.nodes.len(), 3);
        assert!(small.cut);
        assert_eq!(date_text((2024, 3, 2, 14, 30)), "2 Mar 2024");
    }
}
