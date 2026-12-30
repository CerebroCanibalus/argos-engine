use flojo_mcp::prelude::*;

use crate::config::Config;
use crate::error::ArgosError;
use crate::limits::clamp_limit;
use crate::quality;
use crate::research as research_engine;
use crate::types::ResearchOutcome;

#[tool(
    description = "Multi-query research: widens recall by running several heuristic variants of the question in parallel (synonym expansion, comparison splitting, keyword condensation, intent templates) and fuses their results with cross-query consensus scoring and canonical URL dedup. `profile` is REQUIRED (web, academic, code, news, knowledge, data, media, local); choose the specific family for the topic. Each sub-query hands off to a related profile when its own family yields no usable results. Returns a compact digest: {results, queries (the sub-queries run), providers, warnings, stats (queries_run, unique_sources, overlap, total_raw)}. No LLM synthesis is performed; this is a multi-query search fusion, not a prose answer. Use `search` for a single focused query.",
    read_only_hint = true,
    destructive_hint = false,
    idempotent_hint = true,
    open_world_hint = true
)]
pub async fn research(
    query: String,
    limit: Option<usize>,
    max_queries: Option<usize>,
    domains: Option<Vec<String>>,
    profile: String,
    freshness: Option<String>,
    strict: Option<bool>,
) -> Result<ResearchOutcome, ToolError> {
    let relevance_query = query.trim().to_string();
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
    let max_queries = max_queries.unwrap_or(3).clamp(1, 6);

    let config = Config::from_env();
    // Validate profile before any network access.
    let _ = crate::metasearch::MetasearchRouter::for_profile(&config, &profile)?;

    let outcome = research_engine::run(
        &config,
        &profile,
        &relevance_query,
        clamp_limit(limit),
        max_queries,
        &domains,
        strict,
        freshness.as_deref(),
    )
    .await?;

    Ok(outcome)
}
