//! Datamuse adapter (`knowledge` profile). Word association/thesaurus, keyless.

use flojo_mcp::async_trait::async_trait;
use flojo_mcp::serde::Deserialize;

use crate::config::Config;
use crate::error::ArgosError;
use crate::providers::{SearchProvider, api_client, build_result, map_api_status, retry_after_of};

const ENGINE: &str = "datamuse";
const ENDPOINT: &str = "https://api.datamuse.com/words";

#[derive(Deserialize, Debug, Default)]
struct RawItem {
    #[serde(default)]
    word: Option<String>,
    #[serde(default)]
    score: Option<i64>,
    #[serde(default)]
    tags: Vec<String>,
}

pub fn parse_results(payload: &str) -> Result<Vec<super::SearchResult>, ArgosError> {
    let parsed: Vec<RawItem> = flojo_mcp::serde_json::from_str(payload)
        .map_err(|ex| ArgosError::Decode(ex.to_string()))?;
    Ok(parsed
        .into_iter()
        .filter_map(|it| {
            let word = it
                .word
                .as_deref()
                .map(str::trim)
                .filter(|w| !w.is_empty())?;
            let url = format!("https://www.datamuse.com/words/?ml={word}");
            let mut snippet = String::new();
            snippet.push_str(&format!("Word: {word}. "));
            if let Some(score) = it.score {
                snippet.push_str(&format!("Score: {score}. "));
            }
            if !it.tags.is_empty() {
                snippet.push_str(&format!("Tags: {}.", it.tags.join(", ")));
            }
            Some(build_result(ENGINE, &url, word, &snippet))
        })
        .collect())
}

pub struct DatamuseProvider {
    config: Config,
}
impl DatamuseProvider {
    pub fn new(config: Config) -> Self {
        Self { config }
    }
}

#[async_trait]
impl SearchProvider for DatamuseProvider {
    async fn search(
        &self,
        query: &str,
        limit: usize,
        page: usize,
    ) -> Result<Vec<super::SearchResult>, ArgosError> {
        let per_page = limit.clamp(1, 100);
        let response = api_client()
            .get(ENDPOINT)
            .query(&[("ml", query.to_string()), ("max", per_page.to_string())])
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
            .query(&[("ml", "rust"), ("max", "1")])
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
    const FIXTURE: &str = r#"[{"word":"code","score":100,"tags":["v"]},{"word":""}]"#;
    #[test]
    fn parses() {
        let r = parse_results(FIXTURE).unwrap();
        assert_eq!(r.len(), 1);
        assert!(r[0].snippet.contains("code"));
    }
    #[test]
    fn rejects() {
        assert!(parse_results("nope").is_err());
    }
}
