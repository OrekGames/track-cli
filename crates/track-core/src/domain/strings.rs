//! Unicode-aware string comparison and fuzzy-suggestion helpers.
//!
//! Use these whenever a comparison involves user input on one side and
//! tracker-supplied data (status names, custom field names, project names,
//! link types) on the other — those values can be localized and ASCII-only
//! case folding silently breaks all-caps non-English input.

/// Allocation-free Unicode case-insensitive equality.
///
/// Both inputs are folded with [`char::to_lowercase`] and compared codepoint
/// by codepoint. Returns `true` when the folded sequences are identical.
pub fn unicode_eq_ignore_case(a: &str, b: &str) -> bool {
    let mut ai = a.chars().flat_map(char::to_lowercase);
    let mut bi = b.chars().flat_map(char::to_lowercase);
    loop {
        match (ai.next(), bi.next()) {
            (None, None) => return true,
            (Some(x), Some(y)) if x == y => continue,
            _ => return false,
        }
    }
}

/// Build a Unicode case-folded `String` suitable for use as a map or set key.
///
/// Keys produced by this function compare equal exactly when
/// [`unicode_eq_ignore_case`] returns `true` for the originals.
pub fn case_key(s: &str) -> String {
    s.chars().flat_map(char::to_lowercase).collect()
}

/// Case-insensitive substring search without allocations for ASCII text.
///
/// `needle_lower` MUST be pre-lowercased (e.g. via [`case_key`]) before
/// passing to this function.
pub fn contains_ignore_case(haystack: &str, needle_lower: &str) -> bool {
    if haystack.is_ascii() && needle_lower.is_ascii() {
        if needle_lower.is_empty() {
            return true;
        }
        if haystack.len() < needle_lower.len() {
            return false;
        }
        haystack
            .as_bytes()
            .windows(needle_lower.len())
            .any(|w| w.eq_ignore_ascii_case(needle_lower.as_bytes()))
    } else {
        haystack.to_lowercase().contains(needle_lower)
    }
}

/// Return the candidate closest to `wanted` if one is close enough to be a
/// likely typo or abbreviation (shared prefix or small Levenshtein distance).
pub fn nearest<'a>(wanted: &str, candidates: &'a [String]) -> Option<&'a str> {
    let wanted_key = wanted.trim().to_lowercase();
    if wanted_key.is_empty() {
        return None;
    }
    if let Some(prefix_match) = candidates.iter().find(|candidate| {
        let key = candidate.to_lowercase();
        key.chars().count() >= 3 && (key.starts_with(&wanted_key) || wanted_key.starts_with(&key))
    }) {
        return Some(prefix_match);
    }
    let limit = (wanted_key.chars().count() / 3).max(2);
    candidates
        .iter()
        .map(|candidate| {
            (
                edit_distance(&wanted_key, &candidate.to_lowercase()),
                candidate,
            )
        })
        .filter(|(distance, _)| *distance <= limit)
        .min_by_key(|(distance, _)| *distance)
        .map(|(_, candidate)| candidate.as_str())
}

/// Levenshtein edit distance over Unicode scalar values.
fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut previous = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let substitution = previous + usize::from(ca != *cb);
            previous = row[j + 1];
            row[j + 1] = substitution.min(row[j] + 1).min(previous + 1);
        }
    }
    row[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_and_unicode_case_insensitive() {
        assert!(unicode_eq_ignore_case("Foo", "FOO"));
        assert!(unicode_eq_ignore_case("Geöffnet", "GEÖFFNET"));
        assert!(unicode_eq_ignore_case("À faire", "À FAIRE"));
        assert!(unicode_eq_ignore_case("Открыто", "открыто"));
        assert!(unicode_eq_ignore_case("Otevřeno", "OTEVŘENO"));
        assert!(unicode_eq_ignore_case("完了", "完了"));
        assert!(!unicode_eq_ignore_case("完了", "未対応"));
        assert!(!unicode_eq_ignore_case("foo", "fooo"));
        assert!(unicode_eq_ignore_case("", ""));
    }

    #[test]
    fn case_key_matches_eq() {
        assert_eq!(case_key("Geöffnet"), case_key("GEÖFFNET"));
        assert_ne!(case_key("foo"), case_key("bar"));
    }

    #[test]
    fn contains_ignore_case_ascii_and_unicode() {
        assert!(contains_ignore_case("Hello World", "world"));
        assert!(contains_ignore_case("foo", ""));
        assert!(!contains_ignore_case("foo", "foobar"));
        let needle = case_key("GEÖFFNET");
        assert!(contains_ignore_case("Geöffnet heute", &needle));
    }

    #[test]
    fn nearest_finds_abbreviations_and_typos_only() {
        let names = vec![
            "Priority".to_string(),
            "Type".to_string(),
            "Assignee".to_string(),
        ];
        assert_eq!(nearest("Prio", &names), Some("Priority"));
        assert_eq!(nearest("Tpye", &names), Some("Type"));
        assert_eq!(nearest("asignee", &names), Some("Assignee"));
        assert_eq!(nearest("Sprint", &names), None);
        assert_eq!(nearest("", &names), None);
        assert_eq!(nearest("Identifier", &["ID".to_string()]), None);
    }
}
