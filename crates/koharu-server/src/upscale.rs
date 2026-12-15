//! The upscaler route.
//!
//! `POST /upscale` — multipart: field `files` carries one image; the reply
//! is its 2× upscaled PNG. The extension calls this path on the same server
//! as everything else, so it needs no second server.

use std::sync::Arc;

use axum::{
    extract::{Multipart, State},
    http::header,
    response::IntoResponse,
};

use crate::{ApiError, ApiResult, AppState};

pub(crate) async fn upscale(
    State(app): State<Arc<AppState>>,
    mut multipart: Multipart,
) -> ApiResult<impl IntoResponse> {
    let mut bytes = None;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|error| ApiError::bad_request(format!("malformed multipart body: {error}")))?
    {
        if field.name() == Some("files") {
            let data = field
                .bytes()
                .await
                .map_err(|error| ApiError::bad_request(format!("invalid upload: {error}")))?;
            bytes = Some(data.to_vec());
        }
    }
    let Some(bytes) = bytes else {
        return Err(ApiError::bad_request("missing the `files` field"));
    };

    let upscaler = app
        .upscaler
        .get_or_try_init(|| async {
            Ok(std::sync::Arc::new(
                koharu_upscaler::Upscaler::load(koharu_runtime::device().await?).await?,
            ))
        })
        .await
        .map_err(ApiError::internal)?
        .clone();
    let png = tokio::task::spawn_blocking(move || upscaler.upscale(&bytes))
        .await
        .map_err(|error| ApiError::internal(anyhow::anyhow!(error)))?
        .map_err(ApiError::internal)?;
    Ok(([(header::CONTENT_TYPE, "image/png")], png))
}
