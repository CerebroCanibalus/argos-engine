use flojo_mcp::prelude::*;

use crate::config::Config;
use crate::error::ArgosError;
use crate::metasearch::{MetasearchRouter, PROFILE_IDS};
use crate::types::Status;

#[tool(
    description = "Engine status: version and reachability probes for the providers of one profile. `profile` is REQUIRED and accepts 'web', 'academic', 'code', 'news', 'knowledge', 'data', 'media' or 'local'; only that profile's providers are probed, so status stays cheap and does not spend quota on families the caller is not searching.",
    read_only_hint = true,
    destructive_hint = false,
    idempotent_hint = true,
    open_world_hint = true
)]
pub async fn status(profile: String) -> Result<Status, ToolError> {
    let config = Config::from_env();
    let profile = profile.trim().to_ascii_lowercase();
    if profile.is_empty() {
        return Err(ArgosError::InvalidQuery(format!(
            "profile is required; available profiles: {}",
            PROFILE_IDS.join(", ")
        ))
        .into());
    }

    // The router validates the profile and exposes exactly the members it would
    // search, so the probes match what a search would actually use.
    let router = MetasearchRouter::for_profile(&config, &profile)?;
    Ok(Status {
        name: "argos-engine".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        profile,
        providers: router.probes().await,
    })
}
