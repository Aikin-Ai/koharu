//! Provider credential routes.
//!
//! - `PUT /config/providers/{vendor}/secret` — body `{ "apiKey": ... }`
//!   stores the key in Koharu's shared secrets store (empty string removes
//!   it); the entry is named by the vendor id, exactly as the desktop
//!   application names it. Body `{ "baseUrl": ... }` overrides the provider
//!   endpoint in the `[providers]` config section.

use axum::{Json, extract::Path, http::StatusCode};
use koharu_config::secrets::SecretString;
use koharu_llm::{Endpoint, VENDORS};
use serde::Deserialize;
use url::Url;

use crate::{ApiError, ApiResult};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SecretRequest {
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    base_url: Option<String>,
}

pub async fn put_provider_secret(
    Path(vendor): Path<String>,
    Json(request): Json<SecretRequest>,
) -> ApiResult<StatusCode> {
    let vendor = vendor.trim().to_owned();
    if !VENDORS.contains(&vendor.as_str()) {
        return Err(ApiError::bad_request(format!(
            "unknown provider {vendor:?}"
        )));
    }
    if let Some(api_key) = &request.api_key {
        let api_key = api_key.trim().to_owned();
        // `secrets` takes its own blocking thread, and the keyring it asks may
        // wait on the user unlocking it.
        let stored = if api_key.is_empty() {
            koharu_config::secrets::delete(&vendor).await
        } else {
            koharu_config::secrets::set(&vendor, SecretString::from(api_key)).await
        };
        stored.map_err(|error| ApiError::internal(anyhow::anyhow!(error)))?;
    }
    if let Some(base_url) = &request.base_url {
        let parsed = Url::parse(base_url.trim())
            .map_err(|error| ApiError::bad_request(format!("invalid base URL: {error}")))?;
        tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
            koharu_config::update::<koharu_llm::Providers>(|providers| {
                let existing = providers.0.get(&vendor).cloned().unwrap_or_default();
                providers.0.insert(
                    vendor.clone(),
                    Endpoint {
                        base_url: Some(parsed.clone()),
                        ..existing
                    },
                );
            })?;
            Ok(())
        })
        .await
        .map_err(|error| ApiError::internal(anyhow::anyhow!(error)))?
        .map_err(|error| ApiError::internal(error))?;
    }
    Ok(StatusCode::NO_CONTENT)
}
