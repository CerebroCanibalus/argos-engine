//! Hacker News Algolia adapter (`general`/`news` profile). Keyless.

use flojo_mcp::async_trait::async_trait;
use flojo_mcp::serde::Deserialize;

use crate::config::Config;
use crate::error::ArgosError;
use crate::providers::{SearchProvider, api_client, build_result, map_api_status, retry_after_of};

const ENGINE: &str = "hnalgolia";
const ENDPOINT: &str = "https://hn.algolia.com/api/v1/search";

#[derive(Deserialize, Debug, Default)]
struct RawResponse {
    #[serde(default)]
    hits: Vec<RawHit>,
}
#[derive(Deserialize, Debug, Default)]
struct RawHit {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    author: Option<String>,
    #[serde(default)]
    points: Option<i64>,
    #[serde(default)]
    num_comments: Option<i64>,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    object_id: Option<String>,
}

pub fn parse_results(payload: &str) -> Result<Vec<super::SearchResult>, ArgosError> {
    let parsed: RawResponse = flojo_mcp::serde_json::from_str(payload)
        .map_err(|ex| ArgosError::Decode(ex.to_string()))?;
    Ok(parsed
        .hits
        .into_iter()
        .filter_map(|h| {
            let title = h
                .title
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())?;
            let url = h
                .url
                .as_deref()
                .map(str::trim)
                .filter(|u| !u.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    format!(
                        "https://news.ycombinator.com/item?id={}",
                        h.object_id.as_deref().unwrap_or("")
                    )
                });
            let mut snippet = String::new();
            if let Some(a) = h.author.as_deref() {
                snippet.push_str(&format!("By {a}. "));
            }
            if let Some(p) = h.points {
                snippet.push_str(&format!("{p} points. "));
            }
            if let Some(c) = h.num_comments {
                snippet.push_str(&format!("{c} comments. "));
            }
            if let Some(d) = h.created_at.as_deref() {
                snippet.push_str(&format!("{d}. "));
            }
            Some(build_result(ENGINE, &url, title, &snippet))
        })
        .collect())
}

pub struct HnAlgoliaProvider {
    config: Config,
}
impl HnAlgoliaProvider {
    pub fn new(config: Config) -> Self {
        Self { config }
    }
}

#[async_trait]
impl SearchProvider for HnAlgoliaProvider {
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
                ("query", query.to_string()),
                ("tags", "story".to_string()),
                ("hitsPerPage", per_page.to_string()),
                ("page", (page.saturating_sub(1)).to_string()),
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
            .query(&[("query", "rust"), ("hitsPerPage", "1")])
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
    const FIXTURE: &str = r#"{"hits":[{"title":"Rust book","url":"https://rust-lang.org/","author":"alice","points":10,"num_comments":2,"created_at":"2024-01-01T00:00:00Z","objectID":"1"}]}"#;
    #[test]
    fn parses() {
        let r = parse_results(FIXTURE).unwrap();
        assert_eq!(r.len(), 1);
        assert!(r[0].snippet.contains("10 points"));
    }
    #[test]
    fn rejects() {
        assert!(parse_results("nope").is_err());
    }
}
