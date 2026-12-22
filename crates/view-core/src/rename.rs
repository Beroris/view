//! Renaming several files at once: what each would be called, which of those can't be, and the
//! order to do it in. Nothing here touches a disk.

use std::collections::{HashMap, HashSet};

/// What's done to the names. Extensions are left alone.
#[derive(Clone, Debug, PartialEq)]
pub enum How {
    /// Every `find` becomes `with`.
    Replace { find: String, with: String, case: bool },
    /// Something put before the name, and after it.
    Add { before: String, after: String },
    /// One name for all of them, numbered from `start`. A run of `#` is where the number goes,
    /// as wide as the run; with none, it goes in brackets on the end.
    Number { name: String, start: usize },
}

/// One of the files being renamed.
#[derive(Clone, Debug, PartialEq)]
pub struct Named {
    /// The folder it's in: only names in the same one get in each other's way.
    pub place: String,
    pub name: String,
    pub folder: bool,
}

/// Why a file can't have its new name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trouble {
    Empty,
    Characters,
    TooLong,
    /// One Windows keeps for itself: NUL, COM1 and the like.
    Reserved,
    /// Something that isn't being renamed has it.
    Taken,
    /// Two of these would have it.
    Twice,
}

impl Trouble {
    pub fn says(self) -> &'static str {
        match self {
            Trouble::Empty => "No name left",
            Trouble::Characters => "Not allowed in a name",
            Trouble::TooLong => "Too long",
            Trouble::Reserved => "Windows keeps this name",
            Trouble::Taken => "Name already taken",
            Trouble::Twice => "Same name twice",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub to: String,
    pub trouble: Option<Trouble>,
}

/// Whether Windows takes a name for a device, whatever comes after its first dot.
fn reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().trim_end().to_uppercase();
    let port = |rest: &str| matches!(rest, "\u{b9}" | "\u{b2}" | "\u{b3}") || (rest.len() == 1 && matches!(rest.as_bytes()[0], b'1'..=b'9'));
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || stem.strip_prefix("COM").or(stem.strip_prefix("LPT")).is_some_and(port)
}

/// A name as what's changed and what isn't: a file's extension, dot and all.
pub fn split(name: &str, folder: bool) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if dot > 0 && !folder => name.split_at(dot),
        _ => (name, ""),
    }
}

fn replaced(text: &str, find: &str, with: &str, case: bool) -> String {
    if find.is_empty() {
        return text.to_string();
    }
    if case {
        return text.replace(find, with);
    }
    // A letter at a time, as a letter's lower case can be longer or shorter than it is.
    let same = |a: char, b: char| a == b || a.to_lowercase().eq(b.to_lowercase());
    let (text, find): (Vec<char>, Vec<char>) = (text.chars().collect(), find.chars().collect());
    let mut out = String::new();
    let mut at = 0;
    while at < text.len() {
        if text.len() - at >= find.len() && find.iter().zip(&text[at..]).all(|(&f, &t)| same(f, t)) {
            out.push_str(with);
            at += find.len();
        } else {
            out.push(text[at]);
            at += 1;
        }
    }
    out
}

fn numbered(typed: &str, n: usize) -> String {
    match typed.find('#') {
        Some(at) => {
            let run = typed[at..].chars().take_while(|&c| c == '#').count();
            format!("{}{:0run$}{}", &typed[..at], n, &typed[at + run..])
        }
        None => format!("{typed} ({n})"),
    }
}

/// What each would be called. `others` are the names, in lower case with the folder each is in,
/// of what's beside them and isn't being renamed.
pub fn plan(names: &[Named], how: &How, others: &HashSet<(String, String)>) -> Vec<Change> {
    let mut out: Vec<Change> = names
        .iter()
        .enumerate()
        .map(|(i, n)| {
            let (stem, ext) = split(&n.name, n.folder);
            let new = match how {
                How::Replace { find, with, case } => replaced(stem, find, with, *case),
                How::Add { before, after } => format!("{before}{stem}{after}"),
                How::Number { name, .. } if name.trim().is_empty() => stem.to_string(),
                How::Number { name, start } => numbered(name, start + i),
            };
            // A name that isn't touched stays exactly as it is, oddities included.
            if new == stem {
                return Change { to: n.name.clone(), trouble: None };
            }
            // Windows drops spaces and dots from the end of a name, and spaces from its start
            // are never meant.
            let whole = format!("{new}{ext}");
            let to = whole.trim_start().trim_end_matches([' ', '.']).to_string();
            let trouble = if new.trim().trim_end_matches('.').is_empty() {
                Some(Trouble::Empty)
            } else if to.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) || to.chars().any(|c| c.is_control()) {
                Some(Trouble::Characters)
            } else if to.encode_utf16().count() > 255 {
                Some(Trouble::TooLong)
            } else if reserved(&to) {
                Some(Trouble::Reserved)
            } else {
                None
            };
            Change { to, trouble }
        })
        .collect();
    let key = |place: &str, name: &str| (place.to_lowercase(), name.to_lowercase());
    // Two that want the same name: neither gets it.
    let mut wanted: HashMap<(String, String), usize> = HashMap::new();
    for (n, c) in names.iter().zip(&out).filter(|(n, c)| c.trouble.is_none() && c.to != n.name) {
        *wanted.entry(key(&n.place, &c.to)).or_default() += 1;
    }
    for (n, c) in names.iter().zip(&mut out).filter(|(n, c)| c.trouble.is_none() && c.to != n.name) {
        if wanted[&key(&n.place, &c.to)] > 1 {
            c.trouble = Some(Trouble::Twice);
        } else if others.contains(&key(&n.place, &c.to)) {
            c.trouble = Some(Trouble::Taken);
        }
    }
    // One that stays put keeps its name, which may be one another wanted; and then that one
    // stays put too.
    loop {
        let staying: HashMap<(String, String), usize> = names.iter().zip(&out).enumerate().filter(|(_, (n, c))| c.trouble.is_some() || c.to == n.name).map(|(i, (n, _))| (key(&n.place, &n.name), i)).collect();
        let mut more = false;
        for (i, (n, c)) in names.iter().zip(&mut out).enumerate() {
            if c.trouble.is_none() && c.to != n.name && staying.get(&key(&n.place, &c.to)).is_some_and(|&at| at != i) {
                c.trouble = Some(Trouble::Taken);
                more = true;
            }
        }
        if !more {
            return out;
        }
    }
}

/// The renames in an order in which none lands on a name still in use: `(which, to)`. Where
/// they go round in a ring (a to b, b to a), one steps aside to a name from `aside` first.
pub fn steps(names: &[Named], changes: &[Change], mut aside: impl FnMut(usize) -> String) -> Vec<(usize, String)> {
    let key = |place: &str, name: &str| (place.to_lowercase(), name.to_lowercase());
    let mut waiting: Vec<usize> = (0..names.len()).filter(|&i| changes[i].trouble.is_none() && changes[i].to != names[i].name).collect();
    let mut held: HashMap<(String, String), usize> = waiting.iter().map(|&i| (key(&names[i].place, &names[i].name), i)).collect();
    let mut out = Vec::new();
    while !waiting.is_empty() {
        let before = waiting.len();
        waiting.retain(|&i| {
            let free = held.get(&key(&names[i].place, &changes[i].to)).is_none_or(|&at| at == i);
            if free {
                held.retain(|_, at| *at != i);
                out.push((i, changes[i].to.clone()));
            }
            !free
        });
        if waiting.len() == before {
            let i = waiting[0];
            held.retain(|_, at| *at != i);
            out.push((i, aside(i)));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(names: &[&str]) -> Vec<Named> {
        names.iter().map(|n| Named { place: "C:\\x".into(), name: n.to_string(), folder: false }).collect()
    }

    fn names(changes: &[Change]) -> Vec<&str> {
        changes.iter().map(|c| c.to.as_str()).collect()
    }

    fn replace(find: &str, with: &str) -> How {
        How::Replace { find: find.into(), with: with.into(), case: false }
    }

    #[test]
    fn extensions_are_left_alone() {
        let f = files(&["Photo.jpg.JPG", "my photo.png", ".gitignore"]);
        assert_eq!(names(&plan(&f, &replace("photo", "pic"), &HashSet::new())), ["pic.jpg.JPG", "my pic.png", ".gitignore"]);
        assert_eq!(names(&plan(&f, &replace("jpg", "x"), &HashSet::new()))[0], "Photo.x.JPG");
        assert_eq!(names(&plan(&f, &How::Replace { find: "photo".into(), with: "pic".into(), case: true }, &HashSet::new())), ["Photo.jpg.JPG", "my pic.png", ".gitignore"]);
        assert_eq!(names(&plan(&f, &How::Add { before: "a ".into(), after: "_1".into() }, &HashSet::new()))[1], "a my photo_1.png");
        let folder = vec![Named { place: "C:\\x".into(), name: "v1.2".into(), folder: true }];
        assert_eq!(names(&plan(&folder, &How::Add { before: "".into(), after: " old".into() }, &HashSet::new())), ["v1.2 old"]);
    }

    #[test]
    fn letters_whose_case_changes_length_are_no_trouble() {
        assert_eq!(names(&plan(&files(&["İstanbul ÉTÉ.txt"]), &replace("été", "winter"), &HashSet::new())), ["İstanbul winter.txt"]);
    }

    #[test]
    fn numbers_go_where_they_are_wanted() {
        let f = files(&["a.jpg", "b.jpg"]);
        assert_eq!(names(&plan(&f, &How::Number { name: "Trip ##".into(), start: 9 }, &HashSet::new())), ["Trip 09.jpg", "Trip 10.jpg"]);
        assert_eq!(names(&plan(&f, &How::Number { name: "Trip".into(), start: 1 }, &HashSet::new())), ["Trip (1).jpg", "Trip (2).jpg"]);
        assert_eq!(names(&plan(&f, &How::Number { name: " ".into(), start: 1 }, &HashSet::new())), ["a.jpg", "b.jpg"]);
    }

    #[test]
    fn names_that_cannot_be_are_pointed_out() {
        let f = files(&["a1.txt", "a2.txt", "b.txt", "a:"]);
        let trouble = |how: &How, others: &[&str]| plan(&f, how, &others.iter().map(|o| ("c:\\x".to_string(), o.to_string())).collect()).into_iter().map(|c| c.trouble).collect::<Vec<_>>();
        assert_eq!(trouble(&replace("b", "c?"), &[])[2], Some(Trouble::Characters));
        assert_eq!(trouble(&replace("b", ""), &[])[2], Some(Trouble::Empty));
        assert_eq!(trouble(&replace("b", "taken"), &["taken.txt"])[2], Some(Trouble::Taken));
        assert_eq!(trouble(&replace("b", "x".repeat(300).as_str()), &[])[2], Some(Trouble::TooLong));
        for (to, stuck) in [("nul", true), ("Com3.old", true), ("LPT\u{b2}", true), ("com10", false), ("null", false), ("console", false)] {
            assert_eq!(trouble(&replace("b", to), &[])[2], stuck.then_some(Trouble::Reserved), "{to}");
        }
        // Onto one that's staying.
        assert_eq!(trouble(&replace("b", "A1"), &[]), [None, None, Some(Trouble::Taken), None]);
        let same = plan(&files(&["a1.txt", "b1.txt"]), &replace("a", "b"), &HashSet::new());
        assert_eq!(same[0].trouble, Some(Trouble::Taken));
        let twice = plan(&files(&["ax.txt", "axx.txt"]), &replace("x", ""), &HashSet::new());
        assert_eq!((twice[0].trouble, twice[1].trouble), (Some(Trouble::Twice), Some(Trouble::Twice)));
        // A change of capitals only is the same file.
        assert_eq!(plan(&files(&["abc.txt"]), &replace("abc", "ABC"), &HashSet::new())[0].trouble, None);
    }

    /// Does the renames to a pretend folder, where landing on a name in use fails.
    fn done(from: &[&str], to: &[&str]) -> Vec<String> {
        let f = files(from);
        let c: Vec<Change> = to.iter().map(|t| Change { to: t.to_string(), trouble: None }).collect();
        let mut now: Vec<String> = from.iter().map(|s| s.to_string()).collect();
        for (i, to) in steps(&f, &c, |i| format!("aside {i}")) {
            assert!(!now.iter().enumerate().any(|(j, n)| j != i && n.eq_ignore_ascii_case(&to)), "{to} is in use");
            now[i] = to;
        }
        now
    }

    #[test]
    fn chains_and_rings_are_done_in_an_order_that_works() {
        assert_eq!(done(&["1", "2", "3"], &["2", "3", "4"]), ["2", "3", "4"]);
        assert_eq!(done(&["a", "b", "c", "d"], &["b", "a", "d", "c"]), ["b", "a", "d", "c"]);
        assert_eq!(done(&["a", "b", "c"], &["b", "c", "a"]), ["b", "c", "a"]);
        assert_eq!(done(&["a", "B"], &["A", "b"]), ["A", "b"]);
    }
}
