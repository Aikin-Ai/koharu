//! Page byte-ingress routes.
//!
//! - `POST /pages` — multipart: create pages from uploaded image files.
//!   Field `replace` (`"true"`) clears the project's existing pages first.
//!   Field `file` (repeatable; `files` accepted as an alias) carries images.
//!   Each image becomes a page whose size is the image's and whose background
//!   is the imported file, exactly like the desktop app's import.

use std::io::Cursor;

use anyhow::Context as _;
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

fn decode_dimensions(bytes: &[u8], index: usize) -> ApiResult<()> {
    let reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|error| {
            ApiError::bad_request(format!("could not read an image: {error}"))
        })?;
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

// ---------------------------------------------------------------------------
// POST /pages — create pages from uploaded image files
// ---------------------------------------------------------------------------
pub async fn create_pages(
    State(app): State<std::sync::Arc<AppState>>,
    mut multipart: Multipart,
) -> ApiResult<Json<CreatePagesResponse>> {
    let mut replace = false;
    let mut uploads: Vec<Vec<u8>> = Vec::new();
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|error| ApiError::bad_request(format!("malformed multipart body: {error}")))?
    {
        match field.name() {
            Some("replace") => {
                let value = field
                    .text()
                    .await
                    .map_err(|error| ApiError::bad_request(format!("invalid `replace`: {error}")))?;
                replace = value.eq_ignore_ascii_case("true");
            }
            Some("file") | Some("files") => {
                let bytes = field
                    .bytes()
                    .await
                    .map_err(|error| ApiError::bad_request(format!("invalid upload: {error}")))?;
                uploads.push(bytes.to_vec());
            }
            _ => {}
        }
    }
    if uploads.is_empty() {
        return Err(ApiError::bad_request("no image files were uploaded"));
    }
    for (index, bytes) in uploads.iter().enumerate() {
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
                ops.push(Op::RemovePage { page: (*page).into() });
            }
        }
        let mut index = if replace { 0 } else { existing.len() };
        for bytes in &uploads {
            ops.push(Op::AddFile {
                bytes: bytes.clone(),
            });
            ops.push(Op::AddPage {
                id: None,
                index,
                size: None,
                background: Some(Hash::of(bytes)),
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
