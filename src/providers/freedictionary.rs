//! Free Dictionary adapter (`knowledge` profile).
//!
//! api.dictionaryapi.dev — keyless lexical reference (Wiktionary-sourced).

use flojo_mcp::async_trait::async_trait;
use flojo_mcp::serde::Deserialize;

use crate::config::Config;
use crate::error::ArgosError;
use crate::providers::{SearchProvider, api_client, build_result, map_api_status, retry_after_of};

const ENGINE: &str = "freedictionary";
const ENDPOINT: &str = "https://api.dictionaryapi.dev/api/v2/entries/en";

#[derive(Deserialize, Debug, Default)]
struct RawEntry {
    #[serde(default)]
    word: Option<String>,
    #[serde(default)]
    phonetics: Vec<RawPhonetic>,
    #[serde(default)]
    meanings: Vec<RawMeaning>,
    #[serde(default)]
    source_urls: Vec<String>,
}

#[derive(Deserialize, Debug, Default)]
struct RawPhonetic {
    #[serde(default)]
    text: Option<String>,
}

#[derive(Deserialize, Debug, Default)]
struct RawMeaning {
    #[serde(default)]
    #[serde(rename = "partOfSpeech")]
    part_of_speech: Option<String>,
    #[serde(default)]
    definitions: Vec<RawDefinition>,
}

#[derive(Deserialize, Debug, Default)]
struct RawDefinition {
    #[serde(default)]
    definition: Option<String>,
    #[serde(default)]
    example: Option<String>,
}

pub fn parse_results(payload: &str) -> Result<Vec<super::SearchResult>, ArgosError> {
    // FreeDictionary returns a JSON object (with a "title" field) instead of
    // an array when the word is not found. Treat that as "no results" instead
    // of a decode error so the fanout does not surface a spurious failure.
    let trimmed = payload.trim();
    if trimmed.starts_with('{') {
        return Ok(Vec::new());
    }
    let parsed: Vec<RawEntry> = flojo_mcp::serde_json::from_str(trimmed)
        .map_err(|ex| ArgosError::Decode(ex.to_string()))?;
    let mut out = Vec::new();
    for entry in parsed {
        let word = entry
            .word
            .as_deref()
            .map(str::trim)
            .filter(|w| !w.is_empty())
            .unwrap_or("word");
        let url = entry
            .source_urls
            .first()
            .cloned()
            .unwrap_or_else(|| format!("https://en.wiktionary.org/wiki/{word}"));
        let phonetic = entry.phonetics.iter().find_map(|p| p.text.clone());
        for meaning in entry.meanings {
            let pos = meaning.part_of_speech.as_deref().unwrap_or("");
            for def in meaning.definitions {
                let definition = def
                    .definition
                    .as_deref()
                    .map(str::trim)
                    .filter(|d| !d.is_empty());
                if let Some(definition) = definition {
                    let title = format!("{word} ({pos})");
                    let mut snippet = String::new();
                    if let Some(p) = &phonetic {
                        snippet.push_str(&format!("{p}. "));
                    }
                    snippet.push_str(definition);
                    snippet.push_str(". ");
                    if let Some(ex) = def
                        .example
                        .as_deref()
                        .map(str::trim)
                        .filter(|e| !e.is_empty())
                    {
                        snippet.push_str(&format!("Example: {ex}. "));
                    }
                    out.push(build_result(ENGINE, &url, &title, &snippet));
                }
            }
        }
    }
    Ok(out)
}

pub struct FreeDictionaryProvider {
    config: Config,
}

impl FreeDictionaryProvider {
    pub fn new(config: Config) -> Self {
        Self { config }
    }
}

#[async_trait]
impl SearchProvider for FreeDictionaryProvider {
    async fn search(
        &self,
        query: &str,
        limit: usize,
        page: usize,
    ) -> Result<Vec<super::SearchResult>, ArgosError> {
        let per_page = limit.clamp(1, 50);
        let word = query.split_whitespace().next().unwrap_or(query).trim();
        let response = api_client()
            .get(format!("{ENDPOINT}/{}", urlencoding(word)))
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
            .get(format!("{ENDPOINT}/hello"))
            .timeout(self.config.ping_timeout)
            .send()
            .await
        {
            Ok(response) => response.status().is_success(),
            Err(_) => false,
        }
    }
}

fn urlencoding(s: &str) -> String {
    // Minimal percent-encoding for path segment.
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' || c == '~' {
                c.to_string()
            } else {
                format!("%{:02X}", c as u32)
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"[{"word":"hello","phonetics":[{"text":"/həˈloʊ/"}],"meanings":[{"partOfSpeech":"noun","definitions":[{"definition":"A greeting.","example":"She said hello."}]}],"sourceUrls":["https://en.wiktionary.org/wiki/hello"]}]"#;

    #[test]
    fn parses_entry() {
        let results = parse_results(FIXTURE).expect("fixture must parse");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].title, "hello (noun)");
        assert!(results[0].snippet.contains("A greeting."));
        assert!(results[0].snippet.contains("/həˈloʊ/"));
    }

    #[test]
    fn rejects_invalid_payload() {
        assert!(parse_results("nope").is_err());
    }
}
