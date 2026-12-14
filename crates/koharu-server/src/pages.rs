//! Page byte-ingress routes.
//!
//! - `POST /pages` — multipart: create pages from uploaded image files.
//!   Field `replace` (`"true"`) clears the project's existing pages first.
//!   Field `file` (repeatable) carries images.
//!   Each image becomes a page whose size is the image's and whose background
//!   is the imported file, named after the file, exactly like the desktop
//!   app's import.

use std::io::Cursor;

use anyhow::Context as _;
use avif_decode::Image as Avif;
use axum::{
    Json,
    extract::{Multipart, State},
};
use koharu_scene::{Edit, Hash, Op, PageId};
use serde::Serialize;

use crate::{ApiError, ApiResult, AppState};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatePagesResponse {
    pub pages: Vec<PageId>,
}

/// The name a page takes from the file it was made from: its stem, as the
/// desktop app's import gives it. A browser may send a whole path.
fn page_name(file: &str) -> Option<String> {
    let name = file.rsplit(['/', '\\']).next()?;
    let stem = std::path::Path::new(name).file_stem()?.to_string_lossy();
    (!stem.trim().is_empty()).then(|| stem.trim().to_owned())
}

fn decode_dimensions(bytes: &[u8], index: usize) -> ApiResult<()> {
    let reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|error| ApiError::bad_request(format!("could not read an image: {error}")))?;
    reader
        .format()
        .context("the uploaded file is not a supported image format")
        .map_err(ApiError::bad_request)?;
    let (width, height) = reader
        .into_dimensions()
        .map_err(|error| ApiError::bad_request(format!("could not decode an image: {error}")))?;
    if width == 0 || height == 0 {
        return Err(ApiError::bad_request(format!(
            "uploaded image #{index} is empty"
        )));
    }
    Ok(())
}

/// Rows of pixels as `image` lays them out: their samples, no padding.
fn samples<'a, P: bytemuck::Pod, S: bytemuck::Pod>(rows: impl Iterator<Item = &'a [P]>) -> Vec<S> {
    rows.flat_map(|row| bytemuck::cast_slice::<P, S>(row).iter().copied())
        .collect()
}

fn buf<'a, C: image::Pixel<Subpixel = S>, P: bytemuck::Pod, S: bytemuck::Pod>(
    rows: impl Iterator<Item = &'a [P]>,
    width: usize,
    height: usize,
) -> ApiResult<image::ImageBuffer<C, Vec<S>>> {
    image::ImageBuffer::from_raw(width as u32, height as u32, samples(rows))
        .ok_or_else(|| ApiError::bad_request("AVIF pixel buffer mismatch"))
}

/// The `image` crate has no AVIF decoder, so decode AVIF with avif-decode
/// (as the desktop app does) and re-encode as PNG, keeping stored pages and
/// every downstream step on one format.
fn avif_to_png(bytes: &[u8]) -> ApiResult<Vec<u8>> {
    let image = avif_decode::Decoder::from_avif(bytes)
        .and_then(avif_decode::Decoder::to_image)
        .map_err(|error| ApiError::bad_request(format!("could not decode AVIF: {error}")))?;
    let decoded = match &image {
        Avif::Rgb8(i) => image::DynamicImage::ImageRgb8(buf(i.rows(), i.width(), i.height())?),
        Avif::Rgb16(i) => image::DynamicImage::ImageRgb16(buf(i.rows(), i.width(), i.height())?),
        Avif::Rgba8(i) => image::DynamicImage::ImageRgba8(buf(i.rows(), i.width(), i.height())?),
        Avif::Rgba16(i) => image::DynamicImage::ImageRgba16(buf(i.rows(), i.width(), i.height())?),
        Avif::Gray8(i) => image::DynamicImage::ImageLuma8(buf(i.rows(), i.width(), i.height())?),
        Avif::Gray16(i) => image::DynamicImage::ImageLuma16(buf(i.rows(), i.width(), i.height())?),
    };
    let mut png = Vec::new();
    decoded
        .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|error| ApiError::bad_request(format!("could not encode AVIF as PNG: {error}")))?;
    Ok(png)
}

// ---------------------------------------------------------------------------
// POST /pages — create pages from uploaded image files
// ---------------------------------------------------------------------------
pub async fn create_pages(
    State(app): State<std::sync::Arc<AppState>>,
    mut multipart: Multipart,
) -> ApiResult<Json<CreatePagesResponse>> {
    let mut replace = false;
    let mut uploads: Vec<(Vec<u8>, Option<String>)> = Vec::new();
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|error| ApiError::bad_request(format!("malformed multipart body: {error}")))?
    {
        match field.name() {
            Some("replace") => {
                let value = field.text().await.map_err(|error| {
                    ApiError::bad_request(format!("invalid `replace`: {error}"))
                })?;
                replace = value.eq_ignore_ascii_case("true");
            }
            Some("file") => {
                let name = field.file_name().and_then(page_name);
                let bytes = field
                    .bytes()
                    .await
                    .map_err(|error| ApiError::bad_request(format!("invalid upload: {error}")))?;
                let mut bytes = bytes.to_vec();
                let is_avif = image::ImageReader::new(Cursor::new(&bytes))
                    .with_guessed_format()
                    .ok()
                    .and_then(|reader| reader.format())
                    == Some(image::ImageFormat::Avif);
                if is_avif {
                    bytes = avif_to_png(&bytes)?;
                }
                uploads.push((bytes, name));
            }
            _ => {}
        }
    }
    if uploads.is_empty() {
        return Err(ApiError::bad_request("no image files were uploaded"));
    }
    for (index, (bytes, _)) in uploads.iter().enumerate() {
        decode_dimensions(bytes, index)?;
    }

    let session = {
        let current = app.current.lock().await;
        current
            .as_ref()
            .context("no project is open")
            .map_err(ApiError::bad_request)?
            .session
            .clone()
    };
    let pages = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<PageId>> {
        let mut session = session.lock();
        let existing = session
            .project()
            .pages()
            .map(|page| page.id)
            .collect::<Vec<PageId>>();
        let mut ops = Vec::with_capacity(uploads.len() * 2 + existing.len());
        if replace {
            for page in &existing {
                ops.push(Op::RemovePage {
                    page: (*page).into(),
                });
            }
        }
        let mut index = if replace { 0 } else { existing.len() };
        for (bytes, name) in &uploads {
            ops.push(Op::AddFile {
                bytes: bytes.clone(),
            });
            ops.push(Op::AddPage {
                id: None,
                index,
                size: None,
                background: Some(Hash::of(bytes)),
                region: None,
                name: name.clone(),
            });
            index += 1;
        }
        let change = session.apply(Edit {
            label: "import pages".to_owned(),
            ops,
        })?;
        Ok(change.pages.added)
    })
    .await
    .map_err(|error| ApiError::internal(anyhow::anyhow!(error)))?
    .map_err(|error| ApiError::internal(anyhow::anyhow!(error)))?;
    tracing::info!(pages = pages.len(), replace, "imported page(s)");
    Ok(Json(CreatePagesResponse { pages }))
}
