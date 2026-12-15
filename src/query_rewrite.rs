//! Query rewriting: normalization, synonym expansion and intent detection.
//!
//! Keeps the search payload compact while widening recall: a query for
//! "rust async runtime" also reaches providers with "asynchronous runtime".

use std::collections::{HashMap, HashSet};

/// Known technical synonym groups. Keys are canonical; values are alternates.
fn synonyms() -> HashMap<&'static str, &'static [&'static str]> {
    let mut m = HashMap::new();
    m.insert("async", &["asynchronous"][..]);
    m.insert("runtime", &["engine", "executor"][..]);
    m.insert("vst", &["plugin", "instrument"][..]);
    m.insert("crate", &["package", "library"][..]);
    m.insert("npm", &["node", "javascript"][..]);
    m.insert("db", &["database"][..]);
    m.insert("auth", &["authentication", "authorization"][..]);
    m.insert("ml", &["machine learning"][..]);
    m.insert("ai", &["artificial intelligence"][..]);
    m.insert("ui", &["user interface"][..]);
    m.insert("api", &["endpoint", "interface"][..]);
    m
}

/// Return synonym alternates for a single term (empty if none).
pub fn synonym_alternates(term: &str) -> Vec<&'static str> {
    synonyms()
        .get(term.to_ascii_lowercase().as_str())
        .map(|alts| alts.to_vec())
        .unwrap_or_default()
}

/// Normalize whitespace and casing-insensitive cleanup; preserve original case
/// for providers that are case-sensitive.
pub fn normalize(query: &str) -> String {
    query.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Expand a query with synonym alternates using OR grouping.
/// Terms too generic to expand with synonyms (would dilute results).
const GENERIC_QUERY_TERMS: &[&str] = &[
    "rust",
    "code",
    "programming",
    "language",
    "software",
    "free",
    "best",
    "top",
    "how",
    "what",
    "the",
    "a",
    "an",
    "to",
    "in",
    "for",
    "of",
    "and",
    "or",
];

pub fn expand(query: &str) -> String {
    let synonyms = synonyms();
    let mut terms: Vec<String> = Vec::new();
    for token in query.split_whitespace() {
        let lower = token.to_ascii_lowercase();
        // Do not expand generic terms: their synonyms are too broad.
        if GENERIC_QUERY_TERMS.contains(&lower.as_str()) {
            terms.push(token.to_string());
            continue;
        }
        if let Some(alts) = synonyms.get(lower.as_str()) {
            // Prefer the first (most specific) alternate, not a full OR group,
            // to avoid diluting the query.
            let primary = alts.first().copied().unwrap_or(token);
            terms.push(format!("{token} {primary}"));
        } else {
            terms.push(token.to_string());
        }
    }
    terms.join(" ")
}

/// Detect a coarse intent from the query. Used to bias provider selection in
/// the future; for now it is informational.
#[allow(dead_code)]
pub fn intent(query: &str) -> &'static str {
    let lower = query.to_ascii_lowercase();
    if lower.contains("how to") || lower.contains("how do") {
        "howto"
    } else if lower.contains("crate") || lower.contains("package") || lower.contains("library") {
        "package"
    } else if lower.contains("paper") || lower.contains("study") || lower.contains("research") {
        "academic"
    } else if lower.contains("news") || lower.contains("latest") || lower.contains("update") {
        "news"
    } else {
        "general"
    }
}

/// Full rewrite: normalize + expand. Returns the query to send upstream.
pub fn rewrite(query: &str) -> String {
    expand(&normalize(query))
}

/// Heuristic sub-query generation for multi-query research fan-out.
///
/// No LLM is involved: the variants come from synonym expansion, comparison
/// splitting, keyword condensation and a few intent-based templates. The
/// original (normalized) query is always first. Results are deduplicated
/// case-insensitively and capped at `max`.
pub fn subqueries(query: &str, max: usize) -> Vec<String> {
    let max = max.clamp(1, 8);
    let norm = normalize(query);
    if norm.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut push = |q: String| {
        let q = normalize(&q);
        if q.is_empty() {
            return;
        }
        let key = q.to_ascii_lowercase();
        if seen.insert(key) && out.len() < max {
            out.push(q);
        }
    };

    // 1. Original.
    push(norm.clone());

    // 2. Synonym-expanded rewrite, if it differs.
    let rw = rewrite(&norm);
    if !rw.eq_ignore_ascii_case(&norm) {
        push(rw);
    }

    let lower = norm.to_ascii_lowercase();

    // 3. Comparison / conjunction splitting.
    for sep in [" vs ", " versus ", " or "] {
        if let Some(pos) = lower.find(sep) {
            let left = norm[..pos].trim().to_string();
            let right = norm[pos + sep.len()..].trim().to_string();
            push(left);
            push(right);
        }
    }

    // 4. Keyword condensation: drop a small set of stopwords and keep the
    //    remaining terms. Useful when the original is a long question.
    const STOPWORDS: &[&str] = &[
        "how", "to", "do", "i", "a", "an", "the", "is", "are", "what", "why", "when", "where",
        "which", "of", "for", "in", "on", "with", "and", "or", "best",
    ];
    let keywords: Vec<&str> = norm
        .split_whitespace()
        .filter(|t| !STOPWORDS.contains(&t.to_ascii_lowercase().as_str()))
        .collect();
    if keywords.len() >= 2 && keywords.len() < norm.split_whitespace().count() {
        push(keywords.join(" "));
    }

    // 5. Intent-based templates.
    if lower.contains("how to") || lower.contains("how do") {
        // Strip the leading "how to"/"how do" to get the topic.
        let topic = lower
            .replace("how to", "")
            .replace("how do", "")
            .trim()
            .to_string();
        if !topic.is_empty() {
            push(format!("{topic} tutorial"));
            push(format!("{topic} guide"));
        }
    }
    if lower.contains("best ") {
        let topic = lower.replace("best ", "").trim().to_string();
        if !topic.is_empty() {
            push(format!("{topic} comparison"));
            push(format!("{topic} review"));
        }
    }
    if lower.starts_with("what is ") || lower.starts_with("what are ") {
        let topic = lower
            .trim_start_matches("what is ")
            .trim_start_matches("what are ")
            .trim()
            .to_string();
        if !topic.is_empty() {
            push(format!("{topic} overview"));
            push(format!("{topic} explained"));
        }
    }

    // 6. Short prefix+suffix variant for long queries (helps recall).
    let tokens: Vec<&str> = norm.split_whitespace().collect();
    if tokens.len() >= 4 {
        let short = format!("{} {}", tokens[0], tokens[tokens.len() - 1]);
        push(short);
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subqueries_original_first() {
        let q = subqueries("rust async runtime", 4);
        assert!(!q.is_empty());
        assert_eq!(q[0], "rust async runtime");
    }

    #[test]
    fn subqueries_comparison_splits() {
        let q = subqueries("rust vs go", 6);
        assert!(q.iter().any(|s| s == "rust"));
        assert!(q.iter().any(|s| s == "go"));
    }

    #[test]
    fn subqueries_capped() {
        let q = subqueries("how to build a search engine in rust", 3);
        assert!(q.len() <= 3);
    }

    #[test]
    fn subqueries_dedup() {
        let q = subqueries("rust rust", 5);
        let lower: Vec<String> = q.iter().map(|s| s.to_ascii_lowercase()).collect();
        let mut seen = std::collections::HashSet::new();
        for s in &lower {
            assert!(seen.insert(s.clone()), "duplicate: {s}");
        }
    }
}
