//! Fast subsequence fuzzy matcher with word-boundary, prefix, consecutive-run,
//! and multi-token scoring.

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
    let cand_lower: Vec<char> = cand_chars.iter().map(|c| c.to_ascii_lowercase()).collect();

    let mut total: i64 = 0;
    for token in trimmed.split_whitespace() {
        total += score_token(token, &cand_chars, &cand_lower)?;
    }

    // Slight preference for tighter/shorter candidate names.
    total -= (cand_chars.len() as i64).min(80) / 2;
    Some(total)
}

fn score_token(token: &str, cand_chars: &[char], cand_lower: &[char]) -> Option<i64> {
    let q_lower: Vec<char> = token.chars().map(|c| c.to_ascii_lowercase()).collect();
    if q_lower.is_empty() {
        return Some(0);
    }
    if q_lower.len() > cand_lower.len() {
        return None;
    }

    // Fast exact / prefix checks for top-tier scores
    if cand_lower == q_lower.as_slice() {
        return Some(500);
    }
    if cand_lower.starts_with(&q_lower) {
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
}
