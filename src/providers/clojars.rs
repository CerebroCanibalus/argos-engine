//! Clojars adapter (`code` profile). Clojure jars, keyless.

use flojo_mcp::async_trait::async_trait;
use flojo_mcp::serde::Deserialize;

use crate::config::Config;
use crate::error::ArgosError;
use crate::providers::{SearchProvider, api_client, build_result, map_api_status, retry_after_of};

const ENGINE: &str = "clojars";
const ENDPOINT: &str = "https://clojars.org/search";

#[derive(Deserialize, Debug, Default)]
struct RawResponse {
    #[serde(default)]
    results: Vec<RawItem>,
}
#[derive(Deserialize, Debug, Default)]
struct RawItem {
    #[serde(default)]
    group_name: Option<String>,
    #[serde(default)]
    jar_name: Option<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

pub fn parse_results(payload: &str) -> Result<Vec<super::SearchResult>, ArgosError> {
    let parsed: RawResponse = flojo_mcp::serde_json::from_str(payload)
        .map_err(|ex| ArgosError::Decode(ex.to_string()))?;
    Ok(parsed
        .results
        .into_iter()
        .filter_map(|it| {
            let group = it
                .group_name
                .as_deref()
                .map(str::trim)
                .filter(|g| !g.is_empty())?;
            let jar = it
                .jar_name
                .as_deref()
                .map(str::trim)
                .filter(|j| !j.is_empty())?;
            let url = format!("https://clojars.org/{group}/{jar}");
            let title = format!("{group}/{jar}");
            let mut snippet = String::new();
            if let Some(v) = it.version.as_deref() {
                snippet.push_str(&format!("v{v}. "));
            }
            if let Some(d) = it
                .description
                .as_deref()
                .map(str::trim)
                .filter(|d| !d.is_empty())
            {
                snippet.push_str(d);
                snippet.push_str(". ");
            }
            Some(build_result(ENGINE, &url, &title, &snippet))
        })
        .collect())
}

pub struct ClojarsProvider {
    config: Config,
}
impl ClojarsProvider {
    pub fn new(config: Config) -> Self {
        Self { config }
    }
}

#[async_trait]
impl SearchProvider for ClojarsProvider {
    async fn search(
        &self,
        query: &str,
        limit: usize,
        page: usize,
    ) -> Result<Vec<super::SearchResult>, ArgosError> {
        let per_page = limit.clamp(1, 50);
        let response = api_client()
            .get(ENDPOINT)
            .query(&[("q", query.to_string()), ("format", "json".to_string())])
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
        if page > 1 {
            let skip = ((page.saturating_sub(1)) * per_page).min(results.len());
            results.drain(..skip);
        }
        results.truncate(limit);
        Ok(results)
    }
    async fn health(&self) -> bool {
        api_client()
            .get(ENDPOINT)
            .query(&[("q", "rust"), ("format", "json")])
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
    const FIXTURE: &str = r#"{"results":[{"group_name":"ring","jar_name":"ring-core","version":"1.12.0","description":"HTTP server"}]}"#;
    #[test]
    fn parses() {
        let r = parse_results(FIXTURE).unwrap();
        assert_eq!(r.len(), 1);
        assert!(r[0].snippet.contains("HTTP server"));
    }
    #[test]
    fn rejects() {
        assert!(parse_results("nope").is_err());
    }
}
