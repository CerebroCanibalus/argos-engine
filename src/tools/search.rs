use flojo_mcp::prelude::*;

use crate::config::Config;
use crate::error::ArgosError;
use crate::limits::{clamp_limit, clamp_page};
use crate::quality;
use crate::types::SearchOutcome;

#[tool(
    description = "Metasearch through a native router. `profile` is REQUIRED and picks the provider family: 'web' (DuckDuckGo, Bing, Brave, optional Tavily/Brave API, indie web), 'academic' (OpenAlex, Crossref, arXiv, PubMed...), 'code' (GitHub, registries, Stack Exchange), 'news' (GDELT, Hacker News, Reddit...), 'knowledge' (Wikipedia, Wikidata, Internet Archive...), 'data' (weather, FX, countries, food, quakes...), 'media' (MusicBrainz, iTunes), 'local' (Nominatim, Zippopotam). Pick the most specific profile: there is no catch-all. If the chosen family yields no usable results, it hands the query to a related profile (e.g. web -> knowledge) and says so in warnings. Results are fused with weighted RRF and canonical URL dedup; providers that error or rate-limit are reported, never silently hidden. Compact results: url, source (hostname), title, snippet, engine. Optional `domains` strictly filters returned hosts and adds site: hints upstream.",
    read_only_hint = true,
    destructive_hint = false,
    idempotent_hint = true,
    open_world_hint = true
)]
pub async fn search(
    query: String,
    limit: Option<usize>,
    page: Option<usize>,
    domains: Option<Vec<String>>,
    profile: String,
    freshness: Option<String>,
    strict: Option<bool>,
) -> Result<SearchOutcome, ToolError> {
    let relevance_query = query.trim().to_string();
    // Query rewriting: normalize + synonym expansion for upstream providers.
    let rewritten_query = crate::query_rewrite::rewrite(&relevance_query);
    if relevance_query.is_empty() {
        return Err(ArgosError::InvalidQuery("query must not be empty".into()).into());
    }

    let profile = profile.trim().to_ascii_lowercase();
    if profile.is_empty() {
        return Err(ArgosError::InvalidQuery(format!(
            "profile is required; available profiles: {}",
            crate::metasearch::PROFILE_IDS.join(", ")
        ))
        .into());
    }

    let freshness = match freshness
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        None => None,
        Some(value) => {
            let value = value.to_ascii_lowercase();
            match value.as_str() {
                "day" | "week" | "month" | "year" | "all" => Some(value),
                _ => {
                    return Err(ArgosError::InvalidQuery(format!(
                        "freshness must be one of day, week, month, year, all (got {value:?})"
                    ))
                    .into());
                }
            }
        }
    };

    let strict = strict.unwrap_or(true);

    let domains = quality::normalize_domains(domains.as_deref())?;
    let provider_query = quality::scoped_query(&rewritten_query, &domains);

    let config = Config::from_env();
    let mut outcome = crate::metasearch::search_with_handoff(
        &config,
        &profile,
        &provider_query,
        &relevance_query,
        clamp_limit(limit),
        clamp_page(page),
        &domains,
        strict,
    )
    .await?;

    // Freshness filter (heuristic: uses published_at or a 4-digit year in the
    // snippet/title/url). Results without any date pass through.
    if let Some(freshness) = freshness.as_deref()
        && freshness != "all"
    {
        let current_year: i32 = 2026;
        let min_year = if freshness == "year" {
            current_year - 1
        } else {
            current_year
        };
        outcome.results.retain(|r| {
            let year = r
                .published_at
                .as_deref()
                .and_then(extract_year)
                .or_else(|| extract_year(&format!("{} {} {}", r.title, r.snippet, r.url)));
            year.is_none_or(|y| y >= min_year)
        });
    }

    Ok(outcome)
}

#[allow(clippy::collapsible_if)]
fn extract_year(text: &str) -> Option<i32> {
    // Find the first 4-digit year in the 1900..=2100 range.
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 4 <= bytes.len() {
        if bytes[i].is_ascii_digit()
            && bytes[i + 1].is_ascii_digit()
            && bytes[i + 2].is_ascii_digit()
            && bytes[i + 3].is_ascii_digit()
        {
            // Ensure word boundary-ish: not part of a longer digit run.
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
