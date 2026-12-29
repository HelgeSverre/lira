//! Typo suggestion engine for type-checker diagnostics.
//!
//! Uses Optimal String Alignment (restricted Damerau-Levenshtein) distance to
//! find the closest in-scope identifier, member, variant, or type name while
//! keeping false positives out of short identifiers and hiding compiler-internal
//! names. Pure `#![no_std]` + `alloc`.

use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

/// Compute the Optimal String Alignment (restricted Damerau-Levenshtein) edit
/// distance between two character slices.
///
/// Counts single-character insertions, deletions, substitutions, and adjacent
/// transpositions, each at cost 1.
pub(crate) fn damerau_levenshtein(a: &[char], b: &[char]) -> usize {
    let m = a.len();
    let n = b.len();
    if m == 0 {
        return n;
    }
    if n == 0 {
        return m;
    }

    let mut prev_prev = vec![0usize; n + 1];
    let mut prev: Vec<usize> = (0..=n).collect();
    let mut curr = vec![0usize; n + 1];

    for (i, &ca) in a.iter().enumerate() {
        let row = i + 1;
        curr[0] = row;

        for (j, &cb) in b.iter().enumerate() {
            let col = j + 1;
            let cost = usize::from(ca != cb);
            let deletion = prev[col] + 1;
            let insertion = curr[col - 1] + 1;
            let substitution = prev[col - 1] + cost;
            let mut best = deletion.min(insertion).min(substitution);

            if i > 0 && j > 0 && ca == b[j - 1] && a[i - 1] == cb {
                best = best.min(prev_prev[col - 2] + 1);
            }

            curr[col] = best;
        }

        core::mem::swap(&mut prev_prev, &mut prev);
        core::mem::swap(&mut prev, &mut curr);
    }

    prev[n]
}

/// Return the best "did you mean" candidate for `target`, or `None` if no
/// candidate is close enough.
///
/// Anti-noise rules:
/// - Targets with length `<= 1` never receive suggestions.
/// - Candidates with length `< 2` or starting with `"__"` / `"$"` are ignored.
/// - Targets of length `2..=3` require edit distance `<= 1`.
/// - Targets of length `>= 4` require edit distance `<= 2`.
/// - Case-insensitive exact matches are scored at distance 1 and break ties
///   ahead of other distance-1 candidates.
/// - Remaining ties break lexicographically so results never depend on
///   `HashMap` iteration order.
pub(crate) fn best_suggestion<'a>(
    target: &str,
    candidates: impl IntoIterator<Item = &'a str>,
) -> Option<String> {
    let target_chars: Vec<char> = target.chars().collect();
    let target_len = target_chars.len();
    if target_len <= 1 {
        return None;
    }

    let max_dist = if target_len <= 3 { 1 } else { 2 };
    let target_lower = target.to_lowercase();

    // Tuple ordering: (distance, !is_case_exact, candidate)
    let mut best: Option<(usize, bool, &str)> = None;

    for candidate in candidates {
        if candidate == target || is_internal_name(candidate) {
            continue;
        }

        let cand_chars: Vec<char> = candidate.chars().collect();
        let cand_len = cand_chars.len();
        if cand_len < 2 {
            continue;
        }

        let case_exact = candidate.to_lowercase() == target_lower;
        if !case_exact && target_len.abs_diff(cand_len) > max_dist {
            continue;
        }

        let dist = if case_exact {
            1
        } else {
            damerau_levenshtein(&target_chars, &cand_chars)
        };

        if dist > max_dist {
            continue;
        }

        let key = (dist, !case_exact, candidate);
        if best.is_none_or(|current| key < current) {
            best = Some(key);
        }
    }

    best.map(|(_, _, name)| name.to_string())
}

fn is_internal_name(name: &str) -> bool {
    name.starts_with("__") || name.starts_with('$')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chars(s: &str) -> Vec<char> {
        s.chars().collect()
    }

    #[test]
    fn damerau_levenshtein_handles_edits_and_transpositions() {
        assert_eq!(damerau_levenshtein(&chars(""), &chars("")), 0);
        assert_eq!(damerau_levenshtein(&chars("abc"), &chars("")), 3);
        assert_eq!(damerau_levenshtein(&chars(""), &chars("abc")), 3);
        assert_eq!(damerau_levenshtein(&chars("count"), &chars("count")), 0);
        // Adjacent transposition has cost 1.
        assert_eq!(damerau_levenshtein(&chars("conut"), &chars("count")), 1);
        assert_eq!(damerau_levenshtein(&chars("pritnln"), &chars("println")), 1);
        assert_eq!(damerau_levenshtein(&chars("psuh"), &chars("push")), 1);
        // Insertion, deletion, substitution.
        assert_eq!(damerau_levenshtein(&chars("strng"), &chars("string")), 1);
        assert_eq!(damerau_levenshtein(&chars("Grren"), &chars("Green")), 1);
        assert_eq!(damerau_levenshtein(&chars("colr"), &chars("Color")), 2);
    }

    #[test]
    fn anti_noise_thresholds_suppress_short_and_distant_matches() {
        // Length <= 1 never suggests.
        assert_eq!(best_suggestion("", ["ab", "cd"]), None);
        assert_eq!(best_suggestion("x", ["y", "z", "xx", "xy"]), None);

        // Length 2..=3 allows max distance 1 and requires candidate len >= 2.
        assert_eq!(best_suggestion("ab", ["a", "b"]), None);
        assert_eq!(best_suggestion("ab", ["ac", "xyz"]), Some("ac".to_string()));
        assert_eq!(best_suggestion("foo", ["bar", "fzz"]), None);

        // Length >= 4 allows max distance 2, rejects >= 3.
        assert_eq!(best_suggestion("missing", ["a", "alpha", "count"]), None);
        assert_eq!(
            best_suggestion("colr", ["Color", "Shape"]),
            Some("Color".to_string())
        );
    }

    #[test]
    fn skips_internal_compiler_names_and_exact_matches() {
        assert_eq!(
            best_suggestion("__rx_vl", ["__rx_val", "__lira_tmp", "__reactive_id"]),
            None
        );
        assert_eq!(
            best_suggestion("rx_val", ["__rx_val", "$lira_builtin_range"]),
            None
        );
        assert_eq!(best_suggestion("count", ["count"]), None);
    }

    #[test]
    fn breaks_ties_deterministically_and_prefers_case_exact() {
        // Case-insensitive exact match beats another distance-1 typo regardless of order.
        assert_eq!(
            best_suggestion("count", ["conut", "Count"]),
            Some("Count".to_string())
        );
        assert_eq!(
            best_suggestion("count", ["Count", "conut"]),
            Some("Count".to_string())
        );
        // Full-case mismatch still matches via case-insensitive exact match.
        assert_eq!(
            best_suggestion("USER", ["User", "Usre"]),
            Some("User".to_string())
        );
        // Equal-distance non-exact ties break lexicographically regardless of input order.
        assert_eq!(
            best_suggestion("cart", ["part", "dart", "bart"]),
            Some("bart".to_string())
        );
        assert_eq!(
            best_suggestion("cart", ["bart", "dart", "part"]),
            Some("bart".to_string())
        );
    }
}
