//! Lemmy adapter (`news` profile).
//!
//! Public search API of a Lemmy instance, no key. Defaults to lemmy.world.
//! Returns posts with title, body and a canonical URL.

use flojo_mcp::async_trait::async_trait;
use flojo_mcp::serde::Deserialize;

use crate::config::Config;
use crate::error::ArgosError;
use crate::providers::{SearchProvider, api_client, build_result, map_api_status, retry_after_of};

const ENGINE: &str = "lemmy";
const ENDPOINT: &str = "https://lemmy.world/api/v3/search";

#[derive(Deserialize, Debug, Default)]
struct RawResponse {
    #[serde(default)]
    posts: Vec<RawPost>,
}

#[derive(Deserialize, Debug, Default)]
struct RawPost {
    #[serde(default)]
    post: Option<RawPostInner>,
}

#[derive(Deserialize, Debug, Default)]
struct RawPostInner {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    ap_id: Option<String>,
    #[serde(default)]
    published: Option<String>,
    #[serde(default)]
    score: Option<i64>,
    #[serde(default)]
    num_comments: Option<i64>,
}

pub fn parse_results(payload: &str) -> Result<Vec<super::SearchResult>, ArgosError> {
    let parsed: RawResponse = flojo_mcp::serde_json::from_str(payload)
        .map_err(|ex| ArgosError::Decode(ex.to_string()))?;
    Ok(parsed
        .posts
        .into_iter()
        .filter_map(|w| {
            let p = w.post.unwrap_or_default();
            let title = p.name.as_deref().map(str::trim).filter(|t| !t.is_empty())?;
            let url = p
                .ap_id
                .as_deref()
                .map(str::trim)
                .filter(|u| !u.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| "https://lemmy.world".to_string());
            let mut snippet = String::new();
            if let Some(body) = p.body.as_deref().map(str::trim).filter(|b| !b.is_empty()) {
                snippet.push_str(body);
                snippet.push_str(". ");
            }
            if let Some(score) = p.score {
                snippet.push_str(&format!("{score} points. "));
            }
            if let Some(comments) = p.num_comments {
                snippet.push_str(&format!("{comments} comments. "));
            }
            if let Some(date) = p
                .published
                .as_deref()
                .map(str::trim)
                .filter(|d| !d.is_empty())
            {
                snippet.push_str(&format!("{date}. "));
            }
            Some(build_result(ENGINE, &url, title, &snippet))
        })
        .collect())
}

pub struct LemmyProvider {
    config: Config,
}

impl LemmyProvider {
    pub fn new(config: Config) -> Self {
        Self { config }
    }
}

#[async_trait]
impl SearchProvider for LemmyProvider {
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
                ("type_", "Posts".to_string()),
                ("limit", per_page.to_string()),
                ("page", page.to_string()),
                ("sort", "TopAll".to_string()),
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
        match api_client()
            .get(ENDPOINT)
            .query(&[
                ("q", "rust".to_string()),
                ("type_", "Posts".to_string()),
                ("limit", "1".to_string()),
            ])
            .timeout(self.config.ping_timeout)
            .send()
            .await
        {
            Ok(response) => response.status().is_success(),
            Err(_) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"{
      "posts": [
        {
          "post": {
            "id": 1,
            "name": "Rust async runtime discussion",
            "body": "What runtime do you use?",
            "ap_id": "https://lemmy.world/post/1",
            "published": "2024-01-15T10:00:00Z",
            "score": 42,
            "num_comments": 7
          }
        },
        { "post": { "name": "" } }
      ]
    }"#;

    #[test]
    fn parses_posts_and_skips_titleless() {
        let results = parse_results(FIXTURE).expect("fixture must parse");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].title, "Rust async runtime discussion");
        assert!(results[0].snippet.contains("What runtime do you use?"));
        assert!(results[0].snippet.contains("42 points."));
        assert!(results[0].snippet.contains("7 comments."));
        assert_eq!(results[0].url, "https://lemmy.world/post/1");
    }

    #[test]
    fn rejects_invalid_payload() {
        assert!(parse_results("nope").is_err());
    }
}
