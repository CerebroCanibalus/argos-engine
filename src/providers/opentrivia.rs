//! OpenTriviaDB adapter (`knowledge` profile). Trivia Q&A, keyless.

use flojo_mcp::async_trait::async_trait;
use flojo_mcp::serde::Deserialize;

use crate::config::Config;
use crate::error::ArgosError;
use crate::providers::{SearchProvider, api_client, build_result, map_api_status, retry_after_of};

const ENGINE: &str = "opentrivia";
const ENDPOINT: &str = "https://opentdb.com/api.php";

#[derive(Deserialize, Debug, Default)]
struct RawResponse {
    #[serde(default)]
    results: Vec<RawItem>,
}
#[derive(Deserialize, Debug, Default)]
struct RawItem {
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    difficulty: Option<String>,
    #[serde(default)]
    question: Option<String>,
    #[serde(default)]
    correct_answer: Option<String>,
}

pub fn parse_results(payload: &str) -> Result<Vec<super::SearchResult>, ArgosError> {
    let parsed: RawResponse = flojo_mcp::serde_json::from_str(payload)
        .map_err(|ex| ArgosError::Decode(ex.to_string()))?;
    Ok(parsed
        .results
        .into_iter()
        .filter_map(|it| {
            let q = it
                .question
                .as_deref()
                .map(str::trim)
                .filter(|q| !q.is_empty())?;
            let ans = it.correct_answer.as_deref().map(str::trim).unwrap_or("");
            let url = "https://opentdb.com/".to_string();
            let title = q.chars().take(80).collect::<String>();
            let mut snippet = String::new();
            snippet.push_str(q);
            snippet.push_str(". ");
            if !ans.is_empty() {
                snippet.push_str(&format!("Answer: {ans}. "));
            }
            if let Some(c) = it.category.as_deref() {
                snippet.push_str(&format!("Category: {c}. "));
            }
            if let Some(d) = it.difficulty.as_deref() {
                snippet.push_str(&format!("Difficulty: {d}. "));
            }
            Some(build_result(ENGINE, &url, &title, &snippet))
        })
        .collect())
}

pub struct OpenTriviaProvider {
    config: Config,
}
impl OpenTriviaProvider {
    pub fn new(config: Config) -> Self {
        Self { config }
    }
}

#[async_trait]
impl SearchProvider for OpenTriviaProvider {
    async fn search(
        &self,
        query: &str,
        limit: usize,
        page: usize,
    ) -> Result<Vec<super::SearchResult>, ArgosError> {
        let per_page = limit.clamp(1, 50);
        let amount = per_page.to_string();
        let response = api_client()
            .get(ENDPOINT)
            .query(&[("amount", amount.as_str()), ("type", "multiple")])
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
        // Filter by query terms loosely: keep all if query empty-ish; otherwise keep questions containing a token.
        let ql = query.to_ascii_lowercase();
        if !ql.trim().is_empty() {
            let tokens: Vec<&str> = ql.split_whitespace().collect();
            let filtered: Vec<_> = results
                .clone()
                .into_iter()
                .filter(|r| {
                    let hay = format!("{} {}", r.title, r.snippet).to_ascii_lowercase();
                    tokens.iter().any(|t| hay.contains(t))
                })
                .collect();
            if !filtered.is_empty() {
                results = filtered;
            }
        }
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
            .query(&[("amount", "1")])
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
    const FIXTURE: &str = r#"{"response_code":0,"results":[{"category":"Science","difficulty":"easy","type":"multiple","question":"What is Rust?","correct_answer":"A language"}]}"#;
    #[test]
    fn parses() {
        let r = parse_results(FIXTURE).unwrap();
        assert_eq!(r.len(), 1);
        assert!(r[0].snippet.contains("Answer: A language"));
    }
    #[test]
    fn rejects() {
        assert!(parse_results("nope").is_err());
    }
}
