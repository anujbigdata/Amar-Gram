//! Human-friendly ordering for filenames.
//!
//! Files named "1, 2, 10, 11" sort numerically, everything else falls back to a
//! case-insensitive A-to-Z comparison. This is exactly the ordering Telegram
//! recipients expect when a folder is uploaded as a numbered series.

use std::cmp::Ordering;

/// Compares two names using natural, case-insensitive ordering.
pub fn compare_names(a: &str, b: &str) -> Ordering {
    let left = a.as_bytes();
    let right = b.as_bytes();
    let mut i = 0;
    let mut j = 0;

    while i < left.len() && j < right.len() {
        let (ca, cb) = (left[i], right[j]);

        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let start_a = i;
            let start_b = j;
            while i < left.len() && left[i].is_ascii_digit() {
                i += 1;
            }
            while j < right.len() && right[j].is_ascii_digit() {
                j += 1;
            }
            let da = &left[start_a..i];
            let db = &right[start_b..j];
            let ta = trim_zeroes(da);
            let tb = trim_zeroes(db);
            let ordering = ta
                .len()
                .cmp(&tb.len())
                .then_with(|| ta.cmp(tb))
                .then_with(|| db.len().cmp(&da.len()));
            if ordering != Ordering::Equal {
                return ordering;
            }
            continue;
        }

        let la = ca.to_ascii_lowercase();
        let lb = cb.to_ascii_lowercase();
        if la != lb {
            return la.cmp(&lb);
        }
        i += 1;
        j += 1;
    }

    left.len().cmp(&right.len()).then_with(|| a.cmp(b))
}

fn trim_zeroes(digits: &[u8]) -> &[u8] {
    let first_non_zero = digits.iter().position(|byte| *byte != b'0');
    match first_non_zero {
        Some(index) => &digits[index..],
        None => &digits[digits.len().saturating_sub(1)..],
    }
}

/// Sorts paths by their file name using compare_names, breaking ties with the
/// full path so the order is deterministic.
pub fn sort_paths(paths: &mut [std::path::PathBuf]) {
    paths.sort_by(|a, b| {
        let name_a = a.file_name().map(|n| n.to_string_lossy().into_owned());
        let name_b = b.file_name().map(|n| n.to_string_lossy().into_owned());
        match (name_a, name_b) {
            (Some(name_a), Some(name_b)) => {
                compare_names(&name_a, &name_b).then_with(|| a.as_os_str().cmp(b.as_os_str()))
            }
            _ => a.as_os_str().cmp(b.as_os_str()),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn numeric_runs_sort_like_numbers() {
        let mut paths: Vec<PathBuf> = ["10.txt", "2.txt", "1.txt", "001.txt", "a.txt"]
            .iter()
            .map(PathBuf::from)
            .collect();
        sort_paths(&mut paths);
        let names: Vec<String> = paths
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["001.txt", "1.txt", "2.txt", "10.txt", "a.txt"]);
    }

    #[test]
    fn alphabetic_fallback_is_case_insensitive() {
        let mut names = vec!["banana", "Apple", "cherry"];
        names.sort_by(|a, b| compare_names(a, b));
        assert_eq!(names, vec!["Apple", "banana", "cherry"]);
    }

    #[test]
    fn mixed_numbers_and_words() {
        let mut names = vec!["page 11", "page 2", "Chapter 1", "appendix"];
        names.sort_by(|a, b| compare_names(a, b));
        assert_eq!(names, vec!["appendix", "Chapter 1", "page 2", "page 11"]);
    }
}
