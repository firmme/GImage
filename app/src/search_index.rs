use gimage_catalog::{
    CatalogError, SEARCH_FIELD_DIMENSIONS, SEARCH_FIELD_PROPERTIES, SEARCH_FIELD_VIDEO,
    SearchMetadata,
};
use gimage_core::search::{Condition, SearchQuery};

use crate::core::{AppCore, FolderSession};

pub fn prepare(core: &AppCore, session: &FolderSession) -> Result<(), CatalogError> {
    let query = SearchQuery::parse(&session.filter.query);
    let mut fields = 0;
    let all = session.filter.search_all_text_fields;
    let keyword_needs_properties =
        !query.keywords.is_empty() && (query.has_field("tag", all) || query.has_field("note", all));
    let properties = keyword_needs_properties
        || query
            .conditions
            .iter()
            .any(|(_, item)| matches!(item, Condition::Rating(..)));
    if properties && cfg!(any(windows, target_os = "macos")) {
        fields |= SEARCH_FIELD_PROPERTIES;
    }
    let dimensions = query
        .conditions
        .iter()
        .any(|(_, item)| matches!(item, Condition::Dimensions(..)));
    if dimensions {
        fields |= SEARCH_FIELD_DIMENSIONS;
    }
    let video = dimensions
        || query
            .conditions
            .iter()
            .any(|(_, item)| matches!(item, Condition::Duration(..)));
    let video_fields = if video {
        fields & !SEARCH_FIELD_DIMENSIONS | SEARCH_FIELD_VIDEO
    } else {
        fields
    };
    if fields == 0 && video_fields == 0 {
        return Ok(());
    }

    let mut candidates = session.filter.clone();
    let mut parts: Vec<String> = Vec::new();
    // When keywords only target filename/folder/path/extension, preserve them
    // so SQLite pre-filters candidates before probing slow file properties.
    if !keyword_needs_properties {
        for word in &query.keywords {
            if word.chars().any(char::is_whitespace) {
                parts.push(format!("\"{word}\""));
            } else {
                parts.push(word.clone());
            }
        }
    }
    for (range, item) in &query.conditions {
        let keep = matches!(
            item,
            Condition::Format(_)
                | Condition::Size(..)
                | Condition::Date(..)
                | Condition::Favorite(_)
        ) || (!keyword_needs_properties && matches!(item, Condition::Fields(_)));
        if keep {
            parts.push(session.filter.query[range.clone()].to_owned());
        }
    }
    candidates.query = parts.join(" ");

    let mut after = 0;
    while core.is_current(session.generation) {
        let batch = core.read_catalog_for(session).search_metadata_candidates(
            session.id,
            &candidates,
            after,
            fields,
            video_fields,
        )?;
        if batch.is_empty() {
            break;
        }
        #[cfg(windows)]
        let prop_probe = (fields & SEARCH_FIELD_PROPERTIES != 0
            || video_fields & SEARCH_FIELD_PROPERTIES != 0)
            .then(crate::native::PropertyProbe::new)
            .flatten();

        let mut updates = Vec::with_capacity(batch.len());
        for (image, needed) in batch {
            if !core.is_current(session.generation) {
                if !updates.is_empty() {
                    let _ = core.catalog_for(session).save_search_metadata_batch(&updates);
                }
                return Ok(());
            }
            after = image.id;
            let mut data = SearchMetadata::default();
            let mut succeeded = 0;
            if needed & SEARCH_FIELD_PROPERTIES != 0 {
                #[cfg(windows)]
                let ok = prop_probe
                    .as_ref()
                    .is_some_and(|probe| probe.search_properties(&image.path, &mut data));
                #[cfg(target_os = "macos")]
                let ok = crate::macos::search_properties(&image.path, &mut data);
                #[cfg(not(any(windows, target_os = "macos")))]
                let ok = false;
                if ok {
                    succeeded |= SEARCH_FIELD_PROPERTIES;
                }
            }
            if needed & SEARCH_FIELD_VIDEO != 0
                && let Some(video) = crate::video::metadata(&image.path)
            {
                if let Some((width, height)) = video.dimensions {
                    (data.width, data.height) = (Some(width), Some(height));
                }
                data.duration_ms = video.duration_ms;
                succeeded |= SEARCH_FIELD_VIDEO;
            }
            if needed & SEARCH_FIELD_DIMENSIONS != 0 {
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
                    succeeded |= SEARCH_FIELD_DIMENSIONS;
                }
            }
            if succeeded != 0 {
                updates.push((image, succeeded, data));
            }
        }
        if !updates.is_empty() {
            core.catalog_for(session).save_search_metadata_batch(&updates)?;
        }
    }
    Ok(())
}
