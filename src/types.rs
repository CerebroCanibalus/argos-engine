//! Public result contracts shared by tools and providers.

use flojo_mcp::schemars::JsonSchema;
use flojo_mcp::serde::{Deserialize, Serialize};

/// Normalized, compact search result (token-efficient payload).
#[derive(Serialize, Deserialize, JsonSchema, Clone, Debug)]
pub struct SearchResult {
    /// Result URL
    pub url: String,
    /// Compact hostname the result points at (no scheme, no path, no `www.`)
    pub source: String,
    /// Page title (truncated)
    pub title: String,
    /// Short snippet, already truncated to keep payloads small
    pub snippet: String,
    /// Engine that produced the result (duckduckgo, bing, brave, ...)
    pub engine: Option<String>,
    /// Publication/update date when the provider exposes one (ISO 8601 when possible)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
}

/// Per-provider outcome for one [`search`] call.
///
/// One entry per configured provider (always - even if the engine failed), so
/// the agent sees exactly which engines contributed, which were empty, and
/// which errored. The fanout never silently hides a missing provider.
///
/// `Vec<ProviderEntry>` instead of `BTreeMap` to keep a single `schemars`
/// version in the dep graph (`BTreeMap`'s `JsonSchema` impl comes from a
/// newer `schemars` that `rmcp` pulls in, while our types derive from
/// `flojo_mcp`'s `schemars`).
#[derive(Serialize, Deserialize, JsonSchema, Clone, Debug)]
pub struct SearchOutcome {
    /// Merged organic results, deduplicated by URL.
    pub results: Vec<SearchResult>,
    /// One entry per provider, in fanout order.
    pub providers: Vec<ProviderEntry>,
    /// Human-readable warnings, one per degraded provider.
    pub warnings: Vec<String>,
}

/// `(provider name, status)` row in [`SearchOutcome::providers`].
#[derive(Serialize, Deserialize, JsonSchema, Clone, Debug)]
pub struct ProviderEntry {
    /// Provider name (duckduckgo, bing, brave, ...).
    pub name: String,
    /// What happened with this provider during the call.
    pub status: ProviderStatus,
}

/// What happened with one provider during a single search call.
#[derive(Serialize, Deserialize, JsonSchema, Clone, Debug)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProviderStatus {
    /// Provider returned this many usable results.
    Ok { count: usize },
    /// Provider answered with HTTP200 but yielded no organic results.
    Empty,
    /// Provider returned results, but all of them failed Argos' domain or
    /// relevance quality gate.
    Filtered { returned: usize },
    /// Provider returned an anti-bot rate-limit response.
    RateLimited {
        /// HTTP status observed (202/403/429 in the wild).
        status: u16,
        /// Delay the server asked for, when it advertised one.
        #[serde(skip_serializing_if = "Option::is_none")]
        retry_after_secs: Option<u64>,
    },
    /// Provider could not be reached (transport error, timeout, ...).
    Unreachable { message: String },
}

/// Cross-query research outcome: fused results from several heuristic
/// sub-queries, plus the queries that were run and aggregate stats.
#[derive(Serialize, Deserialize, JsonSchema, Clone, Debug)]
pub struct ResearchOutcome {
    /// Fused results, deduplicated by URL across all sub-queries.
    pub results: Vec<SearchResult>,
    /// Sub-queries that were actually executed (deduplicated).
    pub queries: Vec<String>,
    /// One entry per provider that contributed across the fan-out.
    pub providers: Vec<ProviderEntry>,
    /// Human-readable warnings aggregated from every sub-query.
    pub warnings: Vec<String>,
    /// Aggregate statistics about the fan-out.
    pub stats: ResearchStats,
}

/// Aggregate statistics for one [`research`] call.
#[derive(Serialize, Deserialize, JsonSchema, Clone, Debug)]
pub struct ResearchStats {
    /// Number of sub-queries executed.
    pub queries_run: usize,
    /// Number of distinct source hosts in the final result set.
    pub unique_sources: usize,
    /// Number of final results that appeared in more than one sub-query
    /// (a proxy for cross-query consensus).
    pub overlap: usize,
    /// Total raw results before cross-query dedup.
    pub total_raw: usize,
}

/// Engine health and configuration status.
#[derive(Serialize, Deserialize, JsonSchema, Clone, Debug)]
pub struct Status {
    /// Engine name
    pub name: String,
    /// Engine version
    pub version: String,
    /// Profile whose providers were probed
    pub profile: String,
    /// Configured search providers and their reachability
    pub providers: Vec<ProviderHealth>,
}

/// Reachability report for one configured provider.
#[derive(Serialize, Deserialize, JsonSchema, Clone, Debug)]
pub struct ProviderHealth {
    /// Provider name (duckduckgo, bing, openalex, ...)
    pub name: String,
    /// Whether the provider answered the transport probe
    pub reachable: bool,
}
