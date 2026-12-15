//! INSPIRE-HEP adapter (`academic` profile). Physics/HEP literature, keyless.

use flojo_mcp::async_trait::async_trait;
use flojo_mcp::serde::Deserialize;

use crate::config::Config;
use crate::error::ArgosError;
use crate::providers::{SearchProvider, api_client, build_result, map_api_status, retry_after_of};

const ENGINE: &str = "inspirehep";
const ENDPOINT: &str = "https://inspirehep.net/api/literature";

#[derive(Deserialize, Debug, Default)]
struct RawResponse {
    #[serde(default)]
    hits: RawHits,
}
#[derive(Deserialize, Debug, Default)]
struct RawHits {
    #[serde(default)]
    hits: Vec<RawHit>,
}
#[derive(Deserialize, Debug, Default)]
struct RawHit {
    #[serde(default)]
    metadata: RawMeta,
}
#[derive(Deserialize, Debug, Default)]
struct RawMeta {
    #[serde(default)]
    titles: Vec<RawTitle>,
    #[serde(default)]
    authors: Vec<RawAuthor>,
    #[serde(default)]
    dois: Vec<RawDoi>,
    #[serde(default)]
    abstracts: Vec<RawAbstract>,
    #[serde(default)]
    publication_info: Vec<RawPubInfo>,
    #[serde(default)]
    citation_count: Option<i64>,
}

#[derive(Deserialize, Debug, Default)]
struct RawTitle {
    #[serde(default)]
    title: Option<String>,
}
#[derive(Deserialize, Debug, Default)]
struct RawAuthor {
    #[serde(default)]
    full_name: Option<String>,
}
#[derive(Deserialize, Debug, Default)]
struct RawDoi {
    #[serde(default)]
    value: Option<String>,
}
#[derive(Deserialize, Debug, Default)]
struct RawAbstract {
    #[serde(default)]
    value: Option<String>,
}
#[derive(Deserialize, Debug, Default)]
struct RawPubInfo {
    #[serde(default)]
    year: Option<i64>,
}

pub fn parse_results(payload: &str) -> Result<Vec<super::SearchResult>, ArgosError> {
    let parsed: RawResponse = flojo_mcp::serde_json::from_str(payload)
        .map_err(|ex| ArgosError::Decode(ex.to_string()))?;
    Ok(parsed
        .hits
        .hits
        .into_iter()
        .filter_map(|h| {
            let m = h.metadata;
            let title = m
                .titles
                .first()
                .and_then(|t| t.title.clone())
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())?;
            let doi = m
                .dois
                .first()
                .and_then(|d| d.value.clone())
                .unwrap_or_default();
            let url = if !doi.is_empty() {
                format!("https://doi.org/{doi}")
            } else {
                "https://inspirehep.net".to_string()
            };
            let mut snippet = String::new();
            let authors: Vec<String> = m
                .authors
                .iter()
                .filter_map(|a| a.full_name.clone())
                .take(3)
                .collect();
            if !authors.is_empty() {
                snippet.push_str(&format!("By {}. ", authors.join(", ")));
            }
            if let Some(y) = m.publication_info.first().and_then(|p| p.year) {
                snippet.push_str(&format!("{y}. "));
            }
            if let Some(c) = m.citation_count {
                snippet.push_str(&format!("{c} citations. "));
            }
            if let Some(a) = m.abstracts.first().and_then(|a| a.value.clone()) {
                snippet.push_str(&a);
                snippet.push_str(". ");
            }
            Some(build_result(ENGINE, &url, &title, &snippet))
        })
        .collect())
}

pub struct InspireHepProvider {
    config: Config,
}
impl InspireHepProvider {
    pub fn new(config: Config) -> Self {
        Self { config }
    }
}

#[async_trait]
impl SearchProvider for InspireHepProvider {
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
                ("size", per_page.to_string()),
                ("page", page.to_string()),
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
    const FIXTURE: &str = r#"{"hits":{"hits":[{"metadata":{"titles":[{"title":"Rust paper"}],"authors":[{"full_name":"Alice"}],"dois":[{"value":"10.1/x"}],"abstracts":[{"value":"About rust"}],"publication_info":[{"year":2024}],"citation_count":5}}]}}"#;
    #[test]
    fn parses() {
        let r = parse_results(FIXTURE).unwrap();
        assert_eq!(r.len(), 1);
        assert!(r[0].snippet.contains("5 citations"));
    }
    #[test]
    fn rejects() {
        assert!(parse_results("nope").is_err());
    }
}
