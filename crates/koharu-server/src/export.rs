//! `POST /projects/current/export` — render the current project and return
//! the result: a single PNG, or a ZIP of PNGs (the extension feeds the bytes
//! back to the browser as a translated image).

use std::{collections::HashSet, io::Write as _, sync::Arc};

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

/// What every exported page's file is named by.
const EXTENSION: &str = "png";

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

/// A page's exported file, as the desktop app's folder export names them: the
/// page's own name, cleared of what a file name can't hold, or `number` when
/// no file named it, with `-1`, `-2`… on one an earlier page took.
fn page_file(number: &str, name: Option<&str>, taken: &mut HashSet<String>) -> String {
    let mut stem = name
        .map(sanitize_filename::sanitize)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| number.to_owned());
    // A name holds 255 bytes on Linux and macOS, and 255 UTF-16 units on
    // Windows, which never outnumber its bytes; this leaves room for the
    // suffix and the extension.
    stem.truncate(stem.floor_char_boundary(255 - 8 - EXTENSION.len()));
    let mut file = format!("{stem}.{EXTENSION}");
    let mut copy = 0;
    // Lowercased, as Windows and macOS compare names.
    while !taken.insert(file.to_lowercase()) {
        copy += 1;
        file = format!("{stem}-{copy}.{EXTENSION}");
    }
    file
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
    let pages = session
        .lock()
        .project()
        .pages()
        .map(|page| (page.id, page.name.clone()))
        .collect::<Vec<(PageId, Option<String>)>>();
    if pages.is_empty() {
        return Err(ApiError::bad_request("there are no pages to export"));
    }
    // The name each page's file takes: its own, or its number in the project
    // when no file named it, as the desktop app's folder export names them.
    let digits = pages.len().to_string().len().max(3);
    let mut taken = HashSet::new();
    let files = pages
        .iter()
        .enumerate()
        .map(|(index, (_, name))| {
            page_file(
                &format!("{:0digits$}", index + 1),
                name.as_deref(),
                &mut taken,
            )
        })
        .collect::<Vec<String>>();

    let ids = pages.iter().map(|(page, _)| *page).collect::<Vec<PageId>>();
    // A lone page is the download's file: the project's name when no file
    // named it.
    let stem = pages
        .first()
        .and_then(|(_, name)| name.as_deref())
        .map(sanitize_filename::sanitize)
        .filter(|stem| !stem.is_empty())
        .unwrap_or_else(|| name.clone());

    let renderer = app.renderer.clone();
    let encoded = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<Vec<u8>>> {
        ids.iter()
            .map(|&page| -> anyhow::Result<Vec<u8>> {
                let frame = renderer.render(&session.lock(), page)?;
                let image = frame.rasterize()?.image;
                let mut bytes = Vec::new();
                PngEncoder::new_with_quality(
                    &mut bytes,
                    CompressionType::Best,
                    FilterType::Adaptive,
                )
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
        return Ok(bytes_response("image/png", format!("{stem}.png"), bytes));
    }

    let zip_name = format!("{name}-rendered.zip");
    let zip = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<u8>> {
        let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (file, bytes) in files.into_iter().zip(encoded) {
            let options: zip::write::SimpleFileOptions = zip::write::FileOptions::default()
                .compression_method(zip::CompressionMethod::Stored)
                .large_file(false);
            archive.start_file(file, options)?;
            archive.write_all(&bytes)?;
        }
        Ok(archive.finish()?.into_inner())
    })
    .await
    .map_err(|error| ApiError::internal(anyhow::anyhow!(error)))?
    .map_err(|error| ApiError::internal(error))?;
    Ok(bytes_response("application/zip", zip_name, zip))
}
