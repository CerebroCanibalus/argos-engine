//! Zippopotam.us adapter (`knowledge` profile). Postal code -> geo, keyless.

use flojo_mcp::async_trait::async_trait;
use flojo_mcp::serde::Deserialize;

use crate::config::Config;
use crate::error::ArgosError;
use crate::providers::{SearchProvider, api_client, build_result, map_api_status, retry_after_of};

const ENGINE: &str = "zippopotam";
const ENDPOINT: &str = "https://api.zippopotam.us";

#[derive(Deserialize, Debug, Default)]
struct RawResponse {
    #[serde(default, rename = "post code")]
    post_code: Option<String>,
    #[serde(default)]
    country: Option<String>,
    #[serde(default)]
    places: Vec<RawPlace>,
}
#[derive(Deserialize, Debug, Default)]
struct RawPlace {
    #[serde(default, rename = "place name")]
    place_name: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default, rename = "state abbreviation")]
    state_abbr: Option<String>,
    #[serde(default)]
    latitude: Option<String>,
    #[serde(default)]
    longitude: Option<String>,
}

pub fn parse_results(payload: &str) -> Result<Vec<super::SearchResult>, ArgosError> {
    let parsed: RawResponse = flojo_mcp::serde_json::from_str(payload)
        .map_err(|ex| ArgosError::Decode(ex.to_string()))?;
    let pc = parsed.post_code.as_deref().unwrap_or("");
    let country = parsed.country.as_deref().unwrap_or("");
    Ok(parsed
        .places
        .into_iter()
        .filter_map(|p| {
            let name = p
                .place_name
                .as_deref()
                .map(str::trim)
                .filter(|n| !n.is_empty())?;
            let url = "https://www.zippopotam.us/".to_string();
            let title = format!("{name}, {}", p.state.as_deref().unwrap_or(""));
            let mut snippet = String::new();
            if !pc.is_empty() {
                snippet.push_str(&format!("Postal code {pc}. "));
            }
            if !country.is_empty() {
                snippet.push_str(&format!("{country}. "));
            }
            if let Some(lat) = p.latitude.as_deref()
                && let Some(lon) = p.longitude.as_deref()
            {
                snippet.push_str(&format!("Lat {lat}, Lon {lon}. "));
            }
            if let Some(sa) = p.state_abbr.as_deref() {
                snippet.push_str(&format!("State abbr {sa}. "));
            }
            Some(build_result(ENGINE, &url, &title, &snippet))
        })
        .collect())
}

pub struct ZippopotamProvider {
    config: Config,
}
impl ZippopotamProvider {
    pub fn new(config: Config) -> Self {
        Self { config }
    }
}

#[async_trait]
impl SearchProvider for ZippopotamProvider {
    async fn search(
        &self,
        query: &str,
        limit: usize,
        page: usize,
    ) -> Result<Vec<super::SearchResult>, ArgosError> {
        let per_page = limit.clamp(1, 50);
        // query expected like "us 90210" or "90210"
        let parts: Vec<&str> = query.split_whitespace().collect();
        let (country, code) = if parts.len() >= 2 {
            (parts[0], parts[1])
        } else {
            ("us", parts.first().copied().unwrap_or("90210"))
        };
        let response = api_client()
            .get(format!("{ENDPOINT}/{country}/{code}"))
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
            .get(format!("{ENDPOINT}/us/90210"))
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
    const FIXTURE: &str = r#"{"post code":"90210","country":"United States","country abbreviation":"US","places":[{"place name":"Beverly Hills","state":"California","state abbreviation":"CA","latitude":"34.09","longitude":"-118.4"}]}"#;
    #[test]
    fn parses() {
        let r = parse_results(FIXTURE).unwrap();
        assert_eq!(r.len(), 1);
        assert!(r[0].snippet.contains("90210"));
    }
    #[test]
    fn rejects() {
        assert!(parse_results("nope").is_err());
    }
}
