//! Archives that aren't zips: what's in a 7z, a RAR, or a tarball (plain, or packed with gzip,
//! bzip2, xz or Zstandard), as the same list a zip gets. Only names, sizes and dates are read:
//! nothing is unpacked beyond what finding those takes. A tarball packed whole has to be
//! unpacked from start to end to find its names, so that stops after a while and says so.

use crate::zip::{Item, Stamp, cp437, dos_time};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::time::Instant;

/// The most entries read from one archive.
const MAX_ITEMS: usize = 1_000_000;

pub struct Listing {
    pub items: Vec<Item>,
    /// Reading stopped early (it took too long, or the file is cut short): there may be more.
    pub partial: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Problem {
    /// Not an archive View knows.
    Unknown,
    Damaged,
    /// Even its list of names is locked with a password.
    Locked,
}

pub struct Limits<'a> {
    /// Stop reading at this moment, and return what's been found.
    pub deadline: Option<Instant>,
    /// Local time for a moment given as seconds since 1970, UTC.
    pub local: &'a dyn Fn(i64) -> Option<Stamp>,
}

impl Limits<'_> {
    fn expired(&self) -> bool {
        self.deadline.is_some_and(|d| Instant::now() >= d)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    SevenZip,
    Rar,
    Tar,
    Gzip,
    Bzip2,
    Xz,
    Zstd,
}

/// Which archive these first bytes of a file start. A tar needs its first 512.
pub fn sniff(head: &[u8]) -> Option<Format> {
    if head.starts_with(b"7z\xBC\xAF\x27\x1C") {
        Some(Format::SevenZip)
    } else if head.starts_with(b"Rar!\x1A\x07") {
        Some(Format::Rar)
    } else if head.starts_with(&[0x1F, 0x8B, 8]) {
        Some(Format::Gzip)
    } else if head.starts_with(b"BZh") && head.get(3).is_some_and(|b| (b'1'..=b'9').contains(b)) {
        Some(Format::Bzip2)
    } else if head.starts_with(b"\xFD7zXZ\0") {
        Some(Format::Xz)
    } else if head.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) {
        Some(Format::Zstd)
    } else if tar_header_ok(head) {
        Some(Format::Tar)
    } else {
        None
    }
}

/// What's in the archive `file`, which is called `name` (for naming what a lone packed file
/// holds: `notes.txt.gz` holds `notes.txt`).
pub fn list<R: Read + Seek>(file: &mut R, name: &str, limits: &Limits) -> Result<Listing, Problem> {
    let mut head = [0u8; 512];
    let n = read_full(file, &mut head).map_err(|_| Problem::Damaged)?;
    file.seek(SeekFrom::Start(0)).map_err(|_| Problem::Damaged)?;
    match sniff(&head[..n]).ok_or(Problem::Unknown)? {
        Format::SevenZip => seven_zip(file, limits),
        Format::Rar => rar(file, limits),
        Format::Tar => Ok(tar(&mut Seeking(BufReader::new(file)), limits)),
        packed => stream(file, packed, name, limits),
    }
}

/// Seconds since 1970 as a date and time, in UTC: for when the system's own time zone isn't
/// to hand.
pub fn utc_stamp(secs: i64) -> Option<Stamp> {
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    (1..=9999).contains(&y).then_some((y as u16, m as u8, d as u8, (rem / 3600) as u8, (rem % 3600 / 60) as u8))
}

/// Windows' file time (100 ns steps since 1601) as seconds since 1970.
fn filetime_secs(t: u64) -> i64 {
    (t / 10_000_000) as i64 - 11_644_473_600
}

/// Fill `buf` from `r`; how much of it was filled, which is less only at the end.
fn read_full(r: &mut (impl Read + ?Sized), buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

// ---- Tar ----

/// Something to read a tar from that can pass over a file's bytes: by seeking, or, inside a
/// packed stream, only by unpacking them.
trait Skip: Read {
    /// False if it ran out of time or of file.
    fn skip(&mut self, n: u64, limits: &Limits) -> bool;
}

struct Seeking<R>(BufReader<R>);

impl<R: Read> Read for Seeking<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl<R: Read + Seek> Skip for Seeking<R> {
    fn skip(&mut self, n: u64, _: &Limits) -> bool {
        i64::try_from(n).is_ok_and(|n| self.0.seek_relative(n).is_ok())
    }
}

struct Flowing<R>(R);

impl<R: Read> Read for Flowing<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl<R: Read> Skip for Flowing<R> {
    fn skip(&mut self, n: u64, limits: &Limits) -> bool {
        drain(&mut self.0, n, limits) == (n, true)
    }
}

/// Read and drop up to `n` bytes. How many went by, and whether it wasn't time that stopped it.
fn drain(r: &mut impl Read, n: u64, limits: &Limits) -> (u64, bool) {
    let mut buf = vec![0u8; 1 << 16];
    let (mut done, mut since) = (0u64, 0u64);
    while done < n {
        let want = (n - done).min(buf.len() as u64) as usize;
        match r.read(&mut buf[..want]) {
            Ok(0) => break,
            Ok(k) => done += k as u64,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
        // Looking at the clock every few megabytes is plenty.
        if done - since >= 4 << 20 {
            since = done;
            if limits.expired() {
                return (done, false);
            }
        }
    }
    (done, true)
}

/// A number in a tar header: octal digits, or, for ones too big for those, plain binary with
/// the top bit set.
fn tar_number(field: &[u8]) -> u64 {
    match field.first() {
        Some(b) if b & 0x80 != 0 => {
            if b & 0x40 != 0 {
                return 0;
            }
            // The last eight bytes hold all a u64 can; in a short field the first has the flag.
            let short = field.len() <= 8;
            field[field.len().saturating_sub(8)..].iter().enumerate().fold(0u64, |n, (i, &b)| {
                let b = if i == 0 && short { b & 0x7F } else { b };
                (n << 8) | b as u64
            })
        }
        _ => field.iter().skip_while(|b| **b == b' ' || **b == 0).take_while(|b| (b'0'..=b'7').contains(b)).fold(0u64, |n, b| n.wrapping_mul(8).wrapping_add((b - b'0') as u64)),
    }
}

/// Whether these 512 bytes are a tar header: its checksum adds up.
fn tar_header_ok(h: &[u8]) -> bool {
    if h.len() < 512 {
        return false;
    }
    let h = &h[..512];
    let stored = tar_number(&h[148..156]);
    let sum = |signed: bool| -> i64 { h.iter().enumerate().map(|(i, &b)| if (148..156).contains(&i) { 32 } else if signed { b as i8 as i64 } else { b as i64 }).sum() };
    // Some old tars added the bytes up as signed numbers.
    stored != 0 && (sum(false) == stored as i64 || sum(true) == stored as i64)
}

fn c_string(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).into_owned()
}

/// The path, size and time a pax header gives the file after it: lines of `length key=value`.
fn pax(data: &[u8]) -> (Option<String>, Option<u64>, Option<i64>) {
    let (mut path, mut size, mut time) = (None, None, None);
    let mut at = 0;
    while at < data.len() {
        let Some(space) = data[at..].iter().position(|&b| b == b' ') else { break };
        let Some(len) = std::str::from_utf8(&data[at..at + space]).ok().and_then(|s| s.parse::<usize>().ok()) else { break };
        let Some(record) = data.get(at + space + 1..at + len) else { break };
        if len <= space {
            break;
        }
        let record = record.strip_suffix(b"\n").unwrap_or(record);
        if let Some(eq) = record.iter().position(|&b| b == b'=') {
            let value = String::from_utf8_lossy(&record[eq + 1..]);
            match &record[..eq] {
                b"path" => path = Some(value.into_owned()),
                b"size" => size = value.parse().ok(),
                b"mtime" => time = value.split('.').next().and_then(|s| s.parse().ok()),
                _ => {}
            }
        }
        at += len;
    }
    (path, size, time)
}

fn tar(src: &mut dyn Skip, limits: &Limits) -> Listing {
    let mut items = Vec::new();
    let mut partial = false;
    let mut long_name: Option<String> = None;
    let mut extra = (None, None, None);
    loop {
        if limits.expired() || items.len() >= MAX_ITEMS {
            partial = true;
            break;
        }
        let mut h = [0u8; 512];
        match read_full(src, &mut h) {
            Ok(512) => {}
            Ok(0) => break,
            _ => {
                partial = true;
                break;
            }
        }
        // The end is two empty blocks; one is enough to stop at.
        if h.iter().all(|&b| b == 0) {
            break;
        }
        if !tar_header_ok(&h) {
            partial = true;
            break;
        }
        let size = tar_number(&h[124..136]);
        let kind = h[156];
        let padded = |n: u64| n.checked_next_multiple_of(512).unwrap_or(u64::MAX);
        // A long name, or pax's fuller details, for the entry that follows.
        if matches!(kind, b'L' | b'K' | b'x' | b'g') {
            if size > 1 << 20 {
                if !src.skip(padded(size), limits) {
                    partial = true;
                    break;
                }
                continue;
            }
            let mut data = vec![0u8; padded(size) as usize];
            if read_full(src, &mut data).ok() != Some(data.len()) {
                partial = true;
                break;
            }
            data.truncate(size as usize);
            match kind {
                b'L' => long_name = Some(c_string(&data)),
                b'x' => extra = pax(&data),
                _ => {}
            }
            continue;
        }
        let (pax_path, pax_size, pax_time) = std::mem::take(&mut extra);
        let mut name = long_name.take().or(pax_path).unwrap_or_else(|| {
            let name = c_string(&h[..100]);
            let prefix = if &h[257..263] == b"ustar\0" { c_string(&h[345..500]) } else { String::new() };
            if prefix.is_empty() { name } else { format!("{prefix}/{name}") }
        });
        let size = pax_size.unwrap_or(size);
        let time = pax_time.or(Some(tar_number(&h[136..148]) as i64)).filter(|t| *t > 0);
        // Links, devices and folders have no bytes of their own, whatever their size says.
        let has_data = !(b'1'..=b'6').contains(&kind);
        let folder = kind == b'5' || name.ends_with('/');
        if folder && !name.ends_with('/') {
            name.push('/');
        }
        // A volume's label isn't a file.
        if kind != b'V' {
            items.push(Item { name, size: if folder || !has_data { 0 } else { size }, modified: time.and_then(limits.local), locked: false });
        }
        if has_data && size > 0 && !src.skip(padded(size), limits) {
            partial = true;
            break;
        }
    }
    Listing { items, partial }
}

// ---- Tarballs and lone files packed with gzip, bzip2, xz or Zstandard ----

/// Zstandard, one frame after another: a file may be several joined together.
struct ZstdFrames<R: BufRead> {
    now: Option<ruzstd::decoding::StreamingDecoder<R, ruzstd::decoding::FrameDecoder>>,
    rest: Option<R>,
}

impl<R: BufRead> Read for ZstdFrames<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.now.is_none() {
                let Some(mut rest) = self.rest.take() else { return Ok(0) };
                if rest.fill_buf()?.is_empty() {
                    return Ok(0);
                }
                self.now = Some(ruzstd::decoding::StreamingDecoder::new(rest).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{e:?}")))?);
            }
            let n = self.now.as_mut().unwrap().read(buf)?;
            if n > 0 || buf.is_empty() {
                return Ok(n);
            }
            self.rest = self.now.take().map(|d| d.into_inner());
        }
    }
}

fn stream<R: Read + Seek>(file: &mut R, format: Format, name: &str, limits: &Limits) -> Result<Listing, Problem> {
    let raw = BufReader::with_capacity(1 << 16, file);
    let mut unpacked: Box<dyn Read + '_> = match format {
        Format::Gzip => Box::new(flate2::bufread::MultiGzDecoder::new(raw)),
        Format::Bzip2 => Box::new(bzip2::bufread::MultiBzDecoder::new(raw)),
        Format::Xz => Box::new(lzma_rust2::XzReader::new(raw, true)),
        Format::Zstd => Box::new(ZstdFrames { now: None, rest: Some(raw) }),
        _ => return Err(Problem::Unknown),
    };
    let mut head = [0u8; 512];
    let n = read_full(&mut unpacked, &mut head).map_err(|_| Problem::Damaged)?;
    if tar_header_ok(&head[..n]) {
        return Ok(tar(&mut Flowing(io::Cursor::new(head).chain(unpacked)), limits));
    }
    // Not a tarball: one file, packed on its own. Its size is how much comes out.
    let (more, finished) = drain(&mut unpacked, u64::MAX, limits);
    let inner = match name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem,
        _ => name,
    };
    Ok(Listing { items: vec![Item { name: inner.to_string(), size: n as u64 + more, modified: None, locked: false }], partial: !finished })
}

// ---- 7z ----

fn seven_zip<R: Read + Seek>(file: &mut R, limits: &Limits) -> Result<Listing, Problem> {
    use sevenz_rust2::{Archive, Error, Password};
    // Its list of names can itself be packed; a damaged one could ask for any amount of memory
    // to unpack it. 512 MB is far past what real headers need.
    let archive = match Archive::read_with_memory_limit(file, &Password::empty(), 512 << 10) {
        Ok(a) => a,
        Err(Error::PasswordRequired | Error::MaybeBadPassword(_)) => return Err(Problem::Locked),
        // Built without the means to unlock anything, so a locked list of names shows up as
        // a way of packing it doesn't know.
        Err(e) if e.to_string().to_ascii_uppercase().contains("AES") => return Err(Problem::Locked),
        Err(_) => return Err(Problem::Damaged),
    };
    let mut items = Vec::new();
    for (i, f) in archive.files.iter().enumerate().take(MAX_ITEMS) {
        if f.is_anti_item {
            continue;
        }
        let mut name = f.name.replace('\\', "/");
        if f.is_directory && !name.ends_with('/') {
            name.push('/');
        }
        let modified = f.has_last_modified_date.then(|| filetime_secs(u64::from(f.last_modified_date))).and_then(limits.local);
        items.push(Item { name, size: if f.is_directory { 0 } else { f.size }, modified, locked: archive.is_file_encrypted(i) });
    }
    Ok(Listing { partial: archive.files.len() > MAX_ITEMS, items })
}

// ---- RAR ----

/// Reading through a block's bytes. Every read is `None` past the end.
struct Cur<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Cur<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.b.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(s)
    }

    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }

    fn u16(&mut self) -> Option<u16> {
        self.take(2).map(|b| u16::from_le_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> Option<u32> {
        self.take(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u64(&mut self) -> Option<u64> {
        self.take(8).map(|b| u64::from_le_bytes(b.try_into().unwrap()))
    }

    /// RAR 5's numbers: seven bits a byte, low ones first, the top bit saying there's more.
    fn vint(&mut self) -> Option<u64> {
        let mut n = 0u64;
        for shift in (0..70).step_by(7) {
            let b = self.u8()?;
            if shift < 64 {
                n |= ((b & 0x7F) as u64) << shift;
            }
            if b & 0x80 == 0 {
                return Some(n);
            }
        }
        None
    }
}

fn rar<R: Read + Seek>(file: &mut R, limits: &Limits) -> Result<Listing, Problem> {
    let mut r = BufReader::new(file);
    let mut sig = [0u8; 8];
    if read_full(&mut r, &mut sig).ok() != Some(8) {
        return Err(Problem::Damaged);
    }
    match (sig[6], sig[7]) {
        (1, 0) => rar5(&mut r, limits),
        // The eighth byte belongs to the first block.
        (0, _) => {
            r.seek_relative(-1).map_err(|_| Problem::Damaged)?;
            rar4(&mut r, limits)
        }
        _ => Err(Problem::Unknown),
    }
}

/// A file's block in a RAR 5: its name, whether it's a folder, its size, when it was changed
/// (seconds since 1970) and whether it's locked.
fn rar5_file(h: &[u8], mut c: Cur, extra: usize) -> Option<(String, bool, u64, Option<i64>, bool)> {
    let flags = c.vint()?;
    let size = c.vint()?;
    c.vint()?;
    let mut time = if flags & 2 != 0 { Some(c.u32()? as i64) } else { None };
    if flags & 4 != 0 {
        c.u32()?;
    }
    c.vint()?;
    c.vint()?;
    let len = c.vint()? as usize;
    let name = String::from_utf8_lossy(c.take(len)?).replace('\\', "/");
    let mut locked = false;
    // More about it, in records at the end of the block: locking, and finer times.
    if let Some(area) = h.len().checked_sub(extra).and_then(|at| h.get(at..)) {
        let mut e = Cur { b: area, at: 0 };
        while let Some(record) = e.vint().and_then(|n| e.take(n as usize)) {
            let mut rc = Cur { b: record, at: 0 };
            match rc.vint() {
                Some(1) => locked = true,
                Some(3) => {
                    let tf = rc.vint().unwrap_or(0);
                    if tf & 2 != 0 {
                        let t = if tf & 1 != 0 { rc.u32().map(|t| t as i64) } else { rc.u64().map(filetime_secs) };
                        time = t.or(time);
                    }
                }
                _ => {}
            }
        }
    }
    Some((name, flags & 1 != 0, if flags & 8 != 0 { 0 } else { size }, time, locked))
}

fn rar5<R: Read + Seek>(r: &mut BufReader<R>, limits: &Limits) -> Result<Listing, Problem> {
    let mut items = Vec::new();
    let mut partial = false;
    loop {
        if limits.expired() || items.len() >= MAX_ITEMS {
            partial = true;
            break;
        }
        // A checksum, then how long the block is, as one to three bytes.
        let mut crc = [0u8; 4];
        match read_full(r, &mut crc) {
            Ok(4) => {}
            Ok(0) => break,
            _ => {
                partial = true;
                break;
            }
        }
        let mut len = 0usize;
        let mut ok = false;
        for shift in [0, 7, 14] {
            let mut b = [0u8; 1];
            if read_full(r, &mut b).ok() != Some(1) {
                break;
            }
            len |= ((b[0] & 0x7F) as usize) << shift;
            if b[0] & 0x80 == 0 {
                ok = true;
                break;
            }
        }
        let mut h = vec![0u8; len];
        if !ok || len == 0 || read_full(r, &mut h).ok() != Some(len) {
            partial = true;
            break;
        }
        let mut c = Cur { b: &h, at: 0 };
        let (Some(kind), Some(flags)) = (c.vint(), c.vint()) else {
            partial = true;
            break;
        };
        let extra = if flags & 1 != 0 { c.vint().unwrap_or(0) as usize } else { 0 };
        let data = if flags & 2 != 0 { c.vint().unwrap_or(0) } else { 0 };
        match kind {
            2 => match rar5_file(&h, c, extra) {
                Some((mut name, folder, size, time, locked)) => {
                    if folder && !name.ends_with('/') {
                        name.push('/');
                    }
                    items.push(Item { name, size: if folder { 0 } else { size }, modified: time.and_then(limits.local), locked });
                }
                None => {
                    partial = true;
                    break;
                }
            },
            // Everything from here on is locked, names and all.
            4 => return Err(Problem::Locked),
            5 => break,
            _ => {}
        }
        if data > 0 && !i64::try_from(data).is_ok_and(|n| r.seek_relative(n).is_ok()) {
            partial = true;
            break;
        }
    }
    if items.is_empty() && partial { Err(Problem::Damaged) } else { Ok(Listing { items, partial }) }
}

/// A name in an older RAR that holds letters beyond its plain ones: the plain name, then the
/// rest packed against it.
fn rar4_name(field: &[u8]) -> String {
    let Some(zero) = field.iter().position(|&b| b == 0) else { return String::from_utf8_lossy(field).into_owned() };
    let (plain, packed) = (&field[..zero], &field[zero + 1..]);
    let mut c = Cur { b: packed, at: 0 };
    let Some(high) = c.u8() else { return plain.iter().map(|&b| cp437(b)).collect() };
    let high = (high as u16) << 8;
    let mut out: Vec<u16> = Vec::new();
    let (mut flags, mut bits) = (0u8, 0);
    let max = field.len().max(256) * 2;
    while c.at < packed.len() && out.len() < max {
        if bits == 0 {
            let Some(f) = c.u8() else { break };
            flags = f;
            bits = 8;
        }
        let step = match flags >> 6 {
            0 => c.u8().map(|b| out.push(b as u16)),
            1 => c.u8().map(|b| out.push(b as u16 | high)),
            2 => c.u16().map(|w| out.push(w)),
            _ => c.u8().and_then(|len| {
                if len & 0x80 != 0 {
                    let fix = c.u8()?;
                    for _ in 0..(len & 0x7F) as usize + 2 {
                        let b = plain.get(out.len()).copied().unwrap_or(0);
                        out.push(b.wrapping_add(fix) as u16 | high);
                    }
                } else {
                    for _ in 0..len as usize + 2 {
                        out.push(plain.get(out.len()).copied().unwrap_or(0) as u16);
                    }
                }
                Some(())
            }),
        };
        if step.is_none() {
            break;
        }
        flags <<= 2;
        bits -= 2;
    }
    String::from_utf16_lossy(&out)
}

fn rar4<R: Read + Seek>(r: &mut BufReader<R>, limits: &Limits) -> Result<Listing, Problem> {
    let mut items = Vec::new();
    let mut partial = false;
    loop {
        if limits.expired() || items.len() >= MAX_ITEMS {
            partial = true;
            break;
        }
        // A checksum, the block's kind, its flags and its length.
        let mut b = [0u8; 7];
        match read_full(r, &mut b) {
            Ok(7) => {}
            Ok(0) => break,
            _ => {
                partial = true;
                break;
            }
        }
        let (kind, flags, len) = (b[2], u16::from_le_bytes([b[3], b[4]]), u16::from_le_bytes([b[5], b[6]]) as usize);
        let mut rest = vec![0u8; len.saturating_sub(7)];
        if len < 7 || read_full(r, &mut rest).ok() != Some(rest.len()) {
            partial = true;
            break;
        }
        let mut c = Cur { b: &rest, at: 0 };
        let mut data = 0u64;
        match kind {
            // The archive's own block says if the blocks after it are locked.
            0x73 if flags & 0x80 != 0 => return Err(Problem::Locked),
            0x74 => {
                let file = (|| {
                    let (packed, size) = (c.u32()? as u64, c.u32()? as u64);
                    c.take(5)?;
                    let time = c.u32()?;
                    c.take(2)?;
                    let name_len = c.u16()? as usize;
                    c.u32()?;
                    let (high_packed, high_size) = if flags & 0x100 != 0 { (c.u32()? as u64, c.u32()? as u64) } else { (0, 0) };
                    let field = c.take(name_len)?;
                    let name = if flags & 0x200 != 0 {
                        rar4_name(field)
                    } else {
                        match std::str::from_utf8(field) {
                            Ok(s) => s.to_string(),
                            Err(_) => field.iter().map(|&b| cp437(b)).collect(),
                        }
                    };
                    Some((packed | high_packed << 32, size | high_size << 32, time, name.replace('\\', "/")))
                })();
                let Some((packed, size, time, mut name)) = file else {
                    partial = true;
                    break;
                };
                data = packed;
                let folder = flags & 0xE0 == 0xE0;
                if folder && !name.ends_with('/') {
                    name.push('/');
                }
                // Its time is already the clock on the wall where it was packed, as a zip's is.
                items.push(Item { name, size: if folder { 0 } else { size }, modified: dos_time(time as u16, (time >> 16) as u16), locked: flags & 4 != 0 });
            }
            0x7B => break,
            _ if flags & 0x8000 != 0 => data = c.u32().unwrap_or(0) as u64,
            _ => {}
        }
        if data > 0 && !i64::try_from(data).is_ok_and(|n| r.seek_relative(n).is_ok()) {
            partial = true;
            break;
        }
    }
    if items.is_empty() && partial { Err(Problem::Damaged) } else { Ok(Listing { items, partial }) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};

    fn limits() -> Limits<'static> {
        Limits { deadline: None, local: &utc_stamp }
    }

    fn names(l: &Listing) -> Vec<(&str, u64)> {
        l.items.iter().map(|i| (i.name.as_str(), i.size)).collect()
    }

    /// One tar block for `name`, of `kind`, saying `size` bytes follow.
    fn header(name: &str, kind: u8, size: usize, ustar: bool) -> Vec<u8> {
        let mut h = vec![0u8; 512];
        h[..name.len()].copy_from_slice(name.as_bytes());
        h[100..107].copy_from_slice(b"0000644");
        h[124..135].copy_from_slice(format!("{size:011o}").as_bytes());
        // 2 March 2024, 14:30 UTC.
        h[136..147].copy_from_slice(format!("{:011o}", 1_709_389_800u64).as_bytes());
        h[156] = kind;
        if ustar {
            h[257..263].copy_from_slice(b"ustar\0");
            h[263..265].copy_from_slice(b"00");
        }
        h[148..156].copy_from_slice(b"        ");
        let sum: u32 = h.iter().map(|&b| b as u32).sum();
        h[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
        h
    }

    fn entry(name: &str, kind: u8, body: &[u8]) -> Vec<u8> {
        let mut out = header(name, kind, body.len(), true);
        out.extend(body);
        out.resize(out.len().next_multiple_of(512), 0);
        out
    }

    fn tarball() -> Vec<u8> {
        let long = format!("deep/{}/end.txt", "x".repeat(150));
        let mut t = Vec::new();
        t.extend(entry("docs/", b'5', b""));
        t.extend(entry("docs/a.txt", b'0', b"hello"));
        t.extend(entry("././@LongLink", b'L', format!("{long}\0").as_bytes()));
        t.extend(entry("deep/short", b'0', &[7u8; 600]));
        let record = "path=pax/ünï.txt\n";
        let record = format!("{} {record}", record.len() + 3);
        t.extend(entry("PaxHeader", b'x', record.as_bytes()));
        t.extend(entry("pax/plain.txt", b'0', b"abc"));
        t.extend(entry("docs/link", b'2', b""));
        t.extend([0u8; 1024]);
        t
    }

    fn check_tarball(l: &Listing) {
        let long = format!("deep/{}/end.txt", "x".repeat(150));
        assert_eq!(names(l), [("docs/", 0), ("docs/a.txt", 5), (long.as_str(), 600), ("pax/ünï.txt", 3), ("docs/link", 0)]);
        assert_eq!(l.items[1].modified, Some((2024, 3, 2, 14, 30)));
        assert!(!l.partial);
    }

    #[test]
    fn a_plain_tar() {
        let data = tarball();
        assert_eq!(sniff(&data), Some(Format::Tar));
        check_tarball(&list(&mut Cursor::new(&data), "a.tar", &limits()).unwrap());
        // Cut off in the middle of a file: what came before it is still listed.
        let cut = list(&mut Cursor::new(&data[..512 * 2 + 100]), "a.tar", &limits()).unwrap();
        assert_eq!(names(&cut), [("docs/", 0), ("docs/a.txt", 5)]);
        assert_eq!(list(&mut Cursor::new(b"just some words, not an archive".to_vec()), "a.tar", &limits()).err(), Some(Problem::Unknown));
    }

    #[test]
    fn tarballs_packed_four_ways() {
        let data = tarball();
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(&data).unwrap();
        let gz = gz.finish().unwrap();
        assert_eq!(sniff(&gz), Some(Format::Gzip));
        check_tarball(&list(&mut Cursor::new(gz), "a.tgz", &limits()).unwrap());

        let mut bz = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::default());
        bz.write_all(&data).unwrap();
        let bz = bz.finish().unwrap();
        assert_eq!(sniff(&bz), Some(Format::Bzip2));
        check_tarball(&list(&mut Cursor::new(bz), "a.tar.bz2", &limits()).unwrap());

        let mut xz = lzma_rust2::XzWriter::new(Vec::new(), lzma_rust2::XzOptions::default()).unwrap();
        xz.write_all(&data).unwrap();
        let xz = xz.finish().unwrap();
        assert_eq!(sniff(&xz), Some(Format::Xz));
        check_tarball(&list(&mut Cursor::new(xz), "a.tar.xz", &limits()).unwrap());

        let zst = ruzstd::encoding::compress_to_vec(&data[..], ruzstd::encoding::CompressionLevel::Fastest);
        assert_eq!(sniff(&zst), Some(Format::Zstd));
        check_tarball(&list(&mut Cursor::new(zst), "a.tar.zst", &limits()).unwrap());
    }

    #[test]
    fn a_lone_packed_file() {
        let body = b"a line of a log\n".repeat(1000);
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(&body).unwrap();
        let mut gz = gz.finish().unwrap();
        // Two joined together are one file, as gunzip has it.
        gz.extend(gz.clone());
        let l = list(&mut Cursor::new(gz), "server.log.gz", &limits()).unwrap();
        assert_eq!(names(&l), [("server.log", 32_000)]);
        let two = [ruzstd::encoding::compress_to_vec(&body[..], ruzstd::encoding::CompressionLevel::Fastest), ruzstd::encoding::compress_to_vec(&body[..], ruzstd::encoding::CompressionLevel::Fastest)].concat();
        let l = list(&mut Cursor::new(two), "server.log.zst", &limits()).unwrap();
        assert_eq!(names(&l), [("server.log", 32_000)]);
    }

    #[test]
    fn a_seven_zip() {
        let mut out = Cursor::new(Vec::new());
        {
            let mut w = sevenz_rust2::ArchiveWriter::new(&mut out).unwrap();
            w.push_archive_entry::<&[u8]>(sevenz_rust2::ArchiveEntry::new_directory("photos"), None).unwrap();
            w.push_archive_entry(sevenz_rust2::ArchiveEntry::new_file("photos/a.txt"), Some(&b"hello there"[..])).unwrap();
            w.push_archive_entry(sevenz_rust2::ArchiveEntry::new_file("b.bin"), Some(&[1u8; 5000][..])).unwrap();
            w.finish().unwrap();
        }
        let data = out.into_inner();
        assert_eq!(sniff(&data), Some(Format::SevenZip));
        let l = list(&mut Cursor::new(&data), "a.7z", &limits()).unwrap();
        assert_eq!(names(&l), [("photos/", 0), ("photos/a.txt", 11), ("b.bin", 5000)]);
        assert_eq!(list(&mut Cursor::new(&data[..40]), "a.7z", &limits()).err(), Some(Problem::Damaged));
    }

    fn vint(mut n: u64) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let b = (n & 0x7F) as u8;
            n >>= 7;
            if n == 0 {
                out.push(b);
                return out;
            }
            out.push(b | 0x80);
        }
    }

    /// A RAR 5 block: a checksum (not checked), its length, then `body`, then `data`.
    fn block5(body: &[u8], data: &[u8]) -> Vec<u8> {
        let mut out = vec![0u8; 4];
        out.extend(vint(body.len() as u64));
        out.extend(body);
        out.extend(data);
        out
    }

    fn file5(name: &str, folder: bool, data: &[u8], size: u64, locked: bool) -> Vec<u8> {
        // The extra records: a time (Windows' kind, for 2 March 2024 14:30 UTC), and locking.
        let mut extra = Vec::new();
        let mut time = vint(3);
        time.extend(vint(2));
        time.extend(((1_709_389_800u64 + 11_644_473_600) * 10_000_000).to_le_bytes());
        extra.extend(vint(time.len() as u64));
        extra.extend(time);
        if locked {
            extra.extend([1, 1]);
        }
        let mut b = vint(2);
        b.extend(vint(3));
        b.extend(vint(extra.len() as u64));
        b.extend(vint(data.len() as u64));
        b.extend(vint(if folder { 1 } else { 0 }));
        b.extend(vint(size));
        b.extend(vint(0x20));
        b.extend(vint(0));
        b.extend(vint(0));
        b.extend(vint(name.len() as u64));
        b.extend(name.as_bytes());
        b.extend(extra);
        block5(&b, data)
    }

    #[test]
    fn a_rar5() {
        let mut data = b"Rar!\x1A\x07\x01\x00".to_vec();
        data.extend(block5(&[1, 0, 0], b""));
        data.extend(file5("docs", true, b"", 0, false));
        data.extend(file5("docs/ünï.txt", false, &[9u8; 300], 70_000, false));
        data.extend(file5("secret.bin", false, &[9u8; 40], 40, true));
        data.extend(block5(&[5, 0, 0], b""));
        assert_eq!(sniff(&data), Some(Format::Rar));
        let l = list(&mut Cursor::new(&data), "a.rar", &limits()).unwrap();
        assert_eq!(names(&l), [("docs/", 0), ("docs/ünï.txt", 70_000), ("secret.bin", 40)]);
        assert_eq!(l.items[1].modified, Some((2024, 3, 2, 14, 30)));
        assert_eq!(l.items.iter().map(|i| i.locked).collect::<Vec<_>>(), [false, false, true]);
        assert!(!l.partial);
        // Names locked too: nothing to list.
        let mut locked = b"Rar!\x1A\x07\x01\x00".to_vec();
        locked.extend(block5(&[4, 0, 0, 0, 0], b""));
        assert_eq!(list(&mut Cursor::new(locked), "a.rar", &limits()).err(), Some(Problem::Locked));
    }

    fn file4(name: &[u8], flags: u16, data: &[u8], size: u32) -> Vec<u8> {
        // 14:30 on 2 March 2024.
        let time = ((((2024u32 - 1980) << 9) | (3 << 5) | 2) << 16) | (14 << 11) | (30 << 5);
        let mut b = vec![0, 0, 0x74];
        b.extend((flags | 0x8000).to_le_bytes());
        b.extend(((32 + name.len()) as u16).to_le_bytes());
        b.extend((data.len() as u32).to_le_bytes());
        b.extend(size.to_le_bytes());
        b.extend([2, 0, 0, 0, 0]);
        b.extend(time.to_le_bytes());
        b.extend([29, 0x33]);
        b.extend((name.len() as u16).to_le_bytes());
        b.extend(0x20u32.to_le_bytes());
        b.extend(name);
        b.extend(data);
        b
    }

    #[test]
    fn a_rar4() {
        let mut data = b"Rar!\x1A\x07\x00".to_vec();
        data.extend([0, 0, 0x73, 0, 0, 13, 0, 0, 0, 0, 0, 0, 0]);
        data.extend(file4(b"docs", 0xE0, b"", 0));
        data.extend(file4(b"docs\\a.txt", 0, &[1u8; 77], 500));
        // "é.txt": the plain name, a zero, then the high byte (0), one flags byte saying
        // "a letter with the high byte" then "copy from the plain name", the letter, and how
        // many to copy less two.
        data.extend(file4(b"e.txt\0\x00\x70\xE9\x02", 0x200 | 4, &[1u8; 10], 10));
        data.extend([0, 0, 0x7B, 0, 0, 7, 0]);
        assert_eq!(sniff(&data), Some(Format::Rar));
        let l = list(&mut Cursor::new(&data), "a.rar", &limits()).unwrap();
        assert_eq!(names(&l), [("docs/", 0), ("docs/a.txt", 500), ("é.txt", 10)]);
        assert_eq!(l.items[1].modified, Some((2024, 3, 2, 14, 30)));
        assert!(l.items[2].locked && !l.items[1].locked);
        let mut locked = b"Rar!\x1A\x07\x00".to_vec();
        locked.extend([0, 0, 0x73, 0x80, 0, 13, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(list(&mut Cursor::new(locked), "a.rar", &limits()).err(), Some(Problem::Locked));
    }

    #[test]
    fn dates_from_seconds() {
        assert_eq!(utc_stamp(0), Some((1970, 1, 1, 0, 0)));
        assert_eq!(utc_stamp(1_709_389_800), Some((2024, 3, 2, 14, 30)));
        assert_eq!(utc_stamp(951_782_399), Some((2000, 2, 28, 23, 59)));
        assert_eq!(utc_stamp(951_868_800), Some((2000, 3, 1, 0, 0)));
        assert_eq!(utc_stamp(-86_400), Some((1969, 12, 31, 0, 0)));
    }
}
