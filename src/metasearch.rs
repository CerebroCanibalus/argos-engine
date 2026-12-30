//! Native metasearch registry, runtime state and provider selection.
//!
//! The current providers remain behind [`Fanout`]. This module adds the
//! policy layer needed before adding more adapters: manifests describe what a
//! provider is, shared state remembers cooldowns, and the selector chooses a
//! bounded set of eligible providers instead of launching every engine.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::config::Config;
use crate::error::ArgosError;
use crate::providers::fanout::Fanout;
use crate::types::{ProviderEntry, ProviderStatus, SearchOutcome};

/// Runtime state shared by router instances within one process.
pub type SharedProviderStates = Arc<Mutex<HashMap<String, ProviderState>>>;

/// Process-local cache of successful searches, plus per-key locks so concurrent
/// identical queries share one upstream request instead of stampeding.
type SharedSearchCache = Arc<Mutex<HashMap<CacheKey, CacheEntry>>>;
type SharedSearchLocks = Arc<Mutex<HashMap<CacheKey, Arc<tokio::sync::Mutex<()>>>>>;

/// Short enough to be invisible to the agent, long enough to absorb the
/// duplicate calls a tool-using loop makes while reformulating one question.
const SEARCH_CACHE_TTL: Duration = Duration::from_secs(60);
const SEARCH_CACHE_CAPACITY: usize = 256;

/// Every field that changes the result set must be part of the key.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct CacheKey {
    profile: String,
    query: String,
    limit: usize,
    page: usize,
    domains: Vec<String>,
}

struct CacheEntry {
    outcome: SearchOutcome,
    expires_at: Instant,
    sequence: u64,
}

/// The broad provider categories used by profiles and benchmarks.
/// Additional variants are reserved for the M1.3 adapter wave.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProviderCategory {
    Web,
    Academic,
    Code,
    News,
    Knowledge,
    Data,
    Media,
    Local,
}

/// The transport family of a provider adapter.
/// Additional variants are reserved for the M1.3 adapter wave.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProviderKind {
    Html,
    Api,
    Aggregator,
    Local,
}

/// How an adapter authenticates.
/// Key-required variants are reserved for the M1.4 adapter wave.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuthKind {
    None,
    Optional,
    Required,
}

/// Operational policy for an adapter.
/// Paid/key policies are reserved for later adapter waves.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProviderPolicy {
    Default,
    PublicApi,
    Vertical,
    UserKey,
    Paid,
    HtmlBeta,
    LocalOnly,
}

/// Cost class. This is metadata, not a promise that a free tier will persist.
/// Paid/free-tier variants are reserved for the adapter waves.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CostClass {
    Free,
    FreeTier,
    Paid,
    UserInfrastructure,
}

/// Static description of one provider adapter.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderManifest {
    pub id: String,
    pub kind: ProviderKind,
    pub auth: AuthKind,
    pub auth_env: Option<String>,
    pub policy: ProviderPolicy,
    pub cost: CostClass,
    pub index_family: String,
    pub categories: Vec<ProviderCategory>,
    pub priority: i32,
    pub supports_domains: bool,
    pub supports_freshness: bool,
}

/// A bounded set of providers selected for a query category.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderProfile {
    pub id: String,
    pub members: Vec<String>,
    pub max_initial: usize,
    pub max_total: usize,
}

/// Runtime health of one provider.
/// Quota/auth/filtered states are reserved for adapters that need them.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProviderRuntimeStatus {
    Healthy,
    Cooldown,
    QuotaExhausted,
    AuthMissing,
    Filtered,
    Degraded,
    Unreachable,
}

/// Mutable, process-local provider state.
#[derive(Clone, Debug)]
pub struct ProviderState {
    pub status: ProviderRuntimeStatus,
    pub consecutive_failures: u32,
    pub cooldown_until: Option<Instant>,
    pub last_status_code: Option<u16>,
    pub last_quality: Option<f64>,
    pub last_success: Option<Instant>,
}

const COOLDOWN_BASE: Duration = Duration::from_secs(30);
const COOLDOWN_MAX: Duration = Duration::from_secs(15 * 60);
const RATE_LIMIT_COOLDOWN: Duration = Duration::from_secs(60);

impl ProviderState {
    fn new() -> Self {
        Self {
            status: ProviderRuntimeStatus::Healthy,
            consecutive_failures: 0,
            cooldown_until: None,
            last_status_code: None,
            last_quality: None,
            last_success: None,
        }
    }

    /// Whether this provider can be selected at `now`.
    pub fn available_at(&self, now: Instant) -> bool {
        match self.status {
            ProviderRuntimeStatus::Healthy
            | ProviderRuntimeStatus::Filtered
            | ProviderRuntimeStatus::Degraded => true,
            ProviderRuntimeStatus::Cooldown | ProviderRuntimeStatus::Unreachable => {
                self.cooldown_until.is_none_or(|until| until <= now)
            }
            ProviderRuntimeStatus::QuotaExhausted | ProviderRuntimeStatus::AuthMissing => false,
        }
    }

    fn delay_for_failure(&self) -> Duration {
        let exponent = self.consecutive_failures.saturating_sub(1).min(5);
        COOLDOWN_BASE
            .saturating_mul(2u32.saturating_pow(exponent))
            .min(COOLDOWN_MAX)
    }

    /// Record usable results and clear transient failure state.
    pub fn record_success_at(&mut self, now: Instant, quality: f64) {
        self.status = ProviderRuntimeStatus::Healthy;
        self.consecutive_failures = 0;
        self.cooldown_until = None;
        self.last_status_code = None;
        self.last_quality = Some(quality.clamp(0.0, 1.0));
        self.last_success = Some(now);
    }

    /// Record an anti-bot/rate-limit answer and open its circuit.
    ///
    /// When the server advertises a delay we honour it exactly instead of applying
    /// the conservative local default, so a polite `Retry-After: 11` does not cost
    /// the provider three minutes of availability.
    pub fn record_rate_limited_at(
        &mut self,
        now: Instant,
        status: u16,
        retry_after_secs: Option<u64>,
    ) {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        self.status = ProviderRuntimeStatus::Cooldown;
        let cooldown_secs = retry_after_secs
            .unwrap_or(RATE_LIMIT_COOLDOWN.as_secs())
            .clamp(1, 3600);
        self.cooldown_until = Some(now + Duration::from_secs(cooldown_secs));
        self.last_status_code = Some(status);
        self.last_quality = Some(0.0);
    }

    /// Record a transport failure with exponential cooldown.
    pub fn record_unreachable_at(&mut self, now: Instant) {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        self.status = ProviderRuntimeStatus::Unreachable;
        self.cooldown_until = Some(now + self.delay_for_failure());
        self.last_quality = Some(0.0);
    }

    /// Record a successful response with no usable quality, without opening a
    /// circuit. A genuinely empty topic should not be treated like an outage.
    pub fn record_empty_at(&mut self, now: Instant) {
        self.status = ProviderRuntimeStatus::Degraded;
        self.last_quality = Some(0.0);
        self.last_success = Some(now);
    }
}

/// Registry of manifests and shared runtime states.
pub struct ProviderRegistry {
    manifests: HashMap<String, ProviderManifest>,
    states: SharedProviderStates,
    profile: ProviderProfile,
}

impl ProviderRegistry {
    /// Build the `web` registry with injected state (deterministic tests).
    #[cfg(test)]
    pub fn from_config_with_state(config: &Config, states: SharedProviderStates) -> Self {
        Self::for_profile_with_state(config, states, "web")
            .expect("the web profile is always a valid registry build")
    }

    /// Build the registry for one profile, filtering configured providers by
    /// the categories that profile serves.
    pub fn for_profile(config: &Config, profile: &str) -> Result<Self, ArgosError> {
        Self::for_profile_with_state(config, shared_states(), profile)
    }

    /// Profile-aware construction with injected state.
    pub fn for_profile_with_state(
        config: &Config,
        states: SharedProviderStates,
        profile: &str,
    ) -> Result<Self, ArgosError> {
        let Some(categories) = profile_categories(profile) else {
            return Err(ArgosError::InvalidQuery(format!(
                "unknown profile {profile:?}; available profiles: {}",
                PROFILE_IDS.join(", ")
            )));
        };
        let mut manifests = HashMap::new();
        let mut members = Vec::new();
        let mut fallback_members = Vec::new();
        for id in &config.providers {
            let Some(manifest) = builtin_manifest(id) else {
                continue;
            };
            if manifests.insert(id.clone(), manifest.clone()).is_none() {
                states
                    .lock()
                    .expect("provider state lock")
                    .entry(id.clone())
                    .or_insert_with(ProviderState::new);
                // Remember every implemented provider so a profile whose
                // members are all in cooldown can still fall back instead of
                // reporting "no eligible providers" for a configured set.
                fallback_members.push(id.clone());
                if manifest
                    .categories
                    .iter()
                    .any(|category| categories.contains(category))
                {
                    members.push(id.clone());
                }
            }
        }
        // An empty profile (nothing configured for this category) degrades to
        // the full configured set rather than silently doing nothing.
        if members.is_empty() {
            members = fallback_members;
        }
        // Highest measured trust first, so the first wave spends its budget on
        // the indices most likely to answer.
        members.sort_by_key(|id| Reverse(manifests.get(id).map(|m| m.priority).unwrap_or(0)));
        Ok(Self {
            manifests,
            states,
            profile: ProviderProfile {
                id: profile.to_string(),
                members,
                max_initial: config.metasearch_initial,
                max_total: config.metasearch_total,
            },
        })
    }

    /// Identifier of the profile this registry serves.
    pub fn profile_id(&self) -> &str {
        &self.profile.id
    }

    /// Return the configured, implemented provider IDs in profile order.
    pub fn members(&self) -> Vec<String> {
        self.profile.members.clone()
    }

    /// Select up to the initial wave from currently eligible providers.
    #[cfg(test)]
    pub fn select(&self, now: Instant) -> Vec<String> {
        self.select_remaining(&HashSet::new(), now)
    }

    /// Select the next wave, excluding providers attempted in this call.
    pub fn select_remaining(&self, attempted: &HashSet<String>, now: Instant) -> Vec<String> {
        self.select_profile(&self.profile, attempted, now)
    }

    fn select_profile(
        &self,
        profile: &ProviderProfile,
        attempted: &HashSet<String>,
        now: Instant,
    ) -> Vec<String> {
        let states = self.states.lock().expect("provider state lock");
        let mut candidates: Vec<(i32, String)> = profile
            .members
            .iter()
            .filter(|id| !attempted.contains(*id))
            .filter_map(|id| {
                let manifest = self.manifests.get(id)?;
                let state = states.get(id)?;
                state.available_at(now).then(|| {
                    let quality = state.last_quality.unwrap_or(0.5);
                    let score = manifest.priority + (quality * 20.0).round() as i32;
                    (score, id.clone())
                })
            })
            .collect();
        drop(states);
        candidates.sort_by_key(|(score, _)| Reverse(*score));
        candidates
            .into_iter()
            .take(profile.max_initial.min(profile.max_total))
            .map(|(_, id)| id)
            .collect()
    }

    /// Apply one call's provider statuses to shared runtime state.
    pub fn record_outcome(&self, outcome: &SearchOutcome) {
        self.record_entries(&outcome.providers, Instant::now());
    }

    /// Apply a typed all-rate-limited error to shared runtime state.
    pub fn record_rate_limits(&self, providers: &[(String, u16, Option<u64>)]) {
        let now = Instant::now();
        let mut states = self.states.lock().expect("provider state lock");
        for (id, status, retry_after_secs) in providers {
            if let Some(state) = states.get_mut(id) {
                state.record_rate_limited_at(now, *status, *retry_after_secs);
            }
        }
    }

    fn record_entries(&self, entries: &[ProviderEntry], now: Instant) {
        let mut states = self.states.lock().expect("provider state lock");
        for entry in entries {
            let Some(state) = states.get_mut(&entry.name) else {
                continue;
            };
            match &entry.status {
                ProviderStatus::Ok { count } => {
                    let quality = (*count as f64 / 10.0).min(1.0);
                    state.record_success_at(now, quality);
                }
                ProviderStatus::Empty | ProviderStatus::Filtered { .. } => {
                    state.record_empty_at(now);
                }
                ProviderStatus::RateLimited {
                    status,
                    retry_after_secs,
                } => {
                    state.record_rate_limited_at(now, *status, *retry_after_secs);
                }
                ProviderStatus::Unreachable { .. } => {
                    state.record_unreachable_at(now);
                }
            }
        }
    }
}

/// Router used by the search tool. It preserves the current Fanout providers
/// while selecting only currently eligible IDs.
/// Run a search on `profile`, and when that family yields no usable results,
/// hand the query to the related profiles in order.
///
/// This is the "profiles pass results to each other" contract: the requested
/// profile is always tried first; only when it cannot answer (no usable
/// results, rate limits, no eligible provider, or an empty result set) do the
/// related profiles run. The winner's results are returned with a warning
/// explaining the hand-off, and every attempted provider is listed so the
/// caller can see what happened.
#[allow(clippy::too_many_arguments)]
pub async fn search_with_handoff(
    config: &Config,
    profile: &str,
    provider_query: &str,
    relevance_query: &str,
    limit: usize,
    page: usize,
    domains: &[String],
    strict: bool,
) -> Result<SearchOutcome, ArgosError> {
    if profile_categories(profile).is_none() {
        return Err(ArgosError::InvalidQuery(format!(
            "unknown profile {profile:?}; available profiles: {}",
            PROFILE_IDS.join(", ")
        )));
    }

    let mut warnings: Vec<String> = Vec::new();
    let mut attempted_providers: Vec<ProviderEntry> = Vec::new();
    let mut last_error: Option<ArgosError> = None;

    let chain = std::iter::once(profile).chain(fallback_profiles(profile).iter().copied());
    for candidate in chain {
        let router = match MetasearchRouter::for_profile(config, candidate) {
            Ok(router) => router,
            Err(error) => {
                last_error = Some(error);
                continue;
            }
        };
        match router
            .run(
                provider_query,
                relevance_query,
                limit,
                page,
                domains,
                strict,
            )
            .await
        {
            Ok(mut outcome) if !outcome.results.is_empty() => {
                if candidate != profile {
                    warnings.push(format!(
                        "handoff: profile `{profile}` gave no usable results; using `{candidate}`"
                    ));
                }
                let mut providers = attempted_providers;
                for entry in outcome.providers {
                    if !providers.iter().any(|existing| existing.name == entry.name) {
                        providers.push(entry);
                    }
                }
                outcome.providers = providers;
                let mut combined = warnings;
                combined.append(&mut outcome.warnings);
                outcome.warnings = combined;
                return Ok(outcome);
            }
            Ok(outcome) => {
                warnings.extend(outcome.warnings);
                for entry in outcome.providers {
                    if !attempted_providers
                        .iter()
                        .any(|existing| existing.name == entry.name)
                    {
                        attempted_providers.push(entry);
                    }
                }
            }
            Err(ArgosError::InvalidQuery(message)) => {
                return Err(ArgosError::InvalidQuery(message));
            }
            Err(error) => {
                warnings.push(format!("profile `{candidate}`: {error}"));
                last_error = Some(error);
            }
        }
    }

    Err(last_error.unwrap_or(ArgosError::NoUsableResults {
        returned: 0,
        rejected: 0,
    }))
}

pub struct MetasearchRouter {
    registry: ProviderRegistry,
    fanout: Fanout,
    cache: SharedSearchCache,
    cache_locks: SharedSearchLocks,
}

impl MetasearchRouter {
    /// Build the router for a named profile, rejecting unknown profiles before
    /// any network access so a typo never burns provider quota.
    pub fn for_profile(config: &Config, profile: &str) -> Result<Self, ArgosError> {
        Ok(Self {
            registry: ProviderRegistry::for_profile(config, profile)?,
            fanout: Fanout::from_config(config),
            cache: shared_search_cache(),
            cache_locks: shared_search_locks(),
        })
    }

    /// Reachability probes restricted to this router's profile members.
    pub async fn probes(&self) -> Vec<crate::types::ProviderHealth> {
        self.fanout.probes_selected(&self.registry.members()).await
    }

    pub async fn run(
        &self,
        provider_query: &str,
        relevance_query: &str,
        limit: usize,
        page: usize,
        domains: &[String],
        strict: bool,
    ) -> Result<SearchOutcome, ArgosError> {
        let cache_key = CacheKey {
            profile: self.registry.profile_id().to_string(),
            query: relevance_query.to_string(),
            limit,
            page,
            domains: domains.to_vec(),
        };
        // Single-flight: identical concurrent calls wait for one request
        // instead of all missing the cache and hammering the same providers.
        let request_lock = cache_lock(&self.cache_locks, &cache_key);
        let _request_guard = request_lock.lock().await;
        if let Some(mut cached) = cache_get(&self.cache, &cache_key) {
            cached.warnings.insert(
                0,
                "cache: reused a matching result within the 60s TTL".into(),
            );
            return Ok(cached);
        }

        let mut attempted = HashSet::new();
        let mut last_error: Option<ArgosError> = None;
        let mut warnings = Vec::new();
        // Stop cascading once two consecutive waves produced no usable
        // results at all: further providers share the same lexical gate, so
        // they cannot rescue a query that already failed it twice, and each
        // extra wave costs a full network round-trip (the main latency source).
        let mut consecutive_no_usable: u32 = 0;
        let mut stop = false;

        for _ in 0..self.registry.profile.max_total {
            if stop {
                break;
            }
            let selected = self.registry.select_remaining(&attempted, Instant::now());
            if selected.is_empty() {
                break;
            }
            attempted.extend(selected.iter().cloned());

            match self
                .fanout
                .run_selected(
                    &selected,
                    provider_query,
                    relevance_query,
                    limit,
                    page,
                    domains,
                    strict,
                )
                .await
            {
                Ok(mut outcome) => {
                    self.registry.record_outcome(&outcome);
                    outcome.warnings.splice(0..0, warnings);
                    cache_put(&self.cache, cache_key, &outcome);
                    return Ok(outcome);
                }
                Err(ArgosError::AllProvidersRateLimited { providers }) => {
                    self.registry.record_rate_limits(&providers);
                    for (provider, status, retry_after_secs) in &providers {
                        warnings.push(match retry_after_secs {
                            Some(seconds) => format!(
                                "{provider}: rate-limited in an earlier wave (HTTP {status}); retry after {seconds}s"
                            ),
                            None => format!(
                                "{provider}: rate-limited in an earlier wave (HTTP {status})"
                            ),
                        });
                    }
                    last_error = Some(ArgosError::AllProvidersRateLimited { providers });
                }
                Err(ArgosError::RateLimited {
                    engine,
                    status,
                    retry_after_secs,
                }) => {
                    self.registry
                        .record_rate_limits(&[(engine.clone(), status, retry_after_secs)]);
                    warnings.push(match retry_after_secs {
                        Some(seconds) => format!(
                            "{engine}: rate-limited before fallback (HTTP {status}); retry after {seconds}s"
                        ),
                        None => format!(
                            "{engine}: rate-limited before fallback (HTTP {status})"
                        ),
                    });
                    last_error = Some(ArgosError::RateLimited {
                        engine,
                        status,
                        retry_after_secs,
                    });
                }
                Err(error) => {
                    if matches!(error, ArgosError::NoUsableResults { .. }) {
                        consecutive_no_usable += 1;
                        if consecutive_no_usable >= 2 {
                            stop = true;
                        }
                    } else {
                        consecutive_no_usable = 0;
                    }
                    warnings.push(format!("fallback wave failed: {error}"));
                    last_error = Some(error);
                }
            }
        }

        Err(last_error.unwrap_or(ArgosError::NoEligibleProviders {
            providers: self.registry.members(),
        }))
    }
}

fn shared_states() -> SharedProviderStates {
    static STATES: OnceLock<SharedProviderStates> = OnceLock::new();
    STATES
        .get_or_init(|| Arc::new(Mutex::new(HashMap::new())))
        .clone()
}

fn shared_search_cache() -> SharedSearchCache {
    static CACHE: OnceLock<SharedSearchCache> = OnceLock::new();
    CACHE
        .get_or_init(|| Arc::new(Mutex::new(HashMap::new())))
        .clone()
}

fn shared_search_locks() -> SharedSearchLocks {
    static LOCKS: OnceLock<SharedSearchLocks> = OnceLock::new();
    LOCKS
        .get_or_init(|| Arc::new(Mutex::new(HashMap::new())))
        .clone()
}

fn cache_lock(locks: &SharedSearchLocks, key: &CacheKey) -> Arc<tokio::sync::Mutex<()>> {
    let mut locks = locks.lock().expect("search lock registry lock");
    locks
        .entry(key.clone())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

fn cache_get(cache: &SharedSearchCache, key: &CacheKey) -> Option<SearchOutcome> {
    let now = Instant::now();
    let mut cache = cache.lock().expect("search cache lock");
    let expired = cache
        .iter()
        .filter(|(_, entry)| entry.expires_at <= now)
        .map(|(key, _)| key.clone())
        .collect::<Vec<_>>();
    for key in expired {
        cache.remove(&key);
    }
    cache.get(key).map(|entry| entry.outcome.clone())
}

fn cache_ttl_for_profile(profile: &str) -> Duration {
    match profile {
        "news" => Duration::from_secs(30),
        "general" => Duration::from_secs(60),
        "knowledge" => Duration::from_secs(180),
        "academic" | "code" => Duration::from_secs(300),
        _ => SEARCH_CACHE_TTL,
    }
}

fn cache_put(cache: &SharedSearchCache, key: CacheKey, outcome: &SearchOutcome) {
    static SEQUENCE: AtomicU64 = AtomicU64::new(1);
    let ttl = cache_ttl_for_profile(&key.profile);
    let mut cache = cache.lock().expect("search cache lock");
    let now = Instant::now();
    cache.retain(|_, entry| entry.expires_at > now);
    while cache.len() >= SEARCH_CACHE_CAPACITY {
        let Some(oldest_key) = cache
            .iter()
            .min_by_key(|(_, entry)| entry.sequence)
            .map(|(key, _)| key.clone())
        else {
            break;
        };
        cache.remove(&oldest_key);
    }
    cache.insert(
        key,
        CacheEntry {
            outcome: outcome.clone(),
            expires_at: now + ttl,
            sequence: SEQUENCE.fetch_add(1, Ordering::Relaxed),
        },
    );
}

/// Profiles a caller may request, in documentation order. `profile` is a
/// required argument: there is no catch-all profile, because a grab-bag
/// profile always degrades to the most generic providers.
pub const PROFILE_IDS: &[&str] = &[
    "web",
    "academic",
    "code",
    "news",
    "knowledge",
    "data",
    "media",
    "local",
];

/// Related profiles tried, in order, when a profile yields no usable results.
///
/// Profiles stay disjoint and honest: a profile never silently pulls in
/// unrelated providers. Instead, when the requested family cannot answer
/// (no usable results, everything rate-limited, or no eligible provider), the
/// router hands the search to the next related family and returns its results
/// with a warning explaining the hand-off.
pub fn fallback_profiles(profile: &str) -> &'static [&'static str] {
    match profile {
        "web" => &["knowledge"],
        "knowledge" => &["web", "academic"],
        "academic" => &["knowledge", "web"],
        "code" => &["academic", "knowledge"],
        "news" => &["web", "knowledge"],
        "data" => &["knowledge"],
        "media" => &["knowledge"],
        "local" => &["knowledge"],
        _ => &[],
    }
}

/// Categories served by each profile.
fn profile_categories(profile: &str) -> Option<Vec<ProviderCategory>> {
    match profile {
        "web" => Some(vec![ProviderCategory::Web]),
        "academic" => Some(vec![ProviderCategory::Academic]),
        "code" => Some(vec![ProviderCategory::Code]),
        "news" => Some(vec![ProviderCategory::News]),
        "knowledge" => Some(vec![ProviderCategory::Knowledge]),
        "data" => Some(vec![ProviderCategory::Data]),
        "media" => Some(vec![ProviderCategory::Media]),
        "local" => Some(vec![ProviderCategory::Local]),
        _ => None,
    }
}

fn builtin_manifest(id: &str) -> Option<ProviderManifest> {
    let (kind, policy, cost, family, priority, categories) = match id {
        "duckduckgo" => (
            ProviderKind::Html,
            ProviderPolicy::HtmlBeta,
            CostClass::Free,
            "ddg_mixed",
            100,
            vec![ProviderCategory::Web],
        ),
        "bing" => (
            ProviderKind::Html,
            ProviderPolicy::HtmlBeta,
            CostClass::Free,
            "bing",
            85,
            vec![ProviderCategory::Web],
        ),
        "brave" => (
            ProviderKind::Html,
            ProviderPolicy::HtmlBeta,
            CostClass::Free,
            "brave",
            95,
            vec![ProviderCategory::Web],
        ),
        "brave_api" => (
            ProviderKind::Api,
            ProviderPolicy::UserKey,
            CostClass::FreeTier,
            "brave_api",
            110,
            vec![ProviderCategory::Web],
        ),
        // Public bibliographic APIs. Distinct index families on purpose: RRF
        // only rewards agreement when the agreeing sources are independent.
        "openalex" => (
            ProviderKind::Api,
            ProviderPolicy::PublicApi,
            CostClass::Free,
            "openalex",
            90,
            vec![ProviderCategory::Academic],
        ),
        "crossref" => (
            ProviderKind::Api,
            ProviderPolicy::PublicApi,
            CostClass::Free,
            "crossref",
            80,
            vec![ProviderCategory::Academic],
        ),
        "arxiv" => (
            ProviderKind::Api,
            ProviderPolicy::PublicApi,
            CostClass::Free,
            "arxiv",
            75,
            vec![ProviderCategory::Academic],
        ),
        // Academic wave 2. Priorities sit below OpenAlex/Crossref because these
        // are narrower or, in Semantic Scholar's case, throttled anonymously.
        "europe_pmc" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "europe_pmc",
            70,
            vec![ProviderCategory::Academic],
        ),
        "doaj" => (
            ProviderKind::Api,
            ProviderPolicy::PublicApi,
            CostClass::Free,
            "doaj",
            65,
            vec![ProviderCategory::Academic],
        ),
        "pubmed" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "pubmed",
            64,
            vec![ProviderCategory::Academic],
        ),
        "semantic_scholar" => (
            ProviderKind::Api,
            ProviderPolicy::PublicApi,
            CostClass::Free,
            "semantic_scholar",
            60,
            vec![ProviderCategory::Academic],
        ),
        // Code family. GitHub leads because its anonymous quota (60/h) is the
        // scarcest resource in the registry: spend it on the first wave.
        "github" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "github",
            95,
            vec![ProviderCategory::Code],
        ),
        "crates" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "crates_io",
            85,
            vec![ProviderCategory::Code],
        ),
        "npm" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "npm",
            80,
            vec![ProviderCategory::Code],
        ),
        "packagist" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "packagist",
            70,
            vec![ProviderCategory::Code],
        ),
        "wikimedia" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "wikimedia",
            80,
            vec![ProviderCategory::Knowledge],
        ),
        "gdelt" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "gdelt",
            70,
            vec![ProviderCategory::News],
        ),
        "dblp" => (
            ProviderKind::Api,
            ProviderPolicy::PublicApi,
            CostClass::Free,
            "dblp",
            78,
            vec![ProviderCategory::Academic],
        ),
        "base" => (
            ProviderKind::Api,
            ProviderPolicy::PublicApi,
            CostClass::Free,
            "base",
            72,
            vec![ProviderCategory::Academic],
        ),
        "openaire" => (
            ProviderKind::Api,
            ProviderPolicy::PublicApi,
            CostClass::Free,
            "openaire",
            70,
            vec![ProviderCategory::Academic],
        ),
        "orcid" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "orcid",
            68,
            vec![ProviderCategory::Academic],
        ),
        "zenodo" => (
            ProviderKind::Api,
            ProviderPolicy::PublicApi,
            CostClass::Free,
            "zenodo",
            66,
            vec![ProviderCategory::Academic],
        ),
        "maven" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "maven",
            82,
            vec![ProviderCategory::Code],
        ),
        "nuget" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "nuget",
            80,
            vec![ProviderCategory::Code],
        ),
        "rubygems" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "rubygems",
            78,
            vec![ProviderCategory::Code],
        ),
        "hex" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "hex",
            76,
            vec![ProviderCategory::Code],
        ),
        "stackoverflow" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "stackoverflow",
            74,
            vec![ProviderCategory::Code],
        ),
        "tavily" => (
            ProviderKind::Api,
            ProviderPolicy::UserKey,
            CostClass::FreeTier,
            "tavily",
            108,
            vec![ProviderCategory::Web],
        ),
        "wikidata" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "wikidata",
            85,
            vec![ProviderCategory::Knowledge],
        ),
        "openlibrary" => (
            ProviderKind::Api,
            ProviderPolicy::PublicApi,
            CostClass::Free,
            "openlibrary",
            80,
            vec![ProviderCategory::Knowledge],
        ),
        "hackernews" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "hackernews",
            85,
            vec![ProviderCategory::News],
        ),
        "lobsters" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "lobsters",
            80,
            vec![ProviderCategory::News],
        ),
        "devto" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "devto",
            75,
            vec![ProviderCategory::News],
        ),
        "reddit" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "reddit",
            70,
            vec![ProviderCategory::News],
        ),
        "internetarchive" => (
            ProviderKind::Api,
            ProviderPolicy::PublicApi,
            CostClass::Free,
            "internetarchive",
            72,
            vec![ProviderCategory::Knowledge],
        ),
        "gutendex" => (
            ProviderKind::Api,
            ProviderPolicy::PublicApi,
            CostClass::Free,
            "gutendex",
            70,
            vec![ProviderCategory::Knowledge],
        ),
        "nominatim" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "nominatim",
            68,
            vec![ProviderCategory::Local],
        ),
        "restcountries" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "restcountries",
            66,
            vec![ProviderCategory::Data],
        ),
        "musicbrainz" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "musicbrainz",
            64,
            vec![ProviderCategory::Media],
        ),
        "openfoodfacts" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "openfoodfacts",
            62,
            vec![ProviderCategory::Data],
        ),
        "coingecko" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "coingecko",
            60,
            vec![ProviderCategory::Data],
        ),
        "metacpan" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "metacpan",
            78,
            vec![ProviderCategory::Code],
        ),
        "aur" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "aur",
            76,
            vec![ProviderCategory::Code],
        ),
        "dockerhub" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "dockerhub",
            74,
            vec![ProviderCategory::Code],
        ),
        "homebrew" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "homebrew",
            72,
            vec![ProviderCategory::Code],
        ),
        "wordpress" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "wordpress",
            70,
            vec![ProviderCategory::Code],
        ),
        "biorxiv" => (
            ProviderKind::Api,
            ProviderPolicy::PublicApi,
            CostClass::Free,
            "biorxiv",
            74,
            vec![ProviderCategory::Academic],
        ),
        "figshare" => (
            ProviderKind::Api,
            ProviderPolicy::PublicApi,
            CostClass::Free,
            "figshare",
            72,
            vec![ProviderCategory::Academic],
        ),
        "datacite" => (
            ProviderKind::Api,
            ProviderPolicy::PublicApi,
            CostClass::Free,
            "datacite",
            70,
            vec![ProviderCategory::Academic],
        ),
        "osf" => (
            ProviderKind::Api,
            ProviderPolicy::PublicApi,
            CostClass::Free,
            "osf",
            68,
            vec![ProviderCategory::Academic],
        ),
        "hal" => (
            ProviderKind::Api,
            ProviderPolicy::PublicApi,
            CostClass::Free,
            "hal",
            66,
            vec![ProviderCategory::Academic],
        ),
        "clinicaltrials" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "clinicaltrials",
            64,
            vec![ProviderCategory::Academic],
        ),
        "worldbank" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "worldbank",
            60,
            vec![ProviderCategory::Data],
        ),
        "plos" => (
            ProviderKind::Api,
            ProviderPolicy::PublicApi,
            CostClass::Free,
            "plos",
            62,
            vec![ProviderCategory::Academic],
        ),
        "frankfurter" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "frankfurter",
            60,
            vec![ProviderCategory::Data],
        ),
        "openmeteo" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "openmeteo",
            58,
            vec![ProviderCategory::Data],
        ),
        "usgs" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "usgs",
            56,
            vec![ProviderCategory::Data],
        ),
        "itunes" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "itunes",
            70,
            vec![ProviderCategory::Media],
        ),
        "dbpedia" => (
            ProviderKind::Api,
            ProviderPolicy::PublicApi,
            CostClass::Free,
            "dbpedia",
            68,
            vec![ProviderCategory::Knowledge],
        ),
        "wikisource" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "wikisource",
            64,
            vec![ProviderCategory::Knowledge],
        ),
        "wikimediacommons" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "wikimediacommons",
            62,
            vec![ProviderCategory::Knowledge],
        ),
        "hashnode" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "hashnode",
            60,
            vec![ProviderCategory::Knowledge],
        ),
        "conda" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "conda",
            70,
            vec![ProviderCategory::Code],
        ),
        "repology" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "repology",
            68,
            vec![ProviderCategory::Code],
        ),
        "serverfault" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "serverfault",
            72,
            vec![ProviderCategory::Code],
        ),
        "superuser" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "superuser",
            70,
            vec![ProviderCategory::Code],
        ),
        "askubuntu" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "askubuntu",
            68,
            vec![ProviderCategory::Code],
        ),
        "mathoverflow" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "mathoverflow",
            66,
            vec![ProviderCategory::Academic],
        ),
        "physics" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "physics",
            64,
            vec![ProviderCategory::Academic],
        ),
        "mastodon" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "mastodon",
            68,
            vec![ProviderCategory::News],
        ),
        "bluesky" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "bluesky",
            66,
            vec![ProviderCategory::News],
        ),
        "lemmy" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "lemmy",
            64,
            vec![ProviderCategory::News],
        ),
        "freedictionary" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "freedictionary",
            72,
            vec![ProviderCategory::Knowledge],
        ),
        "wiktionary" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "wiktionary",
            70,
            vec![ProviderCategory::Knowledge],
        ),
        "datamuse" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "datamuse",
            68,
            vec![ProviderCategory::Knowledge],
        ),
        "opentrivia" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "opentrivia",
            66,
            vec![ProviderCategory::Knowledge],
        ),
        "zippopotam" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "zippopotam",
            64,
            vec![ProviderCategory::Local],
        ),
        "wiby" => (
            ProviderKind::Html,
            ProviderPolicy::HtmlBeta,
            CostClass::Free,
            "wiby",
            58,
            vec![ProviderCategory::Web],
        ),
        "mwmbl" => (
            ProviderKind::Api,
            ProviderPolicy::PublicApi,
            CostClass::Free,
            "mwmbl",
            56,
            vec![ProviderCategory::Web],
        ),
        "marginalia" => (
            ProviderKind::Api,
            ProviderPolicy::PublicApi,
            CostClass::Free,
            "marginalia",
            54,
            vec![ProviderCategory::Web],
        ),
        "hnalgolia" => (
            ProviderKind::Api,
            ProviderPolicy::PublicApi,
            CostClass::Free,
            "hnalgolia",
            62,
            vec![ProviderCategory::News],
        ),
        "wikipedia" => (
            ProviderKind::Api,
            ProviderPolicy::PublicApi,
            CostClass::Free,
            "wikipedia",
            75,
            vec![ProviderCategory::Knowledge],
        ),
        "inspirehep" => (
            ProviderKind::Api,
            ProviderPolicy::PublicApi,
            CostClass::Free,
            "inspirehep",
            72,
            vec![ProviderCategory::Academic],
        ),
        "openreview" => (
            ProviderKind::Api,
            ProviderPolicy::PublicApi,
            CostClass::Free,
            "openreview",
            70,
            vec![ProviderCategory::Academic],
        ),
        "core" => (
            ProviderKind::Api,
            ProviderPolicy::PublicApi,
            CostClass::Free,
            "core",
            68,
            vec![ProviderCategory::Academic],
        ),
        "pmc" => (
            ProviderKind::Api,
            ProviderPolicy::PublicApi,
            CostClass::Free,
            "pmc",
            66,
            vec![ProviderCategory::Academic],
        ),
        "gopkg" => (
            ProviderKind::Api,
            ProviderPolicy::PublicApi,
            CostClass::Free,
            "gopkg",
            74,
            vec![ProviderCategory::Code],
        ),
        "clojars" => (
            ProviderKind::Api,
            ProviderPolicy::PublicApi,
            CostClass::Free,
            "clojars",
            72,
            vec![ProviderCategory::Code],
        ),
        "cran" => (
            ProviderKind::Api,
            ProviderPolicy::PublicApi,
            CostClass::Free,
            "cran",
            70,
            vec![ProviderCategory::Code],
        ),
        "archlinux" => (
            ProviderKind::Api,
            ProviderPolicy::PublicApi,
            CostClass::Free,
            "archlinux",
            68,
            vec![ProviderCategory::Code],
        ),
        "spice" => (
            ProviderKind::Api,
            ProviderPolicy::PublicApi,
            CostClass::Free,
            "spice",
            66,
            vec![ProviderCategory::Code],
        ),
        "googlenews" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "googlenews",
            62,
            vec![ProviderCategory::News],
        ),
        "bbc" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "bbc",
            60,
            vec![ProviderCategory::News],
        ),
        "guardian" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "guardian",
            58,
            vec![ProviderCategory::News],
        ),
        "nyt" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "nyt",
            56,
            vec![ProviderCategory::News],
        ),
        "slashdot" => (
            ProviderKind::Api,
            ProviderPolicy::Vertical,
            CostClass::Free,
            "slashdot",
            54,
            vec![ProviderCategory::News],
        ),
        _ => return None,
    };
    Some(ProviderManifest {
        id: id.into(),
        kind,
        auth: AuthKind::None,
        auth_env: None,
        policy,
        cost,
        index_family: family.into(),
        categories,
        priority,
        supports_domains: true,
        supports_freshness: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> SharedProviderStates {
        Arc::new(Mutex::new(HashMap::new()))
    }

    #[test]
    fn registry_registers_only_implemented_configured_providers() {
        let config = Config {
            providers: vec!["duckduckgo".into(), "not-implemented".into(), "bing".into()],
            metasearch_initial: 2,
            ..Config::default()
        };
        let registry = ProviderRegistry::from_config_with_state(&config, state());
        assert_eq!(registry.members(), vec!["duckduckgo", "bing"]);
        assert_eq!(registry.select(Instant::now()).len(), 2);
    }

    #[test]
    fn profiles_are_disjoint_and_web_is_clean() {
        let config = Config::default();
        let web =
            ProviderRegistry::for_profile_with_state(&config, state(), "web").expect("web profile");
        let academic = ProviderRegistry::for_profile_with_state(&config, state(), "academic")
            .expect("academic profile");
        let code = ProviderRegistry::for_profile_with_state(&config, state(), "code")
            .expect("code profile");
        let news = ProviderRegistry::for_profile_with_state(&config, state(), "news")
            .expect("news profile");
        let knowledge = ProviderRegistry::for_profile_with_state(&config, state(), "knowledge")
            .expect("knowledge profile");
        let data = ProviderRegistry::for_profile_with_state(&config, state(), "data")
            .expect("data profile");
        let media = ProviderRegistry::for_profile_with_state(&config, state(), "media")
            .expect("media profile");
        let local = ProviderRegistry::for_profile_with_state(&config, state(), "local")
            .expect("local profile");

        // `web` is the open-web profile and must contain ONLY web engines,
        // never the encyclopedic/data grab-bag that `general` used to hide.
        assert_eq!(
            web.members(),
            vec!["duckduckgo", "brave", "bing", "wiby", "mwmbl", "marginalia"]
        );

        // Representative members of each specialized profile.
        for member in ["openalex", "crossref", "arxiv", "pubmed"] {
            assert!(
                academic.members().contains(&member.to_string()),
                "{member} in academic"
            );
        }
        for member in ["github", "crates", "npm", "maven"] {
            assert!(
                code.members().contains(&member.to_string()),
                "{member} in code"
            );
        }
        for member in ["hackernews", "gdelt", "reddit"] {
            assert!(
                news.members().contains(&member.to_string()),
                "{member} in news"
            );
        }
        for member in ["wikipedia", "wikidata", "wikimedia", "dbpedia"] {
            assert!(
                knowledge.members().contains(&member.to_string()),
                "{member} in knowledge"
            );
        }
        assert!(data.members().contains(&"openmeteo".to_string()));
        assert!(media.members().contains(&"musicbrainz".to_string()));
        assert!(local.members().contains(&"nominatim".to_string()));

        // Every provider belongs to at most one profile: families never leak.
        let profiles: Vec<Vec<String>> = vec![
            web.members(),
            academic.members(),
            code.members(),
            news.members(),
            knowledge.members(),
            data.members(),
            media.members(),
            local.members(),
        ];
        let mut seen = std::collections::HashSet::new();
        for members in &profiles {
            for id in members {
                assert!(
                    seen.insert(id.clone()),
                    "{id} must not appear in two profiles"
                );
            }
        }
    }

    #[test]
    fn web_profile_excludes_lookup_and_encyclopedia_providers() {
        let config = Config::default();
        let web =
            ProviderRegistry::for_profile_with_state(&config, state(), "web").expect("web profile");
        for generic in [
            "itunes",
            "nominatim",
            "wikidata",
            "wikipedia",
            "openfoodfacts",
        ] {
            assert!(
                !web.members().contains(&generic.to_string()),
                "{generic} must not pollute the web profile"
            );
        }
    }

    #[test]
    fn unknown_profile_is_rejected_before_any_network_access() {
        let error = ProviderRegistry::for_profile(&Config::default(), "nope")
            .err()
            .expect("unknown profile must fail");
        assert!(error.to_string().contains("academic"));
        assert!(error.to_string().contains("code"));
    }

    #[test]
    fn empty_profile_falls_back_to_the_configured_set() {
        let config = Config {
            providers: vec!["bing".into()],
            ..Config::default()
        };
        // `bing` is Web-only, so `academic` has no category members.
        let academic = ProviderRegistry::for_profile_with_state(&config, state(), "academic")
            .expect("academic profile");
        assert_eq!(academic.members(), vec!["bing"]);
    }

    #[test]
    fn server_retry_after_replaces_the_conservative_cooldown() {
        let mut provider = ProviderState::new();
        let now = Instant::now();
        provider.record_rate_limited_at(now, 429, Some(11));
        assert_eq!(provider.cooldown_until, Some(now + Duration::from_secs(11)));
    }

    #[test]
    fn missing_retry_after_falls_back_to_the_local_default() {
        let mut provider = ProviderState::new();
        let now = Instant::now();
        provider.record_rate_limited_at(now, 429, None);
        assert_eq!(provider.cooldown_until, Some(now + RATE_LIMIT_COOLDOWN));
    }

    #[test]
    fn search_cache_round_trips_a_successful_outcome() {
        let cache: SharedSearchCache = Arc::new(Mutex::new(HashMap::new()));
        let key = CacheKey {
            profile: "web".into(),
            query: "rust async runtime".into(),
            limit: 5,
            page: 1,
            domains: Vec::new(),
        };
        let outcome = SearchOutcome {
            results: Vec::new(),
            providers: Vec::new(),
            warnings: Vec::new(),
        };
        cache_put(&cache, key.clone(), &outcome);
        assert!(cache_get(&cache, &key).is_some());
        // A different profile must never reuse the web entry.
        assert!(
            cache_get(
                &cache,
                &CacheKey {
                    profile: "academic".into(),
                    ..key
                }
            )
            .is_none()
        );
    }

    #[test]
    fn expired_cache_entries_are_dropped_on_read() {
        let cache: SharedSearchCache = Arc::new(Mutex::new(HashMap::new()));
        let key = CacheKey {
            profile: "web".into(),
            query: "stale".into(),
            limit: 5,
            page: 1,
            domains: Vec::new(),
        };
        let outcome = SearchOutcome {
            results: Vec::new(),
            providers: Vec::new(),
            warnings: Vec::new(),
        };
        cache_put(&cache, key.clone(), &outcome);
        cache
            .lock()
            .expect("cache lock")
            .get_mut(&key)
            .expect("entry")
            .expires_at = Instant::now();
        assert!(cache_get(&cache, &key).is_none());
        assert!(
            cache.lock().expect("cache lock").get(&key).is_none(),
            "expired entry must be evicted, not merely hidden"
        );
    }

    #[test]
    fn rate_limited_provider_is_skipped_until_cooldown() {
        let config = Config {
            metasearch_initial: 3,
            ..Config::default()
        };
        let states = state();
        let registry = ProviderRegistry::from_config_with_state(&config, states.clone());
        let now = Instant::now();
        registry.record_rate_limits(&[("brave".into(), 429, None)]);
        let selected = registry.select(now);
        assert!(!selected.contains(&"brave".to_string()));
        assert_eq!(selected.len(), 3);
        assert_eq!(
            states
                .lock()
                .expect("state lock")
                .get("brave")
                .expect("brave state")
                .status,
            ProviderRuntimeStatus::Cooldown
        );
    }

    #[test]
    fn all_cooldown_produces_no_eligible_selection() {
        let config = Config {
            providers: vec!["bing".into()],
            ..Config::default()
        };
        let states = state();
        let registry = ProviderRegistry::from_config_with_state(&config, states.clone());
        registry.record_rate_limits(&[("bing".into(), 429, None)]);
        assert!(registry.select(Instant::now()).is_empty());
    }

    #[test]
    fn unreachable_provider_recovers_after_backoff() {
        let mut state = ProviderState::new();
        let now = Instant::now();
        state.record_unreachable_at(now);
        assert!(!state.available_at(now));
        assert!(state.available_at(now + COOLDOWN_BASE + Duration::from_secs(1)));
    }
}
