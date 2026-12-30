//! Centralized configuration (env-driven, testable).

use std::time::Duration;

/// Runtime configuration for Argos Engine.
#[derive(Debug, Clone)]
pub struct Config {
    /// Timeout for search requests.
    pub request_timeout: Duration,
    /// Timeout for health probes.
    pub ping_timeout: Duration,
    /// Enabled providers in fanout order (`ARGOS_PROVIDERS`, comma-separated).
    pub providers: Vec<String>,
    /// Optional contact address for public APIs' polite pools
    /// (`ARGOS_CONTACT_EMAIL`). Not a key: no account is created with it.
    pub contact_email: Option<String>,
    /// Optional token raising the GitHub Search quota from 60/h
    /// (`ARGOS_GITHUB_TOKEN`). Keyless works without it.
    pub github_token: Option<String>,
    /// Optional Semantic Scholar API key (`ARGOS_SEMANTIC_SCHOLAR_KEY`).
    /// Keyless works without it, but anonymous traffic is throttled hard.
    pub semantic_scholar_key: Option<String>,
    /// Optional Tavily Search API key (`ARGOS_TAVILY_API_KEY`).
    /// When set, the `tavily` provider is enabled automatically.
    pub tavily_api_key: Option<String>,
    /// Optional Brave Search API key (`ARGOS_BRAVE_API_KEY`).
    /// When set, the `brave_api` provider is enabled automatically.
    pub brave_api_key: Option<String>,
    /// Root directory for `download` (default: <Downloads>/argos-engine).
    pub download_dir: Option<std::path::PathBuf>,
    /// Maximum bytes a single `download` may fetch (default 100 MiB).
    pub download_max_bytes: u64,
    /// Maximum providers in the first metasearch wave.
    pub metasearch_initial: usize,
    /// Maximum providers considered across all fallback waves.
    pub metasearch_total: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            request_timeout: Duration::from_secs(10),
            ping_timeout: Duration::from_secs(2),
            contact_email: None,
            github_token: None,
            semantic_scholar_key: None,
            tavily_api_key: None,
            brave_api_key: None,
            download_dir: None,
            download_max_bytes: 100 * 1024 * 1024,
            // Every implemented adapter is enabled by default; the `profile`
            // decides which family actually spends quota, so a broad list does
            // not mean a broad fanout.
            providers: vec![
                "duckduckgo".into(),
                "bing".into(),
                "brave".into(),
                "openalex".into(),
                "crossref".into(),
                "arxiv".into(),
                "semantic_scholar".into(),
                "europe_pmc".into(),
                "doaj".into(),
                "pubmed".into(),
                "github".into(),
                "crates".into(),
                "npm".into(),
                "packagist".into(),
                "wikimedia".into(),
                "gdelt".into(),
                "dblp".into(),
                "base".into(),
                "openaire".into(),
                "orcid".into(),
                "zenodo".into(),
                "maven".into(),
                "nuget".into(),
                "rubygems".into(),
                "hex".into(),
                "stackoverflow".into(),
                "wikidata".into(),
                "openlibrary".into(),
                "hackernews".into(),
                "lobsters".into(),
                "devto".into(),
                "reddit".into(),
                "internetarchive".into(),
                "gutendex".into(),
                "nominatim".into(),
                "restcountries".into(),
                "musicbrainz".into(),
                "openfoodfacts".into(),
                "coingecko".into(),
                "metacpan".into(),
                "aur".into(),
                "dockerhub".into(),
                "homebrew".into(),
                "wordpress".into(),
                "biorxiv".into(),
                "figshare".into(),
                "datacite".into(),
                "osf".into(),
                "hal".into(),
                "clinicaltrials".into(),
                "worldbank".into(),
                "plos".into(),
                "frankfurter".into(),
                "openmeteo".into(),
                "usgs".into(),
                "itunes".into(),
                "dbpedia".into(),
                "wikisource".into(),
                "wikimediacommons".into(),
                "hashnode".into(),
                "conda".into(),
                "repology".into(),
                "serverfault".into(),
                "superuser".into(),
                "askubuntu".into(),
                "mathoverflow".into(),
                "physics".into(),
                "mastodon".into(),
                "bluesky".into(),
                "lemmy".into(),
                "freedictionary".into(),
                "googlenews".into(),
                "bbc".into(),
                "guardian".into(),
                "nyt".into(),
                "slashdot".into(),
                "gopkg".into(),
                "clojars".into(),
                "cran".into(),
                "archlinux".into(),
                "spice".into(),
                "inspirehep".into(),
                "openreview".into(),
                "core".into(),
                "pmc".into(),
                "wiby".into(),
                "mwmbl".into(),
                "marginalia".into(),
                "hnalgolia".into(),
                "wikipedia".into(),
                "wiktionary".into(),
                "datamuse".into(),
                "opentrivia".into(),
                "zippopotam".into(),
            ],
            // Two providers in the first wave keeps noisy/low-value HTML
            // engines out of the common path; fallback then escalates to five.
            metasearch_initial: 3,
            metasearch_total: 3,
        }
    }
}

/// Accept an optional credential only if it looks like one.
///
/// An empty or whitespace-only variable must not become an empty header value,
/// which several upstreams treat as a malformed request.
fn parse_secret(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn parse_count(name: &str, default: usize, min: usize, max: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .map_or(default, |value| value.clamp(min, max))
}

/// Accept a contact address only if it plausibly is one.
///
/// A broken `mailto` would be forwarded upstream as a polite-pool parameter, so
/// junk is ignored instead of shipped.
fn parse_contact_email(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (trimmed.contains('@') && trimmed.contains('.')).then(|| trimmed.to_string())
}

fn parse_providers(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|part| part.trim().to_ascii_lowercase())
        .filter(|part| !part.is_empty())
        .collect()
}

impl Config {
    /// Load configuration, applying environment overrides.
    pub fn from_env() -> Self {
        let mut config = Self::default();
        if let Ok(raw) = std::env::var("ARGOS_PROVIDERS") {
            let providers = parse_providers(&raw);
            if !providers.is_empty() {
                config.providers = providers;
            }
        }
        if let Ok(raw) = std::env::var("ARGOS_CONTACT_EMAIL") {
            config.contact_email = parse_contact_email(&raw);
        }
        if let Ok(raw) = std::env::var("ARGOS_GITHUB_TOKEN") {
            config.github_token = parse_secret(&raw);
        }
        if let Ok(raw) = std::env::var("ARGOS_SEMANTIC_SCHOLAR_KEY") {
            config.semantic_scholar_key = parse_secret(&raw);
        }
        if let Ok(raw) = std::env::var("ARGOS_TAVILY_API_KEY") {
            config.tavily_api_key = parse_secret(&raw);
            if config.tavily_api_key.is_some() && !config.providers.iter().any(|p| p == "tavily") {
                config.providers.push("tavily".into());
            }
        }
        if let Ok(raw) = std::env::var("ARGOS_BRAVE_API_KEY") {
            config.brave_api_key = parse_secret(&raw);
            if config.brave_api_key.is_some() && !config.providers.iter().any(|p| p == "brave_api")
            {
                config.providers.push("brave_api".into());
            }
        }
        if let Ok(raw) = std::env::var("ARGOS_DOWNLOAD_DIR") {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                config.download_dir = Some(std::path::PathBuf::from(trimmed));
            }
        }
        if let Ok(raw) = std::env::var("ARGOS_DOWNLOAD_MAX_BYTES")
            && let Ok(bytes) = raw.trim().parse::<u64>()
        {
            config.download_max_bytes = bytes.clamp(1024, 4 * 1024 * 1024 * 1024);
        }
        let initial = parse_count("ARGOS_META_INITIAL", config.metasearch_initial, 1, 10);
        let total = parse_count("ARGOS_META_TOTAL", config.metasearch_total, initial, 30);
        config.metasearch_initial = initial;
        config.metasearch_total = total;
        config
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_cover_every_implemented_adapter() {
        let config = Config::default();
        assert_eq!(config.request_timeout, Duration::from_secs(10));
        assert_eq!(config.ping_timeout, Duration::from_secs(2));
        assert_eq!(
            config.providers,
            vec![
                "duckduckgo",
                "bing",
                "brave",
                "openalex",
                "crossref",
                "arxiv",
                "semantic_scholar",
                "europe_pmc",
                "doaj",
                "pubmed",
                "github",
                "crates",
                "npm",
                "packagist",
                "wikimedia",
                "gdelt",
                "dblp",
                "base",
                "openaire",
                "orcid",
                "zenodo",
                "maven",
                "nuget",
                "rubygems",
                "hex",
                "stackoverflow",
                "wikidata",
                "openlibrary",
                "hackernews",
                "lobsters",
                "devto",
                "reddit",
                "internetarchive",
                "gutendex",
                "nominatim",
                "restcountries",
                "musicbrainz",
                "openfoodfacts",
                "coingecko",
                "metacpan",
                "aur",
                "dockerhub",
                "homebrew",
                "wordpress",
                "biorxiv",
                "figshare",
                "datacite",
                "osf",
                "hal",
                "clinicaltrials",
                "worldbank",
                "plos",
                "frankfurter",
                "openmeteo",
                "usgs",
                "itunes",
                "dbpedia",
                "wikisource",
                "wikimediacommons",
                "hashnode",
                "conda",
                "repology",
                "serverfault",
                "superuser",
                "askubuntu",
                "mathoverflow",
                "physics",
                "mastodon",
                "bluesky",
                "lemmy",
                "freedictionary",
                "googlenews",
                "bbc",
                "guardian",
                "nyt",
                "slashdot",
                "gopkg",
                "clojars",
                "cran",
                "archlinux",
                "spice",
                "inspirehep",
                "openreview",
                "core",
                "pmc",
                "wiby",
                "mwmbl",
                "marginalia",
                "hnalgolia",
                "wikipedia",
                "wiktionary",
                "datamuse",
                "opentrivia",
                "zippopotam",
            ]
        );
        assert_eq!(config.metasearch_initial, 3);
        assert_eq!(config.metasearch_total, 3);
    }

    #[test]
    fn contact_email_must_look_like_an_address() {
        // Guards the polite-pool parameter: garbage must never be sent upstream.
        assert!(parse_contact_email("not-an-email").is_none());
        assert!(parse_contact_email("   ").is_none());
        assert!(parse_contact_email("general@example.org").is_some());
        assert_eq!(
            parse_contact_email("  general@example.org  ").as_deref(),
            Some("general@example.org")
        );
        assert!(Config::default().contact_email.is_none());
    }

    #[test]
    fn secrets_reject_blank_values() {
        assert_eq!(
            parse_secret("  ghp_example  ").as_deref(),
            Some("ghp_example")
        );
        assert!(parse_secret("   ").is_none());
        assert!(parse_secret("").is_none());
        let config = Config::default();
        assert!(config.github_token.is_none());
        assert!(config.semantic_scholar_key.is_none());
    }

    #[test]
    fn provider_list_parsing_is_forgiving() {
        assert_eq!(
            parse_providers(" DuckDuckGo , BING ,,  "),
            vec!["duckduckgo", "bing"]
        );
        assert!(parse_providers(" , , ").is_empty());
    }
}
