//! Going to a folder by typing part of its name: how well what's typed fits a folder, and how
//! much a folder that's been visited is worth. The idea of ranking folders by how often and how
//! lately they're used is zoxide's; the rules here are View's own.

/// How well `query` fits the folder at `path`, higher being better, or `None` if it doesn't.
/// Every word typed has to be somewhere in the path, in the order they were typed, and the last
/// in the folder's own name: that's the one being looked for, and the others say which.
pub fn fit(query: &str, path: &str, name: &str) -> Option<f64> {
    let (path, name) = (path.to_lowercase(), name.to_lowercase());
    let query = query.to_lowercase();
    let words: Vec<&str> = query.split_whitespace().collect();
    let Some((last, before)) = words.split_last() else { return Some(0.0) };
    // The whole of what was typed, spaces and all, may be the name.
    let whole = query.trim();
    let own = best(&name, whole).or_else(|| best(&name, last))?;
    if best(&name, whole).is_none() {
        let mut at = 0;
        for word in before {
            at += path.get(at..)?.find(word)? + word.len();
        }
        // The last word's place in the path comes after theirs.
        path.get(at..)?.find(last)?;
    }
    Some(own)
}

/// How well one word fits a name: all of it, its start, the start of a word in it, or anywhere.
fn best(name: &str, word: &str) -> Option<f64> {
    if name == word {
        return Some(8.0);
    }
    if name.starts_with(word) {
        return Some(5.0);
    }
    let mut found = None;
    for (at, _) in name.match_indices(word) {
        let starts = name[..at].chars().next_back().is_none_or(|c| !c.is_alphanumeric());
        if starts {
            return Some(3.5);
        }
        found = Some(1.5);
    }
    found
}

/// What having been to a folder `times` times, the last of them `age` seconds ago, is worth.
/// It halves in about a week, so that last month's project makes way for this one's.
pub fn worth(times: u32, age: u64) -> f64 {
    let days = age as f64 / 86_400.0;
    (1.0 + times as f64).ln() * 2.0 / (1.0 + days / 7.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rank(query: &str, paths: &[&str]) -> Vec<String> {
        let mut out: Vec<(f64, &str)> = paths.iter().filter_map(|p| Some((fit(query, p, p.rsplit('\\').next()?)?, *p))).collect();
        out.sort_by(|a, b| b.0.total_cmp(&a.0));
        out.into_iter().map(|(_, p)| p.to_string()).collect()
    }

    #[test]
    fn the_nearer_the_name_the_better() {
        let got = rank("work", &["C:\\homework", "C:\\a\\Work", "C:\\a\\workshop", "C:\\my work", "C:\\work\\photos"]);
        assert_eq!(got, ["C:\\a\\Work", "C:\\a\\workshop", "C:\\my work", "C:\\homework"]);
    }

    #[test]
    fn earlier_words_say_which_folder() {
        assert_eq!(rank("view src", &["C:\\code\\view\\src", "C:\\code\\prism\\src", "C:\\src\\view"]), ["C:\\code\\view\\src"]);
        // A name with a space in it is found by typing it.
        assert_eq!(rank("new fo", &["C:\\New folder", "C:\\new\\foo"]).len(), 2);
        assert_eq!(rank("", &["C:\\a"]).len(), 1);
    }

    #[test]
    fn letters_beyond_english_are_no_trouble() {
        assert_eq!(rank("été", &["C:\\ÉTÉ 2025", "C:\\hiver"]), ["C:\\ÉTÉ 2025"]);
        assert_eq!(rank("ß é", &["C:\\ß\\é"]).len(), 1);
    }

    #[test]
    fn often_and_lately_is_worth_more() {
        assert!(worth(10, 0) > worth(1, 0));
        assert!(worth(3, 3600) > worth(3, 86_400 * 30));
        assert!(worth(2, 0) > worth(20, 86_400 * 60));
    }
}
