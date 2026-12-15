//! CORE adapter (`academic` profile). Open access papers, keyless v3.

use flojo_mcp::async_trait::async_trait;
use flojo_mcp::serde::Deserialize;

use crate::config::Config;
use crate::error::ArgosError;
use crate::providers::{SearchProvider, api_client, build_result, map_api_status, retry_after_of};

const ENGINE: &str = "core";
const ENDPOINT: &str = "https://api.core.ac.uk/v3/search/works";

#[derive(Deserialize, Debug, Default)]
struct RawResponse {
    #[serde(default)]
    results: Vec<RawItem>,
}
#[derive(Deserialize, Debug, Default)]
struct RawItem {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    abstract_: Option<String>,
    #[serde(default, rename = "abstract")]
    abstract_alt: Option<String>,
    #[serde(default)]
    authors: Vec<RawAuthor>,
    #[serde(default)]
    doi: Option<String>,
    #[serde(default, rename = "publishedDate")]
    published_date: Option<String>,
    #[serde(default, rename = "downloadUrl")]
    download_url: Option<String>,
    #[serde(default, rename = "citationCount")]
    citation_count: Option<i64>,
}
#[derive(Deserialize, Debug, Default)]
struct RawAuthor {
    #[serde(default)]
    name: Option<String>,
}

pub fn parse_results(payload: &str) -> Result<Vec<super::SearchResult>, ArgosError> {
    let parsed: RawResponse = flojo_mcp::serde_json::from_str(payload)
        .map_err(|ex| ArgosError::Decode(ex.to_string()))?;
    Ok(parsed
        .results
        .into_iter()
        .filter_map(|it| {
            let title = it
                .title
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())?;
            let url = it
                .download_url
                .clone()
                .or_else(|| it.doi.as_ref().map(|d| format!("https://doi.org/{d}")))
                .unwrap_or_else(|| "https://core.ac.uk".to_string());
            let abs = it
                .abstract_
                .clone()
                .or(it.abstract_alt.clone())
                .unwrap_or_default();
            let mut snippet = String::new();
            let authors: Vec<String> = it
                .authors
                .iter()
                .filter_map(|a| a.name.clone())
                .take(3)
                .collect();
            if !authors.is_empty() {
                snippet.push_str(&format!("By {}. ", authors.join(", ")));
            }
            if let Some(d) = &it.published_date {
                snippet.push_str(&format!("{d}. "));
            }
            if let Some(c) = it.citation_count {
                snippet.push_str(&format!("{c} citations. "));
            }
            if !abs.is_empty() {
                snippet.push_str(&abs);
                snippet.push_str(". ");
            }
            Some(build_result(ENGINE, &url, title, &snippet))
        })
        .collect())
}

pub struct CoreProvider {
    config: Config,
}
impl CoreProvider {
    pub fn new(config: Config) -> Self {
        Self { config }
    }
}

#[async_trait]
impl SearchProvider for CoreProvider {
    async fn search(
        &self,
        query: &str,
        limit: usize,
        page: usize,
    ) -> Result<Vec<super::SearchResult>, ArgosError> {
        let per_page = limit.clamp(1, 50);
        let response = api_client()
            .get(ENDPOINT)
            .query(&[
                ("q", query.to_string()),
                ("limit", per_page.to_string()),
                ("offset", ((page.saturating_sub(1)) * per_page).to_string()),
            ])
            .timeout(self.config.request_timeout)
            .send()
            .await
            .map_err(|ex| ArgosError::Unreachable {
                origin: ENGINE.into(),
                cause: ex.to_string(),
            })?;
        let status = response.status();
        if !status.is_success() {
            let code = status.as_u16();
            return Err(map_api_status(ENGINE, code, retry_after_of(&response)));
        }
        let payload = response
            .text()
            .await
            .map_err(|ex| ArgosError::Unreachable {
                origin: ENGINE.into(),
                cause: ex.to_string(),
            })?;
        let mut results = parse_results(&payload)?;
        results.truncate(limit);
        Ok(results)
    }
    async fn health(&self) -> bool {
        api_client()
            .get(ENDPOINT)
            .query(&[("q", "rust"), ("limit", "1")])
            .timeout(self.config.ping_timeout)
            .send()
            .await
            .map(|r| r.status().is_success())
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const FIXTURE: &str = r#"{"results":[{"title":"Rust paper","abstract":"About rust","authors":[{"name":"Alice"}],"doi":"10.1/x","publishedDate":"2024","citationCount":3}]}"#;
    #[test]
    fn parses() {
        let r = parse_results(FIXTURE).unwrap();
        assert_eq!(r.len(), 1);
        assert!(r[0].snippet.contains("3 citations"));
    }
    #[test]
    fn rejects() {
        assert!(parse_results("nope").is_err());
    }
}
