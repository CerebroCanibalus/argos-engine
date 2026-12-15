//! CRAN (R packages) adapter (`code` profile). r-pkg.org search, keyless.

use flojo_mcp::async_trait::async_trait;
use flojo_mcp::serde::Deserialize;

use crate::config::Config;
use crate::error::ArgosError;
use crate::providers::{SearchProvider, api_client, build_result, map_api_status, retry_after_of};

const ENGINE: &str = "cran";
const ENDPOINT: &str = "https://search.r-pkg.org/package/_search";

#[derive(Deserialize, Debug, Default)]
struct RawResponse {
    #[serde(default)]
    hits: Vec<RawHit>,
}
#[derive(Deserialize, Debug, Default)]
struct RawHit {
    #[serde(default, rename = "_source")]
    source: RawSource,
}
#[derive(Deserialize, Debug, Default)]
struct RawSource {
    #[serde(default, rename = "Package")]
    package: Option<String>,
    #[serde(default, rename = "Title")]
    title: Option<String>,
    #[serde(default, rename = "Description")]
    description: Option<String>,
    #[serde(default, rename = "URL")]
    url: Option<String>,
    #[serde(default, rename = "Version")]
    version: Option<String>,
}

pub fn parse_results(payload: &str) -> Result<Vec<super::SearchResult>, ArgosError> {
    let parsed: RawResponse = flojo_mcp::serde_json::from_str(payload)
        .map_err(|ex| ArgosError::Decode(ex.to_string()))?;
    Ok(parsed
        .hits
        .into_iter()
        .filter_map(|h| {
            let s = h.source;
            let name = s
                .package
                .as_deref()
                .map(str::trim)
                .filter(|n| !n.is_empty())?;
            let url = s
                .url
                .clone()
                .unwrap_or_else(|| format!("https://cran.r-project.org/package={name}"));
            let title = s
                .title
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .unwrap_or(name);
            let mut snippet = String::new();
            if let Some(v) = s.version.as_deref() {
                snippet.push_str(&format!("v{v}. "));
            }
            if let Some(d) = s
                .description
                .as_deref()
                .map(str::trim)
                .filter(|d| !d.is_empty())
            {
                snippet.push_str(d);
                snippet.push_str(". ");
            }
            Some(build_result(ENGINE, &url, title, &snippet))
        })
        .collect())
}

pub struct CranProvider {
    config: Config,
}
impl CranProvider {
    pub fn new(config: Config) -> Self {
        Self { config }
    }
}

#[async_trait]
impl SearchProvider for CranProvider {
    async fn search(
        &self,
        query: &str,
        limit: usize,
        page: usize,
    ) -> Result<Vec<super::SearchResult>, ArgosError> {
        let per_page = limit.clamp(1, 50);
        let response = api_client()
            .get(ENDPOINT)
            .query(&[("q", query.to_string()), ("size", per_page.to_string())])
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
            .query(&[("q", "rust"), ("size", "1")])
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
    const FIXTURE: &str = r#"{"hits":[{"_source":{"Package":"foo","Title":"Foo","Description":"A pkg","Version":"1.0","URL":"https://example.com"}}]}"#;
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
