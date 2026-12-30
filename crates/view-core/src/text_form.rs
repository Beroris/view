//! Reading a text file to edit it, and writing it back without changing what wasn't edited: the
//! encoding, a byte-order mark, every line's own ending and whether the file ends with one all
//! come back out as they went in. From Slate, with the mark and mixed endings kept as well.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// How a file's characters are stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Encoding {
    Utf8,
    /// UTF-8 with the three-byte mark at the start, as Notepad used to write.
    Utf8Bom,
    Utf16Le,
    Utf16Be,
    /// Windows' Western code page, for older files that aren't valid UTF-8.
    Windows1252,
}

impl Encoding {
    pub fn name(self) -> &'static str {
        match self {
            Encoding::Utf8 => "UTF-8",
            Encoding::Utf8Bom => "UTF-8 with BOM",
            Encoding::Utf16Le => "UTF-16 LE",
            Encoding::Utf16Be => "UTF-16 BE",
            Encoding::Windows1252 => "Windows-1252",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LineEnding {
    Crlf,
    Lf,
    Cr,
}

impl LineEnding {
    pub fn name(self) -> &'static str {
        match self {
            LineEnding::Crlf => "CRLF",
            LineEnding::Lf => "LF",
            LineEnding::Cr => "CR",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            LineEnding::Crlf => "\r\n",
            LineEnding::Lf => "\n",
            LineEnding::Cr => "\r",
        }
    }

    /// What a new file gets: Windows' own.
    pub const NATIVE: LineEnding = LineEnding::Crlf;
}

/// How a file is written: everything about it but its words.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Form {
    pub encoding: Encoding,
    /// Whether UTF-16 starts with its byte-order mark. UTF-8 has an encoding for each.
    pub mark: bool,
    /// The ending most of the lines have, which new ones get.
    pub line_ending: LineEnding,
}

/// A file's text, with `\n` between lines, and how to write it back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decoded {
    pub text: String,
    pub form: Form,
    /// Each line's own ending, when the file mixes them.
    pub endings: Option<Vec<LineEnding>>,
    /// Bytes that weren't text: NULs outside UTF-16.
    pub looks_binary: bool,
    /// Characters that couldn't be read were replaced, so saving would lose them.
    pub lossy: bool,
}

impl Decoded {
    /// Whether the file can be written back just as it was, so that editing it is safe.
    pub fn can_edit(&self) -> bool {
        !self.lossy && !self.looks_binary
    }

    /// What `bytes`, just saved from this, hold. The encoding is the one they were written in:
    /// guessing it again could go another way now that the words are different.
    pub fn again(&self, bytes: &[u8]) -> Decoded {
        let mark: &[u8] = match self.form.encoding {
            Encoding::Utf8Bom => &[0xEF, 0xBB, 0xBF],
            Encoding::Utf16Le => &[0xFF, 0xFE],
            Encoding::Utf16Be => &[0xFE, 0xFF],
            Encoding::Utf8 | Encoding::Windows1252 => &[],
        };
        let body = bytes.strip_prefix(mark).unwrap_or(bytes);
        let mut read = decode_as(body, self.form.encoding, body.len() < bytes.len());
        // With no lines left to go by, new ones still get the ending the file had.
        if !read.text.contains('\n') {
            read.form.line_ending = self.form.line_ending;
        }
        read
    }

    /// The bytes to save once the text has become `now`.
    ///
    /// In a file that mixes line endings, every line that can be matched with one it had keeps
    /// that one's. New lines get the ending most of the file has.
    pub fn save(&self, now: &str) -> Result<Vec<u8>, Unencodable> {
        self.save_after(None, now)
    }

    /// The same, for a file that has been saved since it was read as `first`. A line that was
    /// taken out and saved, and is back by an undo, gets the ending it had then.
    pub fn save_after(&self, first: Option<&Decoded>, now: &str) -> Result<Vec<u8>, Unencodable> {
        let first = first.filter(|f| f.endings.is_some());
        if self.endings.is_none() && first.is_none() {
            return encode(now, self.form);
        }
        // All the way back: just as it was, with no matching to get wrong.
        if let Some(first) = first.filter(|f| f.text == now && self.text != now) {
            return first.save(now);
        }
        let lines: Vec<&str> = now.split('\n').collect();
        let endings_from = |old: &Decoded| -> Vec<Option<LineEnding>> {
            let was: Vec<&str> = old.text.split('\n').collect();
            let mut from = vec![None; lines.len()];
            match_lines(&was, &lines, 0, 0, &mut from, 0);
            // The last line has no ending of its own.
            from.into_iter().map(|w| w.filter(|w| w + 1 < was.len()).and_then(|w| old.endings.as_ref().map_or(Some(old.form.line_ending), |e| e.get(w).copied()))).collect()
        };
        let mut endings = endings_from(self);
        if let Some(first) = first.filter(|_| endings.iter().rev().skip(1).any(Option::is_none)) {
            for (ending, then) in endings.iter_mut().zip(endings_from(first)) {
                *ending = ending.or(then);
            }
        }
        let mut out = String::with_capacity(now.len() + lines.len());
        let mut last = None;
        for (i, line) in lines.iter().enumerate() {
            out.push_str(line);
            if i + 1 < lines.len() {
                let mut ending = endings[i].unwrap_or(self.form.line_ending);
                // A blank line's LF straight after a CR would be read as one CRLF, and the line
                // would be gone.
                if line.is_empty() && last == Some(LineEnding::Cr) && ending == LineEnding::Lf {
                    ending = LineEnding::Cr;
                }
                out.push_str(ending.as_str());
                last = Some(ending);
            }
        }
        encode_as_is(&out, self.form).map_err(|c| unencodable(now, c))
    }
}

/// Works out which of the lines in `was` each line in `now` comes from, and notes it in `from`.
/// `was_at` and `now_at` are where the two start in the whole text. Lines found once in each are
/// matched first, in order, and then what's between them is looked at the same way.
fn match_lines(was: &[&str], now: &[&str], was_at: usize, now_at: usize, from: &mut [Option<usize>], depth: usize) {
    let most = was.len().min(now.len());
    let before = was.iter().zip(now).take_while(|(a, b)| a == b).count();
    let after = was.iter().rev().zip(now.iter().rev()).take(most - before).take_while(|(a, b)| a == b).count();
    for i in 0..before {
        from[now_at + i] = Some(was_at + i);
    }
    for i in 1..=after {
        from[now_at + now.len() - i] = Some(was_at + was.len() - i);
    }
    let (was, now) = (&was[before..was.len() - after], &now[before..now.len() - after]);
    let (was_at, now_at) = (was_at + before, now_at + before);
    if was.is_empty() || now.is_empty() {
        return;
    }
    let mut pairs = if depth < 50 { lines_in_both(was, now) } else { Vec::new() };
    if pairs.is_empty() && was.len().saturating_mul(now.len()) <= 1 << 20 {
        pairs = common_lines(was, now);
    }
    if pairs.is_empty() {
        // Nothing to go by but their number: as many as there were are the same ones, reworded.
        if was.len() == now.len() {
            for i in 0..now.len() {
                from[now_at + i] = Some(was_at + i);
            }
        }
        return;
    }
    let (mut w, mut n) = (0, 0);
    for (pw, pn) in pairs {
        from[now_at + pn] = Some(was_at + pw);
        match_lines(&was[w..pw], &now[n..pn], was_at + w, now_at + n, from, depth + 1);
        (w, n) = (pw + 1, pn + 1);
    }
    match_lines(&was[w..], &now[n..], was_at + w, now_at + n, from, depth + 1);
}

/// The most lines the two have in common, in order, however often each is there: blank lines and
/// closing brackets, mostly. It takes time and room for every line of one with every one of the
/// other, so it's for short stretches.
fn common_lines(was: &[&str], now: &[&str]) -> Vec<(usize, usize)> {
    let wide = now.len() + 1;
    // How many there are from line `w` of the one and line `n` of the other on.
    let mut most = vec![0u32; (was.len() + 1) * wide];
    for w in (0..was.len()).rev() {
        for n in (0..now.len()).rev() {
            most[w * wide + n] = if was[w] == now[n] { most[(w + 1) * wide + n + 1] + 1 } else { most[(w + 1) * wide + n].max(most[w * wide + n + 1]) };
        }
    }
    let (mut w, mut n, mut out) = (0, 0, Vec::new());
    while w < was.len() && n < now.len() {
        if was[w] == now[n] {
            out.push((w, n));
            (w, n) = (w + 1, n + 1);
        } else if most[(w + 1) * wide + n] >= most[w * wide + n + 1] {
            w += 1;
        } else {
            n += 1;
        }
    }
    out
}

/// The lines that are in each of the two just once, as the most pairs that are in the same order
/// in both.
fn lines_in_both(was: &[&str], now: &[&str]) -> Vec<(usize, usize)> {
    // How often each line is in the one and in the other, and where it was last.
    let mut seen: HashMap<&str, (u32, u32, usize)> = HashMap::new();
    for (i, line) in was.iter().enumerate() {
        let at = seen.entry(line).or_default();
        (at.0, at.2) = (at.0 + 1, i);
    }
    for line in now {
        if let Some(at) = seen.get_mut(line) {
            at.1 += 1;
        }
    }
    let pairs: Vec<(usize, usize)> = now.iter().enumerate().filter_map(|(n, line)| seen.get(line).filter(|at| (at.0, at.1) == (1, 1)).map(|at| (at.2, n))).collect();
    // The longest run of them that only goes forward in `was`: for each length, the pair that
    // ends such a run soonest, and for each pair the one before it.
    let mut ends: Vec<usize> = Vec::new();
    let mut previous = vec![None; pairs.len()];
    for (i, pair) in pairs.iter().enumerate() {
        let length = ends.partition_point(|e| pairs[*e].0 < pair.0);
        previous[i] = length.checked_sub(1).map(|l| ends[l]);
        if length == ends.len() { ends.push(i) } else { ends[length] = i }
    }
    let mut out: Vec<(usize, usize)> = std::iter::successors(ends.last().copied(), |i| previous[*i]).map(|i| pairs[i]).collect();
    out.reverse();
    out
}

/// Windows-1252's characters for bytes 0x80 to 0x9F. The rest of the code page is Latin-1.
const CP1252_HIGH: [char; 32] = [
    '\u{20AC}', '\u{81}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}', '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{8D}', '\u{017D}', '\u{8F}',
    '\u{90}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}', '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}', '\u{0153}', '\u{9D}', '\u{017E}', '\u{0178}',
];

fn cp1252_char(byte: u8) -> char {
    match byte {
        0x80..=0x9F => CP1252_HIGH[(byte - 0x80) as usize],
        _ => byte as char,
    }
}

fn cp1252_byte(c: char) -> Option<u8> {
    let code = c as u32;
    if code < 0x80 || (0xA0..=0xFF).contains(&code) {
        return Some(code as u8);
    }
    CP1252_HIGH.iter().position(|&h| h == c).map(|i| 0x80 + i as u8)
}

/// Whether UTF-16 without a mark is likely: many NULs in alternate bytes.
fn guess_utf16(bytes: &[u8]) -> Option<Encoding> {
    let sample = &bytes[..bytes.len().min(4096) & !1];
    if sample.len() < 4 {
        return None;
    }
    let pairs = sample.len() / 2;
    let even_nul = sample.iter().step_by(2).filter(|b| **b == 0).count();
    let odd_nul = sample.iter().skip(1).step_by(2).filter(|b| **b == 0).count();
    if odd_nul * 10 > pairs * 4 && even_nul * 10 < pairs {
        Some(Encoding::Utf16Le)
    } else if even_nul * 10 > pairs * 4 && odd_nul * 10 < pairs {
        Some(Encoding::Utf16Be)
    } else {
        None
    }
}

/// Reads a file's bytes, working out how they're encoded.
pub fn decode(bytes: &[u8]) -> Decoded {
    let (encoding, mark, body) = if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        (Encoding::Utf8Bom, true, rest)
    } else if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        (Encoding::Utf16Le, true, rest)
    } else if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        (Encoding::Utf16Be, true, rest)
    } else if let Some(guess) = guess_utf16(bytes) {
        (guess, false, bytes)
    } else if std::str::from_utf8(bytes).is_ok() {
        (Encoding::Utf8, false, bytes)
    } else {
        (Encoding::Windows1252, false, bytes)
    };
    decode_as(body, encoding, mark)
}

fn decode_as(body: &[u8], encoding: Encoding, mark: bool) -> Decoded {
    let mut lossy = false;
    let raw: String = match encoding {
        Encoding::Utf8 | Encoding::Utf8Bom => {
            match std::str::from_utf8(body) {
                Ok(text) => text.to_string(),
                Err(_) => {
                    lossy = true;
                    String::from_utf8_lossy(body).into_owned()
                }
            }
        }
        Encoding::Utf16Le | Encoding::Utf16Be => {
            if body.len() % 2 == 1 {
                lossy = true;
            }
            let units: Vec<u16> = body
                .chunks_exact(2)
                .map(|pair| if encoding == Encoding::Utf16Le { u16::from_le_bytes([pair[0], pair[1]]) } else { u16::from_be_bytes([pair[0], pair[1]]) })
                .collect();
            match String::from_utf16(&units) {
                Ok(text) => text,
                Err(_) => {
                    lossy = true;
                    String::from_utf16_lossy(&units)
                }
            }
        }
        Encoding::Windows1252 => body.iter().map(|b| cp1252_char(*b)).collect(),
    };
    let looks_binary = raw.contains('\0');
    let endings = endings(&raw);
    let count = |kind| endings.iter().filter(|e| **e == kind).count();
    let (crlf, lf, cr) = (count(LineEnding::Crlf), count(LineEnding::Lf), count(LineEnding::Cr));
    let line_ending = if crlf == 0 && lf == 0 && cr == 0 {
        LineEnding::NATIVE
    } else if crlf >= lf && crlf >= cr {
        LineEnding::Crlf
    } else if lf >= cr {
        LineEnding::Lf
    } else {
        LineEnding::Cr
    };
    let kinds = [crlf, lf, cr].iter().filter(|n| **n > 0).count();
    let text = if crlf == 0 && cr == 0 { raw } else { raw.replace("\r\n", "\n").replace('\r', "\n") };
    Decoded { text, form: Form { encoding, mark, line_ending }, endings: (kinds > 1).then_some(endings), looks_binary, lossy }
}

fn endings(text: &str) -> Vec<LineEnding> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'\r' if bytes.get(index + 1) == Some(&b'\n') => {
                out.push(LineEnding::Crlf);
                index += 1;
            }
            b'\r' => out.push(LineEnding::Cr),
            b'\n' => out.push(LineEnding::Lf),
            _ => {}
        }
        index += 1;
    }
    out
}

/// A character that `encoding` can't hold, with where it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unencodable {
    pub character: char,
    /// The line it's on, counted from 1.
    pub line: usize,
}

fn unencodable(text: &str, character: char) -> Unencodable {
    Unencodable { character, line: text.chars().take_while(|x| *x != character).filter(|x| *x == '\n').count() + 1 }
}

/// Writes `text` (with `\n` between lines) in `form`.
pub fn encode(text: &str, form: Form) -> Result<Vec<u8>, Unencodable> {
    let joined = if form.line_ending == LineEnding::Lf { std::borrow::Cow::Borrowed(text) } else { std::borrow::Cow::Owned(text.replace('\n', form.line_ending.as_str())) };
    encode_as_is(&joined, form).map_err(|c| unencodable(text, c))
}

/// The same, with the line endings already in the text. The error is the character that can't be
/// written.
fn encode_as_is(text: &str, form: Form) -> Result<Vec<u8>, char> {
    let mut out = Vec::with_capacity(text.len() + 3);
    match form.encoding {
        Encoding::Utf8 => out.extend_from_slice(text.as_bytes()),
        Encoding::Utf8Bom => {
            out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
            out.extend_from_slice(text.as_bytes());
        }
        Encoding::Utf16Le | Encoding::Utf16Be => {
            let little = form.encoding == Encoding::Utf16Le;
            // A file without the mark is known by its pattern of zeros. New words can take that
            // away, and the file would open as nonsense next time, so then it does get the mark.
            let known = form.mark || {
                let start: Vec<u8> = text.encode_utf16().take(2048).flat_map(|u| if little { u.to_le_bytes() } else { u.to_be_bytes() }).collect();
                start.is_empty() || (guess_utf16(&start) == Some(form.encoding) && !start.starts_with(&[0xEF, 0xBB, 0xBF]))
            };
            let mark = (form.mark || !known).then_some(0xFEFF);
            for unit in mark.into_iter().chain(text.encode_utf16()) {
                out.extend_from_slice(&if little { unit.to_le_bytes() } else { unit.to_be_bytes() });
            }
        }
        Encoding::Windows1252 => {
            for c in text.chars() {
                out.push(cp1252_byte(c).ok_or(c)?);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(bytes: &[u8]) {
        let decoded = decode(bytes);
        assert!(decoded.can_edit());
        assert_eq!(decoded.save(&decoded.text).unwrap(), bytes, "{decoded:?}");
    }

    #[test]
    fn plain_utf8_round_trips_with_each_ending() {
        round_trip(b"one\ntwo\n");
        round_trip(b"one\r\ntwo\r\n");
        round_trip(b"one\rtwo");
        round_trip("caf\u{e9} \u{1F389}\r\n".as_bytes());
        round_trip(b"");
        round_trip(b"no ending at all");
    }

    #[test]
    fn a_blank_line_after_a_cr_isnt_lost() {
        let was = decode(b"a\rz\nq\nend");
        for now in ["a\n\nz\nq\nend", "a\n\n\n\nz\nq\nend", "a\n\n"] {
            assert_eq!(decode(&was.save(now).unwrap()).text, now);
        }
        // The same with an ending from before an earlier save.
        let first = decode(b"a\nold\rlabel\nz\nend");
        let saved = first.again(&first.save("a\nz\nend").unwrap());
        let now = "a\nnew\n\nz\nend";
        assert_eq!(decode(&saved.save_after(Some(&first), now).unwrap()).text, now);
    }

    #[test]
    fn whatever_is_saved_reads_back_the_same() {
        // Every short run of edits: any mix of endings, then any lines, saved twice over.
        let mut seed = 7u32;
        let mut pick = |n: u32| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 16) % n
        };
        for _ in 0..20_000 {
            let bytes: String = (0..pick(6)).map(|_| format!("{}{}", ["", "a", "b", "c"][pick(4) as usize], ["\r", "\n", "\r\n"][pick(3) as usize])).collect();
            let first = decode(bytes.as_bytes());
            let mut saved = first.clone();
            for _ in 0..2 {
                let now: Vec<&str> = (0..pick(7)).map(|_| ["", "a", "b", "c", "d"][pick(5) as usize]).collect();
                let now = now.join("\n");
                let new = saved.save_after(Some(&first), &now).unwrap();
                assert_eq!(decode(&new).text, now, "{bytes:?}");
                saved = saved.again(&new);
            }
            assert_eq!(saved.save_after(Some(&first), &first.text).unwrap(), bytes.as_bytes());
        }
    }

    #[test]
    fn marks_are_kept() {
        let mut bom = vec![0xEF, 0xBB, 0xBF];
        bom.extend_from_slice(b"x\r\ny");
        assert_eq!(decode(&bom).form.encoding, Encoding::Utf8Bom);
        round_trip(&bom);
        let mut le = vec![0xFF, 0xFE];
        for unit in "h\u{e9}\r\n".encode_utf16() {
            le.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(decode(&le).text, "h\u{e9}\n");
        round_trip(&le);
        let mut be = vec![0xFE, 0xFF];
        for unit in "ok".encode_utf16() {
            be.extend_from_slice(&unit.to_be_bytes());
        }
        assert_eq!(decode(&be).form.encoding, Encoding::Utf16Be);
        round_trip(&be);
    }

    #[test]
    fn utf16_without_a_mark_is_recognised() {
        let bytes: Vec<u8> = "plain ascii text".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        let decoded = decode(&bytes);
        assert_eq!(decoded.form.encoding, Encoding::Utf16Le);
        assert_eq!(decoded.text, "plain ascii text");
        // And isn't given one.
        round_trip(&bytes);
    }

    #[test]
    fn invalid_utf8_reads_as_windows_1252_and_writes_back() {
        let bytes = b"caf\xe9 \x93quoted\x94 \x80";
        let decoded = decode(bytes);
        assert_eq!(decoded.form.encoding, Encoding::Windows1252);
        assert_eq!(decoded.text, "caf\u{e9} \u{201C}quoted\u{201D} \u{20AC}");
        round_trip(bytes);
    }

    #[test]
    fn windows_1252_refuses_what_it_cannot_hold() {
        let error = decode(b"a\n\xe9").save("a\nb \u{1F389}").unwrap_err();
        assert_eq!(error, Unencodable { character: '\u{1F389}', line: 2 });
    }

    #[test]
    fn lines_that_did_not_change_keep_their_own_endings() {
        let bytes = b"a\r\nb\nc\r\nd\re\r\n";
        round_trip(bytes);
        let d = decode(bytes);
        assert_eq!((d.text.as_str(), d.form.line_ending), ("a\nb\nc\nd\ne\n", LineEnding::Crlf));
        // Changed, added and taken away in the middle; only a new line gets the usual ending.
        assert_eq!(d.save("a\nb\nC\nd\ne\n").unwrap(), b"a\r\nb\nC\r\nd\re\r\n");
        assert_eq!(d.save("a\nb\nc\nnew\nd\ne\n").unwrap(), b"a\r\nb\nc\r\nnew\r\nd\re\r\n");
        assert_eq!(d.save("a\nd\ne\n").unwrap(), b"a\r\nd\re\r\n");
        assert_eq!(d.save("").unwrap(), b"");
        assert_eq!(d.save("a\nb\nc\nd\ne").unwrap(), b"a\r\nb\nc\r\nd\re");
        // A line that's reworded keeps its ending, and so do those between two changes.
        assert_eq!(d.save("a\nB\nc\nd\ne\n").unwrap(), b"a\r\nB\nc\r\nd\re\r\n");
        assert_eq!(d.save("top\na\nb\nc\nd\nE\n").unwrap(), b"top\r\na\r\nb\nc\r\nd\rE\r\n");
        assert_eq!(d.save("top\na\nd\nmore\ne\nend").unwrap(), b"top\r\na\r\nd\rmore\r\ne\r\nend");
        // Lines that are there more than once, between two changes.
        let blank = decode(b"top\r\n\n\n\nend\r\nz\r\ny\r\nx\r\n");
        assert_eq!(blank.save("TOP\n\n\n\nnew\nEND\nz\ny\nx\n").unwrap(), b"TOP\r\n\n\n\nnew\r\nEND\r\nz\r\ny\r\nx\r\n");
        // Two lines that swapped places: one is matched, and nothing is lost.
        assert_eq!(decode(&d.save("a\nd\nb\nc\ne\n").unwrap()).text, "a\nd\nb\nc\ne\n");
        // The same line over and over: no ending is counted twice.
        let d = decode(b"x\nx\r\nx\r\n");
        assert_eq!(d.save("x\nx\nx\nx\n").unwrap().iter().filter(|b| **b == b'x').count(), 4);
        assert_eq!(d.save("x\n").unwrap().len(), 2);
    }

    #[test]
    fn what_cannot_be_written_back_is_not_for_editing() {
        // Half a UTF-16 character, and a pair with its second half missing.
        assert!(!decode(b"\xff\xfea\0b").can_edit());
        assert!(!decode(b"\xff\xfea\0\x00\xd8").can_edit());
        assert!(!decode(b"\x00\x01\x02\x03abc\x00\x00\x00\x10").can_edit());
    }

    #[test]
    fn every_byte_of_windows_1252_comes_back() {
        round_trip(&(1..=255).filter(|b| *b != b'\r' && *b != b'\n').collect::<Vec<u8>>());
    }

    #[test]
    fn utf16_gains_a_mark_only_when_it_couldnt_be_told_without() {
        let was = decode(b"p\0l\0a\0i\0n\0");
        assert_eq!((was.form.encoding, was.form.mark), (Encoding::Utf16Le, false));
        assert_eq!(was.save("still").unwrap(), b"s\0t\0i\0l\0l\0");
        assert_eq!(was.save("").unwrap(), b"");
        for now in ["\u{65E5}\u{672C}\u{8A9E}", "a"] {
            let bytes = was.save(now).unwrap();
            assert!(bytes.starts_with(&[0xFF, 0xFE]));
            assert_eq!(decode(&bytes).text, now);
            assert_eq!(was.again(&bytes), decode(&bytes));
        }
    }

    #[test]
    fn nul_bytes_look_binary() {
        assert!(decode(b"\x00\x01\x02\x03abc\x00\x00\x00\x10").looks_binary);
        assert!(!decode(b"text").looks_binary);
    }
}
