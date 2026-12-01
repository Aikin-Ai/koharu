//! `POST /projects/current/export` — render the current project and return
//! the result: a single PNG, or a ZIP of PNGs (the extension feeds the bytes
//! back to the browser as a translated image).

use std::{io::Write as _, sync::Arc};

use anyhow::Context as _;
use axum::{
    Json,
    body::Body,
    extract::State,
    http::{HeaderValue, StatusCode, header::CONTENT_DISPOSITION},
    response::Response,
};
use image::{
    ExtendedColorType, ImageEncoder as _,
    codecs::png::{CompressionType, FilterType, PngEncoder},
};
use koharu_scene::PageId;
use serde::Deserialize;

use crate::{ApiError, ApiResult, AppState};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExportRequest {
    format: String,
}

fn bytes_response(content_type: &str, filename: String, bytes: Vec<u8>) -> Response<Body> {
    let filename = filename.replace('"', "");
    Response::builder()
        .status(StatusCode::OK)
        .header(
            axum::http::header::CONTENT_TYPE,
            HeaderValue::from_str(content_type)
                .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
        )
        .header(
            CONTENT_DISPOSITION,
            HeaderValue::from_str(&format!("attachment; filename=\"{filename}\""))
                .unwrap_or_else(|_| HeaderValue::from_static("attachment")),
        )
        .body(Body::from(bytes))
        .expect("response parts are valid")
}

pub async fn export_current_project(
    State(app): State<Arc<AppState>>,
    Json(request): Json<ExportRequest>,
) -> ApiResult<Response<Body>> {
    if request.format != "rendered" {
        return Err(ApiError::bad_request(format!(
            "unsupported export format {:?}; the HTTP API supports \"rendered\"",
            request.format
        )));
    }
    let (name, session) = {
        let current = app.current.lock().await;
        let project = current
            .as_ref()
            .context("no project is open")
            .map_err(ApiError::bad_request)?;
        (project.name.clone(), Arc::clone(&project.session))
    };
    let pages = session.lock().project().pages().map(|page| page.id).collect::<Vec<PageId>>();
    if pages.is_empty() {
        return Err(ApiError::bad_request("there are no pages to export"));
    }

    let renderer = app.renderer.clone();
    let encoded = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<Vec<u8>>> {
        pages
            .iter()
            .map(|&page| -> anyhow::Result<Vec<u8>> {
                let frame = renderer.render(&session.lock(), page)?;
                let image = frame.rasterize()?.image;
                let mut bytes = Vec::new();
                PngEncoder::new_with_quality(&mut bytes, CompressionType::Best, FilterType::Adaptive)
                    .write_image(
                        image.as_raw(),
                        image.width(),
                        image.height(),
                        ExtendedColorType::Rgba8,
                    )?;
                Ok(bytes)
            })
            .collect()
    })
    .await
    .map_err(|error| ApiError::internal(anyhow::anyhow!(error)))?
    .map_err(|error| ApiError::internal(anyhow::anyhow!(error)))?;

    if encoded.len() == 1 {
        let bytes = encoded.into_iter().next().expect("checked above");
        return Ok(bytes_response("image/png", format!("{name}.png"), bytes));
    }

    let zip_name = format!("{name}-rendered.zip");
    let zip = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<u8>> {
        let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let width = encoded.len().to_string().len().max(4);
        for (index, bytes) in encoded.into_iter().enumerate() {
            let options: zip::write::SimpleFileOptions = zip::write::FileOptions::default()
                .compression_method(zip::CompressionMethod::Stored)
                .large_file(false);
            archive.start_file(format!("{index:0width$}_{name}.png"), options)?;
            archive.write_all(&bytes)?;
        }
        Ok(archive.finish()?.into_inner())
    })
    .await
    .map_err(|error| ApiError::internal(anyhow::anyhow!(error)))?
    .map_err(|error| ApiError::internal(error))?;
    Ok(bytes_response("application/zip", zip_name, zip))
}
