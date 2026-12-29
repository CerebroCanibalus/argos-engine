use flojo_mcp::async_trait::async_trait;
use flojo_mcp::serde::Deserialize;

use crate::config::Config;
use crate::error::ArgosError;
use crate::providers::{SearchProvider, api_client, build_result, map_api_status, retry_after_of};

const ENGINE: &str = "tavily";
const ENDPOINT: &str = "https://api.tavily.com/search";

#[derive(Deserialize, Debug, Default)]
struct RawResponse {
    #[serde(default)]
    results: Vec<RawResult>,
}

#[derive(Deserialize, Debug, Default)]
struct RawResult {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    published_date: Option<String>,
}

pub fn parse_results(payload: &str) -> Result<Vec<super::SearchResult>, ArgosError> {
    let parsed: RawResponse = flojo_mcp::serde_json::from_str(payload)
        .map_err(|ex| ArgosError::Decode(ex.to_string()))?;
    Ok(parsed
        .results
        .into_iter()
        .filter_map(|item| {
            let url = item.url.as_deref()?.trim();
            if url.is_empty() || !url.starts_with("http") {
                return None;
            }
            let title = item.title.as_deref().unwrap_or_default().trim();
            if title.is_empty() {
                return None;
            }
            let mut snippet = String::new();
            if let Some(date) = item
                .published_date
                .as_deref()
                .map(str::trim)
                .filter(|d| !d.is_empty())
            {
                snippet.push_str(date);
                snippet.push_str(". ");
            }
            if let Some(content) = item
                .content
                .as_deref()
                .map(str::trim)
                .filter(|c| !c.is_empty())
            {
                snippet.push_str(content);
            }
            Some(build_result(ENGINE, url, title, &snippet))
        })
        .collect())
}

pub struct TavilyProvider {
    config: Config,
}

impl TavilyProvider {
    pub fn new(config: Config) -> Self {
        Self { config }
    }
}

#[async_trait]
impl SearchProvider for TavilyProvider {
    async fn search(
        &self,
        query: &str,
        limit: usize,
        page: usize,
    ) -> Result<Vec<super::SearchResult>, ArgosError> {
        let Some(key) = &self.config.tavily_api_key else {
            return Err(ArgosError::Unreachable {
                origin: ENGINE.into(),
                cause: "ARGOS_TAVILY_API_KEY not set".into(),
            });
        };
        if page > 1 {
            // Tavily search endpoint does not expose stable pagination.
            return Ok(Vec::new());
        }
        let body = flojo_mcp::serde_json::json!({
            "query": query,
            "max_results": limit.clamp(1, 20),
            "search_depth": "basic",
            "include_answer": false,
            "include_raw_content": false,
        });
        let response = api_client()
            .post(ENDPOINT)
            .bearer_auth(key)
            .json(&body)
            .timeout(self.config.request_timeout)
            .send()
            .await
            .map_err(|ex| ArgosError::Unreachable {
                origin: ENGINE.into(),
                cause: ex.to_string(),
            })?;
        let status = response.status();
        if !status.is_success() {
            return Err(map_api_status(
                ENGINE,
                status.as_u16(),
                retry_after_of(&response),
            ));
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
        let Some(key) = &self.config.tavily_api_key else {
            return false;
        };
        let body = flojo_mcp::serde_json::json!({
            "query": "test",
            "max_results": 1,
            "search_depth": "basic",
        });
        match api_client()
            .post(ENDPOINT)
            .bearer_auth(key)
            .json(&body)
            .timeout(self.config.ping_timeout)
            .send()
            .await
        {
            Ok(response) => {
                let code = response.status().as_u16();
                code != 401 && code != 403 && code != 404
            }
            Err(_) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_results_extracts_items() {
        let payload = r#"{
            "results": [
                {"title": "GPU Driven Rendering", "url": "https://example.com/gpu", "content": "Indirect draw...", "published_date": "2024-01-01"},
                {"title": "No url"},
                {"title": "", "url": "https://example.com/empty"}
            ]
        }"#;
        let results = parse_results(payload).expect("parse");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].title, "GPU Driven Rendering");
        assert_eq!(results[0].source, "example.com");
        assert!(results[0].snippet.contains("2024-01-01"));
        assert_eq!(results[0].engine.as_deref(), Some("tavily"));
    }

    #[test]
    fn parse_results_rejects_bad_payload() {
        assert!(parse_results("not json").is_err());
    }
}
