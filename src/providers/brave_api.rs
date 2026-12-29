use flojo_mcp::async_trait::async_trait;
use flojo_mcp::serde::Deserialize;

use crate::config::Config;
use crate::error::ArgosError;
use crate::providers::{SearchProvider, api_client, build_result, map_api_status, retry_after_of};

const ENGINE: &str = "brave_api";
const ENDPOINT: &str = "https://api.search.brave.com/res/v1/web/search";

#[derive(Deserialize, Debug, Default)]
struct RawResponse {
    #[serde(default)]
    web: RawWeb,
}

#[derive(Deserialize, Debug, Default)]
struct RawWeb {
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
    description: Option<String>,
    #[serde(default)]
    age: Option<String>,
}

pub fn parse_results(payload: &str) -> Result<Vec<super::SearchResult>, ArgosError> {
    let parsed: RawResponse = flojo_mcp::serde_json::from_str(payload)
        .map_err(|ex| ArgosError::Decode(ex.to_string()))?;
    Ok(parsed
        .web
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
            if let Some(age) = item.age.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                snippet.push_str(age);
                snippet.push_str(". ");
            }
            if let Some(desc) = item
                .description
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                snippet.push_str(desc);
            }
            Some(build_result(ENGINE, url, title, &snippet))
        })
        .collect())
}

pub struct BraveApiProvider {
    config: Config,
}

impl BraveApiProvider {
    pub fn new(config: Config) -> Self {
        Self { config }
    }
}

#[async_trait]
impl SearchProvider for BraveApiProvider {
    async fn search(
        &self,
        query: &str,
        limit: usize,
        page: usize,
    ) -> Result<Vec<super::SearchResult>, ArgosError> {
        let Some(key) = &self.config.brave_api_key else {
            return Err(ArgosError::Unreachable {
                origin: ENGINE.into(),
                cause: "ARGOS_BRAVE_API_KEY not set".into(),
            });
        };
        let count = limit.clamp(1, 20);
        let offset = (page.saturating_sub(1) * count) as u32;
        let response = api_client()
            .get(ENDPOINT)
            .header("X-Subscription-Token", key)
            .header("Accept", "application/json")
            .query(&[
                ("q", query.to_string()),
                ("count", count.to_string()),
                ("offset", offset.to_string()),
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
        let Some(key) = &self.config.brave_api_key else {
            return false;
        };
        match api_client()
            .get(ENDPOINT)
            .header("X-Subscription-Token", key)
            .header("Accept", "application/json")
            .query(&[("q", "test"), ("count", "1")])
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
    fn parse_results_extracts_web_results() {
        let payload = r#"{
            "web": {
                "results": [
                    {"title": "Vulkan Guide", "url": "https://vkguide.dev", "description": "Learn Vulkan.", "age": "2 days ago"},
                    {"title": "No url"}
                ]
            }
        }"#;
        let results = parse_results(payload).expect("parse");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].title, "Vulkan Guide");
        assert_eq!(results[0].source, "vkguide.dev");
        assert!(results[0].snippet.contains("2 days ago"));
        assert_eq!(results[0].engine.as_deref(), Some("brave_api"));
    }

    #[test]
    fn parse_results_rejects_bad_payload() {
        assert!(parse_results("nope").is_err());
    }
}
