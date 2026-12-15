//! Go packages adapter (`code` profile). pkg.go.dev, keyless.

use flojo_mcp::async_trait::async_trait;
use flojo_mcp::serde::Deserialize;

use crate::config::Config;
use crate::error::ArgosError;
use crate::providers::{SearchProvider, api_client, build_result, map_api_status, retry_after_of};

const ENGINE: &str = "gopkg";
const ENDPOINT: &str = "https://pkg.go.dev/v1/search";

#[derive(Deserialize, Debug, Default)]
struct RawResponse {
    #[serde(default)]
    items: Vec<RawItem>,
}
#[derive(Deserialize, Debug, Default)]
struct RawItem {
    #[serde(default)]
    package_path: Option<String>,
    #[serde(default)]
    module_path: Option<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    synopsis: Option<String>,
}

pub fn parse_results(payload: &str) -> Result<Vec<super::SearchResult>, ArgosError> {
    let parsed: RawResponse = flojo_mcp::serde_json::from_str(payload)
        .map_err(|ex| ArgosError::Decode(ex.to_string()))?;
    Ok(parsed
        .items
        .into_iter()
        .filter_map(|it| {
            let path = it
                .package_path
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty())?;
            let url = format!("https://pkg.go.dev/{path}");
            let title = path.to_string();
            let mut snippet = String::new();
            if let Some(v) = it.version.as_deref() {
                snippet.push_str(&format!("v{v}. "));
            }
            if let Some(s) = it
                .synopsis
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                snippet.push_str(s);
                snippet.push_str(". ");
            }
            if let Some(m) = it.module_path.as_deref() {
                snippet.push_str(&format!("Module: {m}. "));
            }
            Some(build_result(ENGINE, &url, &title, &snippet))
        })
        .collect())
}

pub struct GoPkgProvider {
    config: Config,
}
impl GoPkgProvider {
    pub fn new(config: Config) -> Self {
        Self { config }
    }
}

#[async_trait]
impl SearchProvider for GoPkgProvider {
    async fn search(
        &self,
        query: &str,
        limit: usize,
        page: usize,
    ) -> Result<Vec<super::SearchResult>, ArgosError> {
        let per_page = limit.clamp(1, 50);
        let response = api_client()
            .get(ENDPOINT)
            .query(&[("q", query.to_string()), ("limit", per_page.to_string())])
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
    const FIXTURE: &str = r#"{"items":[{"package_path":"github.com/foo/bar","module_path":"github.com/foo/bar","version":"1.2.3","synopsis":"A lib"}]}"#;
    #[test]
    fn parses() {
        let r = parse_results(FIXTURE).unwrap();
        assert_eq!(r.len(), 1);
        assert!(r[0].snippet.contains("1.2.3"));
    }
    #[test]
    fn rejects() {
        assert!(parse_results("nope").is_err());
    }
}
