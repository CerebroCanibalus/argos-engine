//! Mastodon adapter (`news` profile).
//!
//! Public search API of a Mastodon instance, no key. Defaults to
//! mastodon.social. Returns statuses with content and a canonical URL.

use flojo_mcp::async_trait::async_trait;
use flojo_mcp::serde::Deserialize;

use crate::config::Config;
use crate::error::ArgosError;
use crate::providers::{SearchProvider, api_client, build_result, map_api_status, retry_after_of};

const ENGINE: &str = "mastodon";
const ENDPOINT: &str = "https://mastodon.social/api/v2/search";

#[derive(Deserialize, Debug, Default)]
struct RawResponse {
    #[serde(default)]
    statuses: Vec<RawStatus>,
}

#[derive(Deserialize, Debug, Default)]
struct RawStatus {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    account: Option<RawAccount>,
    #[serde(default)]
    favourites_count: Option<i64>,
}

#[derive(Deserialize, Debug, Default)]
struct RawAccount {
    #[serde(default)]
    acct: Option<String>,
}

/// Strip HTML tags from Mastodon content.
fn strip_html(html: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in html.chars() {
        if c == '<' {
            in_tag = true;
        } else if c == '>' {
            in_tag = false;
        } else if !in_tag {
            out.push(c);
        }
    }
    out
}

pub fn parse_results(payload: &str) -> Result<Vec<super::SearchResult>, ArgosError> {
    let parsed: RawResponse = flojo_mcp::serde_json::from_str(payload)
        .map_err(|ex| ArgosError::Decode(ex.to_string()))?;
    Ok(parsed
        .statuses
        .into_iter()
        .filter_map(|s| {
            let raw_content = s
                .content
                .as_deref()
                .map(str::trim)
                .filter(|c| !c.is_empty())?;
            let text = strip_html(raw_content);
            let title = text.chars().take(80).collect::<String>();
            if title.trim().is_empty() {
                return None;
            }
            let url = s
                .url
                .as_deref()
                .map(str::trim)
                .filter(|u| !u.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| "https://mastodon.social".to_string());
            let mut snippet = String::new();
            snippet.push_str(&text);
            snippet.push_str(". ");
            if let Some(acct) = s
                .account
                .as_ref()
                .and_then(|a| a.acct.as_deref())
                .map(str::trim)
                .filter(|a| !a.is_empty())
            {
                snippet.push_str(&format!("By @{acct}. "));
            }
            if let Some(date) = s
                .created_at
                .as_deref()
                .map(str::trim)
                .filter(|d| !d.is_empty())
            {
                snippet.push_str(&format!("{date}. "));
            }
            if let Some(fav) = s.favourites_count {
                snippet.push_str(&format!("{fav} favs. "));
            }
            Some(build_result(ENGINE, &url, &title, &snippet))
        })
        .collect())
}

pub struct MastodonProvider {
    config: Config,
}

impl MastodonProvider {
    pub fn new(config: Config) -> Self {
        Self { config }
    }
}

#[async_trait]
impl SearchProvider for MastodonProvider {
    async fn search(
        &self,
        query: &str,
        limit: usize,
        page: usize,
    ) -> Result<Vec<super::SearchResult>, ArgosError> {
        let per_page = limit.clamp(1, 40);
        let response = api_client()
            .get(ENDPOINT)
            .query(&[
                ("q", query.to_string()),
                ("type", "statuses".to_string()),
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
        match api_client()
            .get(ENDPOINT)
            .query(&[
                ("q", "rust".to_string()),
                ("type", "statuses".to_string()),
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
      "statuses": [
        {
          "content": "<p>Rust is great for systems programming</p>",
          "url": "https://mastodon.social/@alice/123",
          "created_at": "2024-01-15T10:00:00Z",
          "account": { "acct": "alice", "display_name": "Alice" },
          "favourites_count": 42
        },
        { "content": "" }
      ]
    }"#;

    #[test]
    fn parses_statuses_and_skips_empty() {
        let results = parse_results(FIXTURE).expect("fixture must parse");
        assert_eq!(results.len(), 1);
        assert!(results[0].title.contains("Rust is great"));
        assert!(
            results[0]
                .snippet
                .contains("Rust is great for systems programming.")
        );
        assert!(results[0].snippet.contains("By @alice."));
        assert!(results[0].snippet.contains("42 favs."));
        assert_eq!(results[0].url, "https://mastodon.social/@alice/123");
    }

    #[test]
    fn rejects_invalid_payload() {
        assert!(parse_results("nope").is_err());
    }
}
