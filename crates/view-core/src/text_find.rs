//! Finding and replacing in text being edited. Places are counted in UTF-16 units, as Windows'
//! editor counts them, and a line ends with one unit there: a carriage return.

/// Where a match starts and ends.
pub type Range = (usize, usize);

/// A unit in lower case. Letters that change length, or aren't one unit, stay as they are, so
/// places don't move.
fn fold(unit: u16) -> u16 {
    if unit < 0x80 {
        return if (0x41..=0x5A).contains(&unit) { unit + 32 } else { unit };
    }
    let Some(c) = char::from_u32(unit as u32) else { return unit };
    let mut lower = c.to_lowercase();
    match (lower.next(), lower.next()) {
        (Some(l), None) => u16::try_from(l as u32).unwrap_or(unit),
        _ => unit,
    }
}

/// Every place `query` is in `text`, first to last, none overlapping. Half of a character made of
/// two units is never matched.
pub fn find_all(text: &[u16], query: &[u16], match_case: bool) -> Vec<Range> {
    let same = |u: u16| if match_case { u } else { fold(u) };
    let query: Vec<u16> = query.iter().map(|u| same(*u)).collect();
    let Some(&first) = query.first() else { return Vec::new() };
    let mut out = Vec::new();
    let mut at = 0;
    while at + query.len() <= text.len() {
        let end = at + query.len();
        let hit = same(text[at]) == first && text[at..end].iter().zip(&query).all(|(a, b)| same(*a) == *b);
        if hit && !splits(text, at) && !splits(text, end) {
            out.push((at, end));
            at = end;
        } else {
            at += 1;
        }
    }
    out
}

/// Whether `at` is between the two halves of one character.
fn splits(text: &[u16], at: usize) -> bool {
    at > 0 && at < text.len() && (0xD800..0xDC00).contains(&text[at - 1]) && (0xDC00..0xE000).contains(&text[at])
}

/// Every match replaced, as one change: the part of the text to take out, and what goes there.
/// One change is one step to undo.
pub fn replace_all(text: &[u16], matches: &[Range], with: &[u16]) -> Option<(Range, Vec<u16>)> {
    let (from, to) = (matches.first()?.0, matches.last()?.1);
    let mut out = Vec::with_capacity(to - from);
    let mut at = from;
    for &(a, b) in matches {
        out.extend_from_slice(&text[at..a]);
        out.extend_from_slice(with);
        at = b;
    }
    Some(((from, to), out))
}

/// The match to go to from the caret or selection: the next one from `from`, or the last one
/// that ends by it, going round at the ends.
pub fn step(matches: &[Range], from: usize, forward: bool) -> Option<usize> {
    if matches.is_empty() {
        return None;
    }
    Some(if forward {
        matches.partition_point(|m| m.0 < from) % matches.len()
    } else {
        matches.partition_point(|m| m.1 <= from).checked_sub(1).unwrap_or(matches.len() - 1)
    })
}

/// Where line `number` starts, counted from 1. Past the end, the last line.
pub fn line_start(text: &[u16], number: usize) -> usize {
    let mut last = 0;
    for (_, i) in (1..number).zip(text.iter().enumerate().filter(|(_, u)| **u == 13).map(|(i, _)| i + 1)) {
        last = i;
    }
    last
}

/// The line that `at` is on, counted from 1, and how many characters along it is, from 1.
pub fn line_and_column(text: &[u16], at: usize) -> (usize, usize) {
    let before = &text[..at.min(text.len())];
    let start = before.iter().rposition(|u| *u == 13).map_or(0, |i| i + 1);
    let column = before[start..].iter().filter(|u| !(0xDC00..0xE000).contains(*u)).count() + 1;
    (before.iter().filter(|u| **u == 13).count() + 1, column)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn units(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    fn found(text: &str, query: &str, case: bool) -> Vec<Range> {
        find_all(&units(text), &units(query), case)
    }

    #[test]
    fn finds_whole_matches_only_once() {
        assert_eq!(found("aaaa", "aa", true), [(0, 2), (2, 4)]);
        assert_eq!(found("One one ONE", "one", false), [(0, 3), (4, 7), (8, 11)]);
        assert_eq!(found("One one ONE", "one", true), [(4, 7)]);
        assert_eq!(found("ÉTÉ été", "été", false).len(), 2);
        assert_eq!(found("Привет", "ПРИВЕТ", false).len(), 1);
        assert!(found("text", "", false).is_empty());
        assert!(found("a", "ab", false).is_empty());
    }

    #[test]
    fn letters_that_change_length_keep_places_right() {
        // Lower-case İ is two characters: it must not push the match along.
        assert_eq!(found("İİ x", "X", false), [(3, 4)]);
        assert_eq!(found("📚 b", "B", false), [(3, 4)]);
    }

    #[test]
    fn half_an_emoji_is_not_a_match() {
        let text = units("📚");
        assert!(find_all(&text, &text[..1], true).is_empty());
        assert!(find_all(&text, &text[1..], true).is_empty());
    }

    #[test]
    fn replaces_all_as_one_change() {
        let text = units("a cat, a cat and a dog");
        let hits = find_all(&text, &units("cat"), true);
        let ((from, to), new) = replace_all(&text, &hits, &units("horse")).unwrap();
        let whole = [&text[..from], &new, &text[to..]].concat();
        assert_eq!(String::from_utf16(&whole).unwrap(), "a horse, a horse and a dog");
        assert_eq!(replace_all(&text, &[], &units("x")), None);
        // What goes in may hold what was looked for.
        let hits = find_all(&text, &units("a"), true);
        assert_eq!(hits.len(), 6);
        assert_eq!(replace_all(&text, &hits, &units("aa")).unwrap().1.iter().filter(|u| **u == 97).count(), 12);
    }

    #[test]
    fn steps_through_matches_and_round_again() {
        let hits = [(2, 4), (6, 8), (10, 12)];
        assert_eq!(step(&hits, 0, true), Some(0));
        // The match that's selected ends at 4: on to the next from there, back from its start.
        assert_eq!(step(&hits, 4, true), Some(1));
        assert_eq!(step(&hits, 12, true), Some(0));
        assert_eq!(step(&hits, 6, false), Some(0));
        assert_eq!(step(&hits, 2, false), Some(2));
        assert_eq!(step(&[], 0, true), None);
    }

    #[test]
    fn lines_are_counted_as_people_count_them() {
        let text = units("one\r\rthree 📚x");
        assert_eq!([0, 1, 2, 3, 9].map(|n| line_start(&text, n)), [0, 0, 4, 5, 5]);
        assert_eq!(line_and_column(&text, 0), (1, 1));
        assert_eq!(line_and_column(&text, 4), (2, 1));
        assert_eq!(line_and_column(&text, 13), (3, 8));
        assert_eq!(line_and_column(&text, 99), (3, 9));
    }
}
