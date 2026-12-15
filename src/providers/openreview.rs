//! OpenReview adapter (`academic` profile). ML/AI papers, keyless.

use flojo_mcp::async_trait::async_trait;
use flojo_mcp::serde::Deserialize;

use crate::config::Config;
use crate::error::ArgosError;
use crate::providers::{SearchProvider, api_client, build_result, map_api_status, retry_after_of};

const ENGINE: &str = "openreview";
const ENDPOINT: &str = "https://api2.openreview.net/notes/search";

#[derive(Deserialize, Debug, Default)]
struct RawResponse {
    #[serde(default)]
    notes: Vec<RawNote>,
}
#[derive(Deserialize, Debug, Default)]
struct RawNote {
    #[serde(default)]
    content: RawContent,
    #[serde(default)]
    forum: Option<String>,
}
#[derive(Deserialize, Debug, Default)]
struct RawContent {
    #[serde(default)]
    title: RawValue,
    #[serde(default, rename = "abstract")]
    abstract_: RawValue,
    #[serde(default)]
    authors: RawValue,
    #[serde(default)]
    venue: RawValue,
}
#[derive(Deserialize, Debug, Default)]
struct RawValue {
    #[serde(default)]
    value: Option<flojo_mcp::serde_json::Value>,
}

fn as_str(v: &Option<flojo_mcp::serde_json::Value>) -> Option<String> {
    match v {
        Some(flojo_mcp::serde_json::Value::String(s)) => Some(s.clone()),
        Some(flojo_mcp::serde_json::Value::Array(arr)) => {
            let strs: Vec<String> = arr
                .iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect();
            if strs.is_empty() {
                None
            } else {
                Some(strs.join(", "))
            }
        }
        _ => None,
    }
}

pub fn parse_results(payload: &str) -> Result<Vec<super::SearchResult>, ArgosError> {
    let parsed: RawResponse = flojo_mcp::serde_json::from_str(payload)
        .map_err(|ex| ArgosError::Decode(ex.to_string()))?;
    Ok(parsed
        .notes
        .into_iter()
        .filter_map(|n| {
            let title = as_str(&n.content.title.value)
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())?;
            let url = n
                .forum
                .as_deref()
                .map(|f| format!("https://openreview.net/forum?id={f}"))
                .unwrap_or_else(|| "https://openreview.net".to_string());
            let mut snippet = String::new();
            if let Some(a) = as_str(&n.content.authors.value) {
                snippet.push_str(&format!("By {a}. "));
            }
            if let Some(v) = as_str(&n.content.venue.value) {
                snippet.push_str(&format!("{v}. "));
            }
            if let Some(abs) = as_str(&n.content.abstract_.value) {
                snippet.push_str(&abs);
                snippet.push_str(". ");
            }
            Some(build_result(ENGINE, &url, &title, &snippet))
        })
        .collect())
}

pub struct OpenReviewProvider {
    config: Config,
}
impl OpenReviewProvider {
    pub fn new(config: Config) -> Self {
        Self { config }
    }
}

#[async_trait]
impl SearchProvider for OpenReviewProvider {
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
                ("term", query.to_string()),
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
            .query(&[("term", "rust"), ("limit", "1")])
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
    const FIXTURE: &str = r#"{"notes":[{"content":{"title":{"value":"Rust paper"},"abstract":{"value":"About rust"},"authors":{"value":["Alice"]},"venue":{"value":"ICLR 2024"}},"forum":"abc","pdate":1}]}"#;
    #[test]
    fn parses() {
        let r = parse_results(FIXTURE).unwrap();
        assert_eq!(r.len(), 1);
        assert!(r[0].snippet.contains("ICLR 2024"));
    }
    #[test]
    fn rejects() {
        assert!(parse_results("nope").is_err());
    }
}
