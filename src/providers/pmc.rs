//! PubMed Central adapter (`academic` profile). Two-step E-utilities, keyless.

use flojo_mcp::async_trait::async_trait;
use flojo_mcp::serde::Deserialize;
use flojo_mcp::serde_json::Value;

use crate::config::Config;
use crate::error::ArgosError;
use crate::providers::{SearchProvider, api_client, build_result, map_api_status, retry_after_of};

const ENGINE: &str = "pmc";
const ESEARCH: &str = "https://eutils.ncbi.nlm.nih.gov/entrez/eutils/esearch.fcgi";
const ESUMMARY: &str = "https://eutils.ncbi.nlm.nih.gov/entrez/eutils/esummary.fcgi";

#[derive(Deserialize, Debug, Default)]
struct EsearchResp {
    #[serde(default)]
    esearchresult: EsearchResult,
}
#[derive(Deserialize, Debug, Default)]
struct EsearchResult {
    #[serde(default)]
    idlist: Vec<String>,
}

pub fn parse_summary(payload: &str) -> Result<Vec<super::SearchResult>, ArgosError> {
    let parsed: Value = flojo_mcp::serde_json::from_str(payload)
        .map_err(|ex| ArgosError::Decode(ex.to_string()))?;
    let result = parsed.get("result").cloned().unwrap_or(Value::Null);
    let mut out = Vec::new();
    if let Some(obj) = result.as_object() {
        for (key, val) in obj {
            if key == "uids" {
                continue;
            }
            if !val.is_object() {
                continue;
            }
            let title = val
                .get("title")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|t| !t.is_empty());
            let title = match title {
                Some(t) => t.to_string(),
                None => continue,
            };
            let url = format!("https://www.ncbi.nlm.nih.gov/pmc/articles/PMC{key}/");
            let mut snippet = String::new();
            if let Some(authors) = val.get("authors").and_then(|v| v.as_array()) {
                let names: Vec<String> = authors
                    .iter()
                    .filter_map(|a| a.get("name").and_then(|n| n.as_str()).map(str::to_string))
                    .take(3)
                    .collect();
                if !names.is_empty() {
                    snippet.push_str(&format!("By {}. ", names.join(", ")));
                }
            }
            if let Some(src) = val.get("source").and_then(|v| v.as_str()) {
                snippet.push_str(&format!("{src}. "));
            }
            if let Some(date) = val.get("pubdate").and_then(|v| v.as_str()) {
                snippet.push_str(&format!("{date}. "));
            }
            out.push(build_result(ENGINE, &url, &title, &snippet));
        }
    }
    Ok(out)
}

pub struct PmcProvider {
    config: Config,
}
impl PmcProvider {
    pub fn new(config: Config) -> Self {
        Self { config }
    }
}

#[async_trait]
impl SearchProvider for PmcProvider {
    async fn search(
        &self,
        query: &str,
        limit: usize,
        page: usize,
    ) -> Result<Vec<super::SearchResult>, ArgosError> {
        let per_page = limit.clamp(1, 50);
        let offset = (page.saturating_sub(1)) * per_page;
        // Step 1: esearch
        let retmax = per_page.to_string();
        let retstart = offset.to_string();
        let resp = api_client()
            .get(ESEARCH)
            .query(&[
                ("db", "pmc"),
                ("term", query),
                ("retmode", "json"),
                ("retmax", retmax.as_str()),
                ("retstart", retstart.as_str()),
            ])
            .timeout(self.config.request_timeout)
            .send()
            .await
            .map_err(|ex| ArgosError::Unreachable {
                origin: ENGINE.into(),
                cause: ex.to_string(),
            })?;
        let status = resp.status();
        if !status.is_success() {
            let code = status.as_u16();
            return Err(map_api_status(ENGINE, code, retry_after_of(&resp)));
        }
        let payload = resp.text().await.map_err(|ex| ArgosError::Unreachable {
            origin: ENGINE.into(),
            cause: ex.to_string(),
        })?;
        let es: EsearchResp = flojo_mcp::serde_json::from_str(&payload)
            .map_err(|ex| ArgosError::Decode(ex.to_string()))?;
        if es.esearchresult.idlist.is_empty() {
            return Ok(Vec::new());
        }
        let ids = es.esearchresult.idlist.join(",");
        // Step 2: esummary
        let resp2 = api_client()
            .get(ESUMMARY)
            .query(&[("db", "pmc"), ("id", ids.as_str()), ("retmode", "json")])
            .timeout(self.config.request_timeout)
            .send()
            .await
            .map_err(|ex| ArgosError::Unreachable {
                origin: ENGINE.into(),
                cause: ex.to_string(),
            })?;
        let status2 = resp2.status();
        if !status2.is_success() {
            let code = status2.as_u16();
            return Err(map_api_status(ENGINE, code, retry_after_of(&resp2)));
        }
        let payload2 = resp2.text().await.map_err(|ex| ArgosError::Unreachable {
            origin: ENGINE.into(),
            cause: ex.to_string(),
        })?;
        let mut results = parse_summary(&payload2)?;
        results.truncate(limit);
        Ok(results)
    }
    async fn health(&self) -> bool {
        api_client()
            .get(ESEARCH)
            .query(&[
                ("db", "pmc"),
                ("term", "rust"),
                ("retmode", "json"),
                ("retmax", "1"),
            ])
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
    const FIXTURE: &str = r#"{"result":{"uids":["123"],"123":{"title":"Rust in PMC","authors":[{"name":"Alice"}],"source":"J Rust","pubdate":"2024"}}}"#;
    #[test]
    fn parses() {
        let r = parse_summary(FIXTURE).unwrap();
        assert_eq!(r.len(), 1);
        assert!(r[0].snippet.contains("Alice"));
    }
    #[test]
    fn rejects() {
        assert!(parse_summary("nope").is_err());
    }
}
