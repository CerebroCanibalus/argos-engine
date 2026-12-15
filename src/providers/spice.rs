//! Spice.ai registry adapter (`code` profile). spicerack.org, keyless.

use flojo_mcp::async_trait::async_trait;
use flojo_mcp::serde::Deserialize;

use crate::config::Config;
use crate::error::ArgosError;
use crate::providers::{SearchProvider, api_client, build_result, map_api_status, retry_after_of};

const ENGINE: &str = "spice";
const ENDPOINT: &str = "https://spicerack.org/api/v1/search";

#[derive(Deserialize, Debug, Default)]
struct RawResponse {
    #[serde(default)]
    packages: Vec<RawItem>,
}
#[derive(Deserialize, Debug, Default)]
struct RawItem {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    repository: Option<String>,
}

pub fn parse_results(payload: &str) -> Result<Vec<super::SearchResult>, ArgosError> {
    let parsed: RawResponse = flojo_mcp::serde_json::from_str(payload)
        .map_err(|ex| ArgosError::Decode(ex.to_string()))?;
    Ok(parsed
        .packages
        .into_iter()
        .filter_map(|it| {
            let name = it
                .name
                .as_deref()
                .map(str::trim)
                .filter(|n| !n.is_empty())?;
            let url = it
                .url
                .as_deref()
                .map(str::trim)
                .filter(|u| !u.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| "https://spicerack.org".to_string());
            let title = name.to_string();
            let mut snippet = String::new();
            if let Some(d) = it
                .description
                .as_deref()
                .map(str::trim)
                .filter(|d| !d.is_empty())
            {
                snippet.push_str(d);
                snippet.push_str(". ");
            }
            if let Some(r) = it.repository.as_deref() {
                snippet.push_str(&format!("Repo: {r}. "));
            }
            Some(build_result(ENGINE, &url, &title, &snippet))
        })
        .collect())
}

pub struct SpiceProvider {
    config: Config,
}
impl SpiceProvider {
    pub fn new(config: Config) -> Self {
        Self { config }
    }
}

#[async_trait]
impl SearchProvider for SpiceProvider {
    async fn search(
        &self,
        query: &str,
        limit: usize,
        page: usize,
    ) -> Result<Vec<super::SearchResult>, ArgosError> {
        let per_page = limit.clamp(1, 50);
        let response = api_client()
            .get(ENDPOINT)
            .query(&[("q", query.to_string()), ("per_page", per_page.to_string())])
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
            .query(&[("q", "rust"), ("per_page", "1")])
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
    const FIXTURE: &str = r#"{"packages":[{"name":"foo","description":"A pkg","url":"https://example.com","repository":"github"}]}"#;
    #[test]
    fn parses() {
        let r = parse_results(FIXTURE).unwrap();
        assert_eq!(r.len(), 1);
        assert!(r[0].snippet.contains("A pkg"));
    }
    #[test]
    fn rejects() {
        assert!(parse_results("nope").is_err());
    }
}
