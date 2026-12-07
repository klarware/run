//! Fast subsequence fuzzy matcher with word-boundary, prefix, consecutive-run,
//! multi-token, and basename-preferred path scoring.

/// Compute a fuzzy match score for `query` against `candidate`.
///
/// Supports whitespace-separated multi-token queries (every token must match).
/// Returns `None` if any token does not match as a case-insensitive subsequence.
pub fn fuzzy_score(query: &str, candidate: &str) -> Option<i64> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Some(0);
    }

    let cand_chars: Vec<char> = candidate.chars().collect();
    if cand_chars.is_empty() {
        return None;
    }
    let cand_lower: Vec<char> = cand_chars.iter().map(|&c| norm_char(c)).collect();

    let mut total: i64 = 0;
    for token in trimmed.split_whitespace() {
        total += score_token(token, &cand_chars, &cand_lower)?;
    }

    // Slight preference for tighter/shorter candidate names.
    total -= (cand_chars.len() as i64).min(80) / 2;
    Some(total)
}

/// Pre-normalized query tokens for zero-allocation-per-token scanning across large indices.
#[derive(Debug, Clone)]
pub struct PreparedQuery {
    tokens: Vec<Vec<char>>,
}

impl PreparedQuery {
    pub fn new(query: &str) -> Self {
        let tokens = query
            .split_whitespace()
            .map(|t| t.chars().map(norm_char).collect::<Vec<char>>())
            .filter(|t| !t.is_empty())
            .collect();
        Self { tokens }
    }

    pub fn is_empty(&self) -> bool {
        self.tokens.is_empty()
    }

    /// Score against `basename` (strongly preferred) and `full_path`, reusing caller-owned
    /// scratch buffers to avoid heap allocations across 100k+ entries.
    pub fn score_path_with_scratch(
        &self,
        basename: &str,
        full_path: &str,
        name_chars: &mut Vec<char>,
        name_lower: &mut Vec<char>,
        path_chars: &mut Vec<char>,
        path_lower: &mut Vec<char>,
    ) -> Option<i64> {
        if self.tokens.is_empty() {
            return Some(0);
        }
        name_chars.clear();
        name_lower.clear();
        for c in basename.chars() {
            name_chars.push(c);
            name_lower.push(norm_char(c));
        }

        let mut path_loaded = false;
        let mut total: i64 = 0;
        for token in &self.tokens {
            if let Some(s) = score_token_chars(token, name_chars, name_lower) {
                total += s + 120;
            } else {
                if !path_loaded {
                    path_chars.clear();
                    path_lower.clear();
                    for c in full_path.chars() {
                        path_chars.push(c);
                        path_lower.push(norm_char(c));
                    }
                    path_loaded = true;
                }
                total += score_token_chars(token, path_chars, path_lower)?;
            }
        }
        total -= (name_chars.len() as i64).min(80) / 2;
        Some(total)
    }
}

/// Score `query` against both `basename` (strongly preferred) and `full_path`.
///
/// Every whitespace-separated token must match either `basename` or `full_path`.
/// Tokens matching `basename` earn a strong bonus so filename/app-name hits always
/// outrank path-only hits, while full path segments remain searchable (including
/// forward-slash queries against Windows backslash paths).
pub fn fuzzy_score_path(query: &str, basename: &str, full_path: &str) -> Option<i64> {
    let prepared = PreparedQuery::new(query);
    let (mut nc, mut nl, mut pc, mut pl) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    prepared.score_path_with_scratch(basename, full_path, &mut nc, &mut nl, &mut pc, &mut pl)
}

/// Return sorted, deduplicated character indices in `basename` matched by `query` tokens,
/// for highlighting matched characters in the UI.
pub fn fuzzy_match_indices(query: &str, basename: &str) -> Vec<usize> {
    let trimmed = query.trim();
    if trimmed.is_empty() || basename.is_empty() {
        return Vec::new();
    }
    let cand_lower: Vec<char> = basename.chars().map(norm_char).collect();
    let mut matched = vec![false; cand_lower.len()];

    for token in trimmed.split_whitespace() {
        let q_lower: Vec<char> = token.chars().map(norm_char).collect();
        if q_lower.is_empty() || q_lower.len() > cand_lower.len() {
            continue;
        }
        // Prefer exact substring match for cleanest visual highlighting
        if let Some(pos) = cand_lower
            .windows(q_lower.len())
            .position(|w| w == q_lower.as_slice())
        {
            for slot in &mut matched[pos..pos + q_lower.len()] {
                *slot = true;
            }
            continue;
        }
        // Otherwise collect greedy subsequence positions if the whole token matches
        let mut qi = 0;
        let mut positions = Vec::with_capacity(q_lower.len());
        for (ci, &ch) in cand_lower.iter().enumerate() {
            if ch == q_lower[qi] {
                positions.push(ci);
                qi += 1;
                if qi == q_lower.len() {
                    break;
                }
            }
        }
        if qi == q_lower.len() {
            for pos in positions {
                matched[pos] = true;
            }
        }
    }

    matched
        .into_iter()
        .enumerate()
        .filter_map(|(i, hit)| hit.then_some(i))
        .collect()
}

fn norm_char(c: char) -> char {
    if c == '\\' {
        '/'
    } else if c.is_ascii() {
        c.to_ascii_lowercase()
    } else {
        c.to_lowercase().next().unwrap_or(c)
    }
}

fn score_token(token: &str, cand_chars: &[char], cand_lower: &[char]) -> Option<i64> {
    let q_lower: Vec<char> = token.chars().map(norm_char).collect();
    score_token_chars(&q_lower, cand_chars, cand_lower)
}

fn score_token_chars(q_lower: &[char], cand_chars: &[char], cand_lower: &[char]) -> Option<i64> {
    if q_lower.is_empty() {
        return Some(0);
    }
    if q_lower.len() > cand_lower.len() {
        return None;
    }

    // Fast exact / prefix checks for top-tier scores
    if cand_lower == q_lower {
        return Some(500);
    }
    if cand_lower.starts_with(q_lower) {
        return Some(350 + (q_lower.len() as i64) * 12);
    }

    // Subsequence scan with greedy boundary preference:
    // find earliest subsequence match while awarding bonuses for word boundaries & runs.
    let mut qi = 0;
    let mut score: i64 = 0;
    let mut prev_match: Option<usize> = None;
    let mut consecutive: i64 = 0;

    for ci in 0..cand_lower.len() {
        if cand_lower[ci] != q_lower[qi] {
            continue;
        }
        let mut char_bonus: i64 = 10;

        if ci == 0 {
            char_bonus += 35;
        } else {
            let prev = cand_chars[ci - 1];
            let curr = cand_chars[ci];
            if is_separator(prev) {
                char_bonus += 28;
            } else if prev.is_lowercase() && curr.is_uppercase() {
                // CamelCase boundary
                char_bonus += 24;
            }
        }

        if let Some(p) = prev_match {
            let gap = ci - p - 1;
            if gap == 0 {
                consecutive += 1;
                char_bonus += 18 + consecutive.min(6) * 4;
            } else {
                consecutive = 0;
                char_bonus -= (gap as i64).min(12);
            }
        }

        score += char_bonus;
        prev_match = Some(ci);
        qi += 1;
        if qi == q_lower.len() {
            return Some(score);
        }
    }

    None
}

fn is_separator(c: char) -> bool {
    matches!(c, ' ' | '-' | '_' | '.' | '/' | '\\' | '(' | '[' | ':')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fuzzy_ranks_exact_and_prefix_above_subsequence() {
        let exact = fuzzy_score("firefox", "Firefox").unwrap();
        let prefix = fuzzy_score("fire", "Firefox").unwrap();
        let subseq = fuzzy_score("ffx", "Firefox").unwrap();
        assert!(exact > prefix);
        assert!(prefix > subseq);
        assert!(fuzzy_score("xyz", "Firefox").is_none());
    }

    #[test]
    fn fuzzy_supports_multi_token_and_camel_case() {
        let hit = fuzzy_score("tax 2026", "2026_Quarterly_Tax_Statement.pdf");
        assert!(hit.is_some());
        let camel = fuzzy_score("vsc", "VisualStudioCode").unwrap();
        let scattered = fuzzy_score("vsc", "avbxsyc").unwrap();
        assert!(camel > scattered);
    }

    #[test]
    fn fuzzy_path_prefers_basename_but_matches_full_path_and_slashes() {
        let base_hit = fuzzy_score_path("report", "report.pdf", r"C:\Users\me\docs\report.pdf")
            .expect("basename hit");
        let path_hit = fuzzy_score_path("report", "notes.txt", r"C:\Users\me\reports\notes.txt")
            .expect("path hit");
        assert!(base_hit > path_hit);

        // Multi-token across path + basename
        assert!(
            fuzzy_score_path(
                "downloads tax",
                "tax_2026.pdf",
                r"C:\Users\me\Downloads\tax_2026.pdf"
            )
            .is_some()
        );

        // Forward slash query against Windows backslash path
        assert!(
            fuzzy_score_path(
                "downloads/tax",
                "tax_2026.pdf",
                r"C:\Users\me\Downloads\tax_2026.pdf"
            )
            .is_some()
        );
    }

    #[test]
    fn fuzzy_match_indices_finds_exact_and_subsequence_positions() {
        assert_eq!(
            fuzzy_match_indices("tax", "2026_Tax_Return.pdf"),
            vec![5, 6, 7]
        );
        assert_eq!(fuzzy_match_indices("ffx", "Firefox"), vec![0, 4, 6]);
        assert!(fuzzy_match_indices("xyz", "Firefox").is_empty());
    }
}
