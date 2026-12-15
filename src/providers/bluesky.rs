//! Bluesky adapter (`news` profile).
//!
//! Public search API, no key. Returns posts with text and a canonical
//! bsky.app URL.

use flojo_mcp::async_trait::async_trait;
use flojo_mcp::serde::Deserialize;

use crate::config::Config;
use crate::error::ArgosError;
use crate::providers::{SearchProvider, api_client, build_result, map_api_status, retry_after_of};

const ENGINE: &str = "bluesky";
const ENDPOINT: &str = "https://public.api.bsky.app/xrpc/app.bsky.feed.searchPosts";

#[derive(Deserialize, Debug, Default)]
struct RawResponse {
    #[serde(default)]
    posts: Vec<RawPost>,
}

#[derive(Deserialize, Debug, Default)]
struct RawPost {
    #[serde(default)]
    uri: Option<String>,
    #[serde(default)]
    record: Option<RawRecord>,
    #[serde(default)]
    author: Option<RawAuthor>,
    #[serde(default, rename = "likeCount")]
    like_count: Option<i64>,
}

#[derive(Deserialize, Debug, Default)]
struct RawRecord {
    #[serde(default)]
    text: Option<String>,
    #[serde(default, rename = "createdAt")]
    created_at: Option<String>,
}

#[derive(Deserialize, Debug, Default)]
struct RawAuthor {
    #[serde(default)]
    handle: Option<String>,
}

pub fn parse_results(payload: &str) -> Result<Vec<super::SearchResult>, ArgosError> {
    let parsed: RawResponse = flojo_mcp::serde_json::from_str(payload)
        .map_err(|ex| ArgosError::Decode(ex.to_string()))?;
    Ok(parsed
        .posts
        .into_iter()
        .filter_map(|p| {
            let record = p.record.unwrap_or_default();
            let text = record
                .text
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())?;
            let title = text.chars().take(80).collect::<String>();
            let url = p
                .uri
                .as_deref()
                .map(str::trim)
                .filter(|u| !u.is_empty())
                .map(|u| {
                    // at://did:plc:xxx/app.bsky.feed.post/yyy -> https://bsky.app/profile/handle/post/yyy
                    if let Some(handle) = p.author.as_ref().and_then(|a| a.handle.as_deref())
                        && let Some(rkey) = u.rsplit('/').next()
                    {
                        return format!("https://bsky.app/profile/{handle}/post/{rkey}");
                    }
                    "https://bsky.app".to_string()
                })
                .unwrap_or_else(|| "https://bsky.app".to_string());
            let mut snippet = String::new();
            snippet.push_str(text);
            snippet.push_str(". ");
            if let Some(author) = p
                .author
                .as_ref()
                .and_then(|a| a.handle.as_deref())
                .map(str::trim)
                .filter(|h| !h.is_empty())
            {
                snippet.push_str(&format!("By @{author}. "));
            }
            if let Some(date) = record
                .created_at
                .as_deref()
                .map(str::trim)
                .filter(|d| !d.is_empty())
            {
                snippet.push_str(&format!("{date}. "));
            }
            if let Some(likes) = p.like_count {
                snippet.push_str(&format!("{likes} likes. "));
            }
            Some(build_result(ENGINE, &url, &title, &snippet))
        })
        .collect())
}

pub struct BlueskyProvider {
    config: Config,
}

impl BlueskyProvider {
    pub fn new(config: Config) -> Self {
        Self { config }
    }
}

#[async_trait]
impl SearchProvider for BlueskyProvider {
    async fn search(
        &self,
        query: &str,
        limit: usize,
        page: usize,
    ) -> Result<Vec<super::SearchResult>, ArgosError> {
        let per_page = limit.clamp(1, 100);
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
        match api_client()
            .get(ENDPOINT)
            .query(&[("q", "rust".to_string()), ("limit", "1".to_string())])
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
          "uri": "at://did:plc:abc/app.bsky.feed.post/xyz",
          "cid": "bafy",
          "record": { "text": "Rust is great for systems", "createdAt": "2024-01-15T10:00:00Z" },
          "author": { "handle": "alice.bsky.social", "displayName": "Alice" },
          "likeCount": 42
        },
        { "record": { "text": "" } }
      ]
    }"#;

    #[test]
    fn parses_posts_and_skips_empty() {
        let results = parse_results(FIXTURE).expect("fixture must parse");
        assert_eq!(results.len(), 1);
        assert!(results[0].title.contains("Rust is great"));
        assert!(results[0].snippet.contains("Rust is great for systems."));
        assert!(results[0].snippet.contains("By @alice.bsky.social."));
        assert!(results[0].snippet.contains("42 likes."));
        assert_eq!(
            results[0].url,
            "https://bsky.app/profile/alice.bsky.social/post/xyz"
        );
    }

    #[test]
    fn rejects_invalid_payload() {
        assert!(parse_results("nope").is_err());
    }
}
