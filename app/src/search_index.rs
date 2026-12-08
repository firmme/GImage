use gimage_catalog::{CatalogError, SearchMetadata};
use gimage_core::search::{Condition, SearchQuery};

use crate::core::{AppCore, FolderSession};

const PROPERTIES: i64 = 1;
const DIMENSIONS: i64 = 2;
const VIDEO: i64 = 4;

pub fn prepare(core: &AppCore, session: &FolderSession) -> Result<(), CatalogError> {
    let query = SearchQuery::parse(&session.filter.query);
    let mut fields = 0;
    let all = session.filter.search_all_text_fields;
    let properties = !query.keywords.is_empty()
        && (query.has_field("tag", all) || query.has_field("note", all))
        || query
            .conditions
            .iter()
            .any(|(_, item)| matches!(item, Condition::Rating(..)));
    if properties && cfg!(any(windows, target_os = "macos")) {
        fields |= PROPERTIES;
    }
    let dimensions = query
        .conditions
        .iter()
        .any(|(_, item)| matches!(item, Condition::Dimensions(..)));
    if dimensions {
        fields |= DIMENSIONS;
    }
    let video = dimensions
        || query
            .conditions
            .iter()
            .any(|(_, item)| matches!(item, Condition::Duration(..)));
    let video_fields = if video {
        fields & !DIMENSIONS | VIDEO
    } else {
        fields
    };
    if fields == 0 && video_fields == 0 {
        return Ok(());
    }

    let mut candidates = session.filter.clone();
    candidates.query = query
        .conditions
        .iter()
        .filter_map(|(range, item)| {
            matches!(
                item,
                Condition::Format(_)
                    | Condition::Size(..)
                    | Condition::Date(..)
                    | Condition::Favorite(_)
            )
            .then(|| &session.filter.query[range.clone()])
        })
        .collect::<Vec<_>>()
        .join(" ");
    let mut after = 0;
    while core.is_current(session.generation) {
        let batch = core.catalog_for(session).search_metadata_candidates(
            session.id,
            &candidates,
            after,
            fields,
            video_fields,
        )?;
        if batch.is_empty() {
            break;
        }
        for (image, needed) in batch {
            if !core.is_current(session.generation) {
                return Ok(());
            }
            after = image.id;
            let mut data = SearchMetadata::default();
            if needed & PROPERTIES != 0 {
                #[cfg(windows)]
                crate::native::search_properties(&image.path, &mut data);
                #[cfg(target_os = "macos")]
                crate::macos::search_properties(&image.path, &mut data);
            }
            if needed & VIDEO != 0
                && let Some(video) = crate::video::metadata(&image.path)
            {
                if let Some((width, height)) = video.dimensions {
                    (data.width, data.height) = (Some(width), Some(height));
                }
                data.duration_ms = video.duration_ms;
            }
            if needed & DIMENSIONS != 0 {
                let dimensions = match (image.width, image.height) {
                    (Some(width), Some(height)) if (5..=8).contains(&image.orientation) => {
                        Some((height, width))
                    }
                    (Some(width), Some(height)) => Some((width, height)),
                    _ => core
                        .engine
                        .probe(&image.path)
                        .ok()
                        .map(|info| info.oriented_size()),
                };
                if let Some((width, height)) = dimensions {
                    (data.width, data.height) = (Some(width), Some(height));
                }
            }
            core.catalog_for(session)
                .save_search_metadata(&image, needed, &data)?;
        }
    }
    Ok(())
}
