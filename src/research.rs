//! Multi-query research: heuristic sub-query fan-out + cross-query fusion.
//!
//! Argos has no LLM, so `research` is a *multi-query search*: it widens
//! recall by running several heuristic variants of the question in parallel
//! and fuses their results with URL dedup and cross-query consensus scoring.
//! The output is a compact digest (results + queries + stats), never a
//! synthesized prose answer.

use std::collections::{HashMap, HashSet};

use futures::future::join_all;

use crate::config::Config;
use crate::error::ArgosError;
use crate::metasearch::MetasearchRouter;
use crate::quality;
use crate::types::{ProviderEntry, ResearchOutcome, ResearchStats, SearchResult};

#[allow(clippy::too_many_arguments)]
pub async fn run(
    config: &Config,
    profile: &str,
    query: &str,
    limit: usize,
    max_queries: usize,
    domains: &[String],
    strict: bool,
    freshness: Option<&str>,
) -> Result<ResearchOutcome, ArgosError> {
    let profile = profile.to_string();
    let relevance = query.trim().to_string();
    if relevance.is_empty() {
        return Err(ArgosError::InvalidQuery("query must not be empty".into()));
    }

    let subs = crate::query_rewrite::subqueries(&relevance, max_queries);
    let queries: Vec<String> = if subs.is_empty() {
        vec![relevance.clone()]
    } else {
        subs
    };
    let n_queries = queries.len();

    let futs: Vec<_> = queries
        .iter()
        .map(|q| {
            let q = q.clone();
            let profile = profile.clone();
            let domains = domains.to_vec();
            let config = config.clone();
            let rq = q.clone();
            async move {
                let router = MetasearchRouter::for_profile(&config, &profile)?;
                let pq = quality::scoped_query(&crate::query_rewrite::rewrite(&q), &domains);
                router.run(&pq, &rq, limit, 1, &domains, strict).await
            }
        })
        .collect();
    let outcomes = join_all(futs).await;

    // Cross-query fusion: dedup by canonical URL, keep the richest snippet,
    // and count how many sub-queries each surviving URL appeared in.
    struct Fused {
        result: SearchResult,
        hits: HashSet<usize>,
    }
    let mut fused: HashMap<String, Fused> = HashMap::new();
    let mut total_raw: usize = 0;
    let mut all_providers: Vec<ProviderEntry> = Vec::new();
    let mut all_warnings: Vec<String> = Vec::new();
    let mut seen_provider: HashSet<String> = HashSet::new();

    for (qi, outcome) in outcomes.into_iter().enumerate() {
        match outcome {
            Ok(o) => {
                total_raw += o.results.len();
                for r in o.results {
                    let key = crate::providers::fanout::normalize_url(&r.url);
                    let entry = fused.entry(key).or_insert_with(|| Fused {
                        result: r.clone(),
                        hits: HashSet::new(),
                    });
                    entry.hits.insert(qi);
                    // Keep the richest metadata.
                    if r.snippet.chars().count() > entry.result.snippet.chars().count() {
                        entry.result.snippet = r.snippet.clone();
                    }
                    if r.title.chars().count() > entry.result.title.chars().count() {
                        entry.result.title = r.title.clone();
                    }
                }
                for pe in o.providers {
                    if seen_provider.insert(pe.name.clone()) {
                        all_providers.push(pe);
                    }
                }
                for w in o.warnings {
                    if !all_warnings.iter().any(|x| x == &w) {
                        all_warnings.push(w);
                    }
                }
            }
            Err(e) => {
                all_warnings.push(format!("sub-query {} failed: {e}", qi + 1));
            }
        }
    }

    // Freshness filter (same heuristic as search).
    let mut candidates: Vec<(usize, SearchResult)> = fused
        .into_values()
        .map(|f| (f.hits.len(), f.result))
        .collect();

    if let Some(freshness) = freshness
        && freshness != "all"
    {
        let current_year: i32 = 2026;
        let min_year = if freshness == "year" {
            current_year - 1
        } else {
            current_year
        };
        candidates.retain(|(_, r)| {
            let year = extract_year(r.published_at.as_deref().unwrap_or(""))
                .or_else(|| extract_year(&format!("{} {} {}", r.title, r.snippet, r.url)));
            year.is_none_or(|y| y >= min_year)
        });
    }

    // Sort: cross-query consensus first, then by (cheap) title length tiebreak.
    candidates
        .sort_by(|(la, ra), (lb, rb)| lb.cmp(la).then_with(|| rb.title.len().cmp(&ra.title.len())));

    let overlap = candidates.iter().filter(|(h, _)| *h > 1).count();
    let mut selected: Vec<SearchResult> =
        candidates.into_iter().take(limit).map(|(_, r)| r).collect();

    // Per-source concentration guard: at most 2 per host, fill rest on second pass.
    let mut by_host: std::collections::HashMap<String, usize> = HashMap::new();
    let mut first_pass: Vec<SearchResult> = Vec::new();
    let mut deferred: Vec<SearchResult> = Vec::new();
    for r in selected.drain(..) {
        let host = host_of(&r.url);
        let count = by_host.get(&host).copied().unwrap_or(0);
        if count < 2 {
            *by_host.entry(host).or_insert(0) += 1;
            first_pass.push(r);
        } else {
            deferred.push(r);
        }
    }
    first_pass.extend(deferred);
    first_pass.truncate(limit);
    selected = first_pass;

    let unique_sources = selected
        .iter()
        .map(|r| host_of(&r.url))
        .collect::<HashSet<_>>()
        .len();

    Ok(ResearchOutcome {
        results: selected,
        queries,
        providers: all_providers,
        warnings: all_warnings,
        stats: ResearchStats {
            queries_run: n_queries,
            unique_sources,
            overlap,
            total_raw,
        },
    })
}

// fix queries_run after: need count before move. We'll restructure: compute n_queries before.
// (placeholder handled below by recomputing)

fn host_of(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|p| {
            p.host_str()
                .map(|h| h.trim_start_matches("www.").to_ascii_lowercase())
        })
        .unwrap_or_default()
}

#[allow(clippy::collapsible_if)]
fn extract_year(text: &str) -> Option<i32> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 4 <= bytes.len() {
        if bytes[i].is_ascii_digit()
            && bytes[i + 1].is_ascii_digit()
            && bytes[i + 2].is_ascii_digit()
            && bytes[i + 3].is_ascii_digit()
        {
            let before_ok = i == 0 || !bytes[i - 1].is_ascii_digit();
            let after_ok = i + 4 == bytes.len() || !bytes[i + 4].is_ascii_digit();
            if before_ok && after_ok {
                if let Ok(s) = std::str::from_utf8(&bytes[i..i + 4]) {
                    if let Ok(y) = s.parse::<i32>() {
                        if (1900..=2100).contains(&y) {
                            return Some(y);
                        }
                    }
                }
            }
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn empty_query_rejected() {
        let config = Config::default();
        let err = run(&config, "general", "   ", 5, 3, &[], true, None)
            .await
            .expect_err("empty must fail");
        assert!(err.to_string().contains("empty"));
    }
}
