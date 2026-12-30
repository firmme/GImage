use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use gimage_core::{
    EditParams, EditSession, ImageFilter, ImageFormat, ImageInfo, ImageMeta, SortDirection,
    SortKey, SortSpec,
};
use gimage_core::search::{Condition, SearchQuery};
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};

use crate::CatalogError;
use crate::scan::{ScanOutput, ScannedFile};

/// Bumped whenever `SCHEMA_SQL` changes; stored in `PRAGMA user_version`.
pub const SCHEMA_VERSION: i64 = 6;

pub const SEARCH_FIELD_PROPERTIES: i64 = 1;
pub const SEARCH_FIELD_DIMENSIONS: i64 = 2;
pub const SEARCH_FIELD_VIDEO: i64 = 4;

const IMAGE_COLUMNS: &str = "id, canonical_path, file_name, file_size, mtime_ns, width, height, \
                             format, orientation, favorite, missing";

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS folders (
    id            INTEGER PRIMARY KEY,
    canonical_path TEXT NOT NULL UNIQUE,
    last_scan_at  INTEGER
);

CREATE TABLE IF NOT EXISTS images (
    id             INTEGER PRIMARY KEY,
    folder_id      INTEGER NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
    canonical_path TEXT NOT NULL UNIQUE,
    file_name      TEXT NOT NULL,
    file_size      INTEGER NOT NULL,
    mtime_ns       INTEGER NOT NULL,
    width          INTEGER,
    height         INTEGER,
    format         TEXT NOT NULL,
    orientation    INTEGER NOT NULL DEFAULT 1,
    favorite       INTEGER NOT NULL DEFAULT 0,
    indexed_at     INTEGER NOT NULL,
    missing        INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX IF NOT EXISTS idx_images_folder_id ON images(folder_id);
CREATE INDEX IF NOT EXISTS idx_images_mtime_ns ON images(mtime_ns);
CREATE INDEX IF NOT EXISTS idx_images_format ON images(format);
CREATE INDEX IF NOT EXISTS idx_images_favorite ON images(favorite);

CREATE TABLE IF NOT EXISTS tags (
    id   INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE
);

CREATE TABLE IF NOT EXISTS image_tags (
    image_id INTEGER NOT NULL REFERENCES images(id) ON DELETE CASCADE,
    tag_id   INTEGER NOT NULL REFERENCES tags(id) ON DELETE CASCADE,
    PRIMARY KEY (image_id, tag_id)
);

CREATE INDEX IF NOT EXISTS idx_image_tags_tag_id ON image_tags(tag_id);

CREATE TABLE IF NOT EXISTS edit_sessions (
    image_id    INTEGER PRIMARY KEY REFERENCES images(id) ON DELETE CASCADE,
    params_json TEXT NOT NULL,
    version     INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL
);
"#;

const FOLDER_MEMBERSHIP_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS folder_images (
    folder_id INTEGER NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
    image_id INTEGER NOT NULL REFERENCES images(id) ON DELETE CASCADE ON UPDATE CASCADE,
    missing INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (folder_id, image_id)
);
CREATE INDEX IF NOT EXISTS idx_folder_images_image ON folder_images(image_id);
INSERT OR IGNORE INTO folder_images (folder_id, image_id, missing)
    SELECT folder_id, id, missing FROM images;
"#;

const SEARCH_METADATA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS search_metadata (
    image_id INTEGER PRIMARY KEY REFERENCES images(id) ON DELETE CASCADE ON UPDATE CASCADE,
    file_size INTEGER NOT NULL,
    mtime_ns INTEGER NOT NULL,
    fields INTEGER NOT NULL,
    tags TEXT,
    note TEXT,
    rating INTEGER,
    width INTEGER,
    height INTEGER,
    duration_ms INTEGER
);
"#;

const V6_INDEXES_SQL: &str = r#"
CREATE INDEX IF NOT EXISTS idx_folder_images_active ON folder_images(folder_id, missing, image_id);
CREATE INDEX IF NOT EXISTS idx_images_name_nocase ON images(file_name COLLATE NOCASE, id);
CREATE INDEX IF NOT EXISTS idx_images_size ON images(file_size, id);
CREATE INDEX IF NOT EXISTS idx_images_format_nocase ON images(format COLLATE NOCASE, id);
"#;

const CURRENT_METADATA: &str = "image_id = images.id AND search_metadata.file_size = images.file_size
    AND search_metadata.mtime_ns = images.mtime_ns";

#[derive(Default)]
pub struct SearchMetadata {
    pub tags: Option<String>,
    pub note: Option<String>,
    pub rating: Option<i64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub duration_ms: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderRecord {
    pub id: i64,
    pub path: PathBuf,
    pub last_scan_at_ms: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncSummary {
    pub added: u32,
    pub updated: u32,
    pub removed: u32,
}

#[derive(Clone, Debug, Default)]
pub struct QueryPage {
    pub items: Vec<ImageMeta>,
    pub total: u64,
}

#[derive(Clone, Debug, Default)]
pub struct DbStats {
    pub images: u64,
    pub folders: u64,
    pub favorites: u64,
    pub db_bytes: u64,
}

/// SQLite-backed index. Cheap queries only; never stores image bytes.
#[derive(Debug)]
pub struct Catalog {
    conn: rusqlite::Connection,
    temporary_file_list: bool,
}

impl Catalog {
    /// Opens (creating if needed) the catalog, enables WAL and applies
    /// migrations idempotently.
    pub fn open(path: &Path) -> Result<Self, CatalogError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let mut conn = Connection::open(path)?;
        configure(&conn)?;
        migrate(&mut conn)?;
        Ok(Self { conn, temporary_file_list: false })
    }

    /// Opens a read-only WAL connection so UI/page queries never block behind
    /// background scan transactions.
    pub fn open_reader(path: &Path) -> Result<Self, CatalogError> {
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
            | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(path, flags)?;
        register_functions(&conn)?;
        conn.pragma_update(None, "query_only", 1i64)?;
        conn.pragma_update(None, "temp_store", 2i64)?;
        conn.pragma_update(None, "busy_timeout", 5_000i64)?;
        Ok(Self { conn, temporary_file_list: false })
    }

    /// In-memory database for tests.
    pub fn open_in_memory() -> Result<Self, CatalogError> {
        let mut conn = Connection::open_in_memory()?;
        configure(&conn)?;
        migrate(&mut conn)?;
        Ok(Self { conn, temporary_file_list: false })
    }

    pub fn from_file_list(files: Vec<ScannedFile>, image_id_offset: i64) -> Result<(Self, i64), CatalogError> {
        let root = files.first().and_then(|file| file.path.parent())
            .ok_or_else(|| CatalogError::InvalidPath("没有可浏览的图片".into()))?;
        let root = root.to_owned();
        Self::from_file_list_at(&root, files, image_id_offset)
    }

    pub fn from_file_list_at(root: &Path, files: Vec<ScannedFile>, image_id_offset: i64) -> Result<(Self, i64), CatalogError> {
        let mut catalog = Self::open_in_memory()?;
        let folder = catalog.upsert_folder(root)?;
        catalog.sync_scan(folder, &ScanOutput { files, ..ScanOutput::default() })?;
        catalog.conn.execute("UPDATE images SET id = id + ?1", [image_id_offset])?;
        catalog.temporary_file_list = true;
        Ok((catalog, folder))
    }

    pub fn upsert_folder(&self, path: &Path) -> Result<i64, CatalogError> {
        let canonical = fs::canonicalize(path).map_err(|_| {
            CatalogError::InvalidPath(format!("不是可访问的文件夹：{}", path.display()))
        })?;
        if !canonical.is_dir() {
            return Err(CatalogError::InvalidPath(format!(
                "不是文件夹：{}",
                path.display()
            )));
        }
        let canonical_path = path_to_string(&canonical)?;
        self.conn.execute(
            "INSERT OR IGNORE INTO folders (canonical_path) VALUES (?1)",
            params![canonical_path],
        )?;
        let id = self.conn.query_row(
            "SELECT id FROM folders WHERE canonical_path = ?1",
            params![canonical_path],
            |row| row.get(0),
        )?;
        Ok(id)
    }

    pub fn touch_folder_scan(&self, folder_id: i64) -> Result<(), CatalogError> {
        self.conn
            .prepare_cached("UPDATE folders SET last_scan_at = ?1 WHERE id = ?2")?
            .execute(params![now_ms(), folder_id])?;
        Ok(())
    }

    pub fn folder_last_scan_age(&self, folder_id: i64) -> Result<Option<std::time::Duration>, CatalogError> {
        let last_scan: Option<i64> = self
            .conn
            .prepare_cached("SELECT last_scan_at FROM folders WHERE id = ?1")?
            .query_row(params![folder_id], |row| row.get(0))
            .optional()?
            .flatten();
        let Some(last_scan) = last_scan else {
            return Ok(None);
        };
        let elapsed_ms = now_ms().saturating_sub(last_scan).max(0) as u64;
        Ok(Some(std::time::Duration::from_millis(elapsed_ms)))
    }

    pub fn touch_folder_open(&self, folder_id: i64) -> Result<(), CatalogError> {
        self.conn
            .prepare_cached("UPDATE folders SET last_opened_at = ?1 WHERE id = ?2")?
            .execute(params![now_ms(), folder_id])?;
        Ok(())
    }

    pub fn list_folders(&self) -> Result<Vec<FolderRecord>, CatalogError> {
        self.folder_records("ORDER BY canonical_path COLLATE NOCASE")
    }

    pub fn clear_recent_folders(&self) -> Result<(), CatalogError> {
        self.conn.execute("UPDATE folders SET last_opened_at = NULL WHERE last_opened_at IS NOT NULL", [])?;
        Ok(())
    }

    pub fn recent_folders(&self) -> Result<Vec<FolderRecord>, CatalogError> {
        self.folder_records("WHERE last_opened_at IS NOT NULL ORDER BY last_opened_at DESC, id DESC")
    }

    fn folder_records(&self, ordering: &str) -> Result<Vec<FolderRecord>, CatalogError> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT id, canonical_path, COALESCE(last_scan_at, 0) FROM folders {ordering}"
        ))?;
        let rows = stmt.query_map([], |row| {
            let path: String = row.get(1)?;
            Ok(FolderRecord {
                id: row.get(0)?,
                path: PathBuf::from(path),
                last_scan_at_ms: row.get(2)?,
            })
        })?;
        let mut folders = Vec::new();
        for row in rows {
            folders.push(row?);
        }
        Ok(folders)
    }

    /// Diff the scan against the index: insert new, refresh changed mtime/size,
    /// mark removed paths as missing (do not delete rows; edit params survive).
    pub fn sync_folder(
        &mut self,
        folder_id: i64,
        files: &[ScannedFile],
    ) -> Result<SyncSummary, CatalogError> {
        self.sync_files(folder_id, files, Some(&[]), None)
    }

    /// Reconcile observed paths, preserving unseen entries under unreadable
    /// paths or from a walk that stopped before visiting the full scope.
    pub fn sync_scan(
        &mut self,
        folder_id: i64,
        output: &ScanOutput,
    ) -> Result<SyncSummary, CatalogError> {
        let unreadable = (!output.canceled && !output.truncated)
            .then_some(output.unreadable.as_slice());
        self.sync_files(folder_id, &output.files, unreadable, output.scope.as_ref())
    }

    fn sync_files(
        &mut self,
        folder_id: i64,
        files: &[ScannedFile],
        unreadable: Option<&[PathBuf]>,
        scope: Option<&(PathBuf, usize)>,
    ) -> Result<SyncSummary, CatalogError> {
        let now = now_ms();
        let tx = self.conn.transaction()?;

        // Snapshot this folder once, keyed by path; both the update decision and
        // the removal pass are then pure in-memory work.
        let mut existing: HashMap<String, ExistingRow> = HashMap::with_capacity(files.len());
        {
            let mut stmt = tx.prepare(
                "SELECT i.id, i.canonical_path, i.file_name, i.file_size, i.mtime_ns, i.format, \
                 i.missing, fi.missing \
                 FROM images i JOIN folder_images fi ON fi.image_id = i.id \
                 WHERE fi.folder_id = ?1",
            )?;
            let rows = stmt.query_map(params![folder_id], |row| {
                let path: String = row.get(1)?;
                let state = ExistingRow {
                    id: row.get(0)?,
                    file_name: row.get(2)?,
                    file_size: row.get(3)?,
                    mtime_ns: row.get(4)?,
                    format: row.get(5)?,
                    image_missing: row.get::<_, i64>(6)? != 0,
                    folder_missing: row.get::<_, i64>(7)? != 0,
                };
                Ok((path, state))
            })?;
            for row in rows {
                let (path, state) = row?;
                existing.insert(path, state);
            }
        }

        let mut summary = SyncSummary::default();
        let mut seen: HashSet<&str> = HashSet::with_capacity(files.len());
        {
            let mut insert_stmt = tx.prepare(
                "INSERT INTO images \
                 (folder_id, canonical_path, file_name, file_size, mtime_ns, format, indexed_at, missing) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0) \
                 ON CONFLICT(canonical_path) DO UPDATE SET \
                     file_name = excluded.file_name, \
                     file_size = excluded.file_size, \
                     mtime_ns = excluded.mtime_ns, \
                     format = excluded.format, \
                     width = CASE WHEN images.file_size = excluded.file_size AND images.mtime_ns = excluded.mtime_ns THEN images.width END,
                     height = CASE WHEN images.file_size = excluded.file_size AND images.mtime_ns = excluded.mtime_ns THEN images.height END,
                     orientation = CASE WHEN images.file_size = excluded.file_size AND images.mtime_ns = excluded.mtime_ns THEN images.orientation ELSE 1 END,
                     indexed_at = excluded.indexed_at, \
                     missing = 0 RETURNING id",
            )?;
            let mut update_stmt = tx.prepare(
                "UPDATE images SET file_name = ?1, file_size = ?2, mtime_ns = ?3, \
                 width = CASE WHEN file_size = ?2 AND mtime_ns = ?3 THEN width END,
                 height = CASE WHEN file_size = ?2 AND mtime_ns = ?3 THEN height END,
                 orientation = CASE WHEN file_size = ?2 AND mtime_ns = ?3 THEN orientation ELSE 1 END,
                 format = ?4, missing = 0 WHERE id = ?5",
            )?;

            let mut membership = tx.prepare(
                "INSERT INTO folder_images (folder_id, image_id) VALUES (?1, ?2)
                 ON CONFLICT(folder_id, image_id) DO UPDATE SET missing = 0 WHERE missing != 0",
            )?;
            for file in files {
                let path = file.path.to_str().ok_or_else(|| {
                    CatalogError::InvalidPath(format!(
                        "无法索引非 UTF-8 路径：{}",
                        file.path.display()
                    ))
                })?;
                // A malformed scan can repeat a path; index it once.
                if !seen.insert(path) {
                    continue;
                }
                let file_name = file
                    .path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .ok_or_else(|| {
                        CatalogError::InvalidPath(format!(
                            "无法索引缺少文件名的路径：{}",
                            file.path.display()
                        ))
                    })?;
                let file_size = i64::try_from(file.size_bytes).unwrap_or(i64::MAX);
                let format = file.format.as_str();

                let (image_id, needs_membership) = match existing.get(path) {
                    Some(current) => {
                        let changed = current.image_missing
                            || current.folder_missing
                            || current.file_name != file_name
                            || current.file_size != file_size
                            || current.mtime_ns != file.modified_ns
                            || current.format != format;
                        if changed {
                            update_stmt.execute(params![
                                file_name,
                                file_size,
                                file.modified_ns,
                                format,
                                current.id
                            ])?;
                            summary.updated = summary.updated.saturating_add(1);
                        }
                        (current.id, current.folder_missing)
                    }
                    None => {
                        let id = insert_stmt.query_row(params![
                            folder_id,
                            path,
                            file_name,
                            file_size,
                            file.modified_ns,
                            format,
                            now
                        ], |row| row.get::<_, i64>(0))?;
                        summary.added = summary.added.saturating_add(1);
                        (id, true)
                    }
                };
                if needs_membership {
                    membership.execute(params![folder_id, image_id])?;
                }
            }
        }

        if let Some(unreadable) = unreadable {
            let unreadable: HashSet<&Path> = unreadable.iter().map(PathBuf::as_path).collect();
            let mut remove_stmt = tx.prepare(
                "UPDATE folder_images SET missing = 1 WHERE folder_id = ?1 AND image_id = ?2 AND missing = 0",
            )?;
            let mut mark_asset_missing = tx.prepare(
                "UPDATE images SET missing = 1 WHERE id = ?1 AND NOT EXISTS
                    (SELECT 1 FROM folder_images WHERE image_id = ?1 AND missing = 0)",
            )?;
            for (path, current) in &existing {
                if let Some((root, depth)) = scope
                    && !Path::new(path).strip_prefix(root)
                        .is_ok_and(|relative| relative.components().count().saturating_sub(1) <= *depth)
                {
                    continue;
                }
                if !seen.contains(path.as_str())
                    && (unreadable.is_empty() || !Path::new(path).ancestors().any(|entry| unreadable.contains(entry)))
                    && remove_stmt.execute(params![folder_id, current.id])? > 0 {
                    mark_asset_missing.execute([current.id])?;
                    summary.removed = summary.removed.saturating_add(1);
                }
            }
        }

        tx.commit()?;
        Ok(summary)
    }

    /// Preserve asset identities across successful filesystem renames and moves.
    pub fn remap_path(&mut self, source: &Path, destination: &Path) -> Result<(), CatalogError> {
        self.remap_paths(&[(source.to_owned(), destination.to_owned())])
    }

    /// Batch version of [`remap_path`] executing all moves in one transaction
    /// using index-backed prefix range lookups.
    pub fn remap_paths(&mut self, moves: &[(PathBuf, PathBuf)]) -> Result<(), CatalogError> {
        if moves.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        for (source, destination) in moves {
            let source_text = path_to_string(source)?;
            let destination_text = path_to_string(destination)?;
            if source_text == destination_text {
                continue;
            }
            let (lower, upper) = path_prefix_range(&source_text);
            let paths = |table| -> Result<Vec<(i64, String)>, CatalogError> {
                let mut stmt = tx.prepare_cached(&format!(
                    "SELECT id, canonical_path FROM {table} WHERE canonical_path = ?1 OR (canonical_path >= ?2 AND canonical_path < ?3)"
                ))?;
                let rows = stmt.query_map(params![source_text, lower, upper], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            };
            for (id, old) in paths("folders")? {
                let Ok(relative) = Path::new(&old).strip_prefix(source) else { continue };
                let new = if relative.as_os_str().is_empty() { destination.to_owned() } else { destination.join(relative) };
                let new = path_to_string(&new)?;
                let collision = tx.prepare_cached(
                    "SELECT id FROM folders WHERE canonical_path = ?1 AND id != ?2",
                )?.query_row(params![new, id], |row| row.get::<_, i64>(0)).optional()?;
                if let Some(collision) = collision {
                    tx.execute(
                        "UPDATE folders AS target SET last_opened_at = source.last_opened_at
                         FROM folders AS source
                         WHERE target.id = ?1 AND source.id = ?2 AND source.last_opened_at IS NOT NULL
                           AND (target.last_opened_at IS NULL OR source.last_opened_at > target.last_opened_at)",
                        params![collision, id],
                    )?;
                    tx.execute(
                        "INSERT OR IGNORE INTO folder_images (folder_id, image_id, missing)
                         SELECT ?1, image_id, missing FROM folder_images WHERE folder_id = ?2",
                        params![collision, id],
                    )?;
                    tx.execute("UPDATE images SET folder_id = ?1 WHERE folder_id = ?2", params![collision, id])?;
                    tx.execute("DELETE FROM folders WHERE id = ?1", [id])?;
                } else {
                    tx.execute("UPDATE folders SET canonical_path = ?1 WHERE id = ?2", params![new, id])?;
                }
            }
            let known_folders: Vec<(i64, PathBuf)> = if self.temporary_file_list {
                Vec::new()
            } else {
                let mut stmt = tx.prepare_cached("SELECT id, canonical_path FROM folders")?;
                let rows = stmt.query_map([], |row| {
                    Ok((row.get::<_, i64>(0)?, PathBuf::from(row.get::<_, String>(1)?)))
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };
            for (id, old) in paths("images")? {
                let Ok(relative) = Path::new(&old).strip_prefix(source) else { continue };
                let new_path = if relative.as_os_str().is_empty() { destination.to_owned() } else { destination.join(relative) };
                let name = new_path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
                let format = (Path::new(&old).extension() != new_path.extension())
                    .then(|| ImageFormat::from_media_path(&new_path)).flatten()
                    .map(|format| format.as_str().to_owned());
                let new = path_to_string(&new_path)?;
                let collision = tx.prepare_cached(
                    "SELECT id FROM images WHERE canonical_path = ?1 AND id != ?2",
                )?.query_row(params![new, id], |row| row.get::<_, i64>(0)).optional()?;
                if let Some(collision) = collision {
                    tx.execute(
                        "INSERT OR IGNORE INTO folder_images (folder_id, image_id, missing)
                         SELECT folder_id, ?1, missing FROM folder_images WHERE image_id = ?2",
                        params![id, collision],
                    )?;
                    tx.execute("DELETE FROM images WHERE id = ?1", [collision])?;
                }
                let best_folder = if self.temporary_file_list {
                    None
                } else {
                    known_folders
                        .iter()
                        .filter(|(_, root)| new_path.starts_with(root))
                        .max_by_key(|(_, root)| root.as_os_str().len())
                        .map(|(root_id, _)| *root_id)
                };
                tx.prepare_cached(
                    "UPDATE images SET canonical_path = ?1, file_name = ?2, missing = 0,
                     format = COALESCE(?4, format), folder_id = COALESCE(?5, folder_id) WHERE id = ?3",
                )?.execute(params![new, name, id, format, best_folder])?;
                tx.prepare_cached("UPDATE folder_images SET missing = 0 WHERE image_id = ?1")?
                    .execute([id])?;
                if self.temporary_file_list { continue; }
                // Remove memberships for roots that no longer contain the moved asset,
                // and add memberships for registered roots that now contain it.
                let mut roots = tx.prepare_cached(
                    "SELECT folders.id, canonical_path FROM folders
                     JOIN folder_images ON folder_images.folder_id = folders.id WHERE image_id = ?1",
                )?;
                let existing_roots = roots.query_map([id], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })?.collect::<rusqlite::Result<Vec<_>>>()?;
                drop(roots);
                for (root_id, root) in existing_roots {
                    if !new_path.starts_with(Path::new(&root)) {
                        tx.prepare_cached("DELETE FROM folder_images WHERE folder_id = ?1 AND image_id = ?2")?
                            .execute(params![root_id, id])?;
                    }
                }
                let mut add_membership = tx.prepare_cached(
                    "INSERT INTO folder_images (folder_id, image_id, missing) VALUES (?1, ?2, 0)
                     ON CONFLICT(folder_id, image_id) DO UPDATE SET missing = 0 WHERE missing != 0",
                )?;
                for (root_id, root_path) in &known_folders {
                    if new_path.starts_with(root_path) {
                        add_membership.execute(params![root_id, id])?;
                    }
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn images_page(
        &self,
        folder_id: i64,
        sort: &SortSpec,
        filter: &ImageFilter,
        offset: u32,
        limit: u32,
    ) -> Result<QueryPage, CatalogError> {
        let total = self.count_images(folder_id, filter)?;
        let items = self.images_window(folder_id, sort, filter, offset, limit)?;
        Ok(QueryPage { items, total })
    }

    pub fn search_metadata_candidates(
        &self, folder: i64, filter: &ImageFilter, after: i64, fields: i64, video_fields: i64,
    ) -> Result<Vec<(ImageMeta, i64)>, CatalogError> {
        let (predicate, mut args) = filter_predicate(folder, filter);
        // The folder-depth predicate uses ?1 for the folder id. Put it before the mask bindings.
        let sql = format!("WITH candidates AS (
            SELECT {IMAGE_COLUMNS} FROM images WHERE {predicate} AND id > ?
        ) SELECT {IMAGE_COLUMNS}, needed FROM (
            SELECT {IMAGE_COLUMNS},
                ((CASE WHEN is_video(format) THEN ? ELSE ? END)
                    & ~(CASE WHEN NOT is_video(format) AND images.width IS NOT NULL AND images.height IS NOT NULL THEN {SEARCH_FIELD_DIMENSIONS} ELSE 0 END))
                & ~coalesce((SELECT fields FROM search_metadata WHERE {CURRENT_METADATA}), 0) AS needed
            FROM candidates AS images
        ) WHERE needed != 0 ORDER BY id LIMIT 64");
        args.extend([Value::Integer(after), Value::Integer(video_fields), Value::Integer(fields)]);
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(args), |row| Ok((map_image(row)?, row.get(11)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn save_search_metadata(&self, image: &ImageMeta, fields: i64, data: &SearchMetadata) -> Result<(), CatalogError> {
        let sql = save_search_metadata_sql();
        self.conn.prepare_cached(&sql)?.execute(params![
            image.id,
            image.path.to_string_lossy(),
            image.size_bytes as i64,
            image.modified_ns,
            fields,
            data.tags,
            data.note,
            data.rating,
            data.width,
            data.height,
            data.duration_ms
        ])?;
        Ok(())
    }

    pub fn save_search_metadata_batch(&mut self, rows: &[(ImageMeta, i64, SearchMetadata)]) -> Result<(), CatalogError> {
        if rows.is_empty() {
            return Ok(());
        }
        let sql = save_search_metadata_sql();
        let tx = self.conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached(&sql)?;
            for (image, fields, data) in rows {
                stmt.execute(params![
                    image.id,
                    image.path.to_string_lossy(),
                    image.size_bytes as i64,
                    image.modified_ns,
                    fields,
                    data.tags,
                    data.note,
                    data.rating,
                    data.width,
                    data.height,
                    data.duration_ms
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn images_window(
        &self,
        folder_id: i64,
        sort: &SortSpec,
        filter: &ImageFilter,
        offset: u32,
        limit: u32,
    ) -> Result<Vec<ImageMeta>, CatalogError> {
        let (predicate, mut page_params) = filter_predicate(folder_id, filter);
        let limit = limit.clamp(1, 1000);
        let sql = format!(
            "SELECT {IMAGE_COLUMNS} FROM images WHERE {predicate} ORDER BY {} LIMIT ? OFFSET ?",
            order_by(sort)
        );
        page_params.push(Value::Integer(i64::from(limit)));
        page_params.push(Value::Integer(i64::from(offset)));

        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params_from_iter(page_params.iter()), map_image)?;
        let mut items = Vec::new();
        for row in rows {
            items.push(row?);
        }
        Ok(items)
    }

    pub fn count_images(&self, folder_id: i64, filter: &ImageFilter) -> Result<u64, CatalogError> {
        let (predicate, filter_params) = filter_predicate(folder_id, filter);
        self.count_with(&predicate, &filter_params)
    }

    pub fn image_ids(&self, folder_id: i64, filter: &ImageFilter) -> Result<Vec<i64>, CatalogError> {
        let (predicate, params) = filter_predicate(folder_id, filter);
        let sql = format!("SELECT id FROM images WHERE {predicate}");
        let mut stmt = self.conn.prepare(&sql)?;
        let ids = stmt.query_map(params_from_iter(params.iter()), |row| row.get(0))?;
        Ok(ids.collect::<Result<_, _>>()?)
    }

    pub fn get_image(&self, id: i64) -> Result<Option<ImageMeta>, CatalogError> {
        let sql = format!("SELECT {IMAGE_COLUMNS} FROM images WHERE id = ?1");
        let image = self
            .conn
            .prepare_cached(&sql)?
            .query_row(params![id], map_image)
            .optional()?;
        Ok(image)
    }

    pub fn search_hits(&self, id: i64, filter: &ImageFilter) -> Result<String, CatalogError> {
        let query = SearchQuery::parse(&filter.query);
        let mut lines = Vec::new();
        if !query.keywords.is_empty() {
            let row = self.conn.prepare_cached(
                "SELECT i.file_name, i.canonical_path, coalesce(m.tags, ''), coalesce(m.note, '')
                 FROM images i
                 LEFT JOIN search_metadata m ON m.image_id = i.id AND m.file_size = i.file_size AND m.mtime_ns = i.mtime_ns
                 WHERE i.id = ?1",
            )?.query_row(params![id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            }).optional()?;
            if let Some((file_name, canonical_path, tags, note)) = row {
                let name_lower = file_name.to_lowercase();
                let folder_lower = search_folder_name(&canonical_path).to_lowercase();
                let path_lower = search_path(&canonical_path).to_lowercase();
                let ext_lower = Path::new(&file_name)
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let tags_lower = tags.to_lowercase();
                let note_lower = note.to_lowercase();
                for word in &query.keywords {
                    let word_lower = word.to_lowercase();
                    let path_needle = search_path(word).to_lowercase();
                    let mut fields = Vec::new();
                    for (field, label) in gimage_core::search::TEXT_FIELDS {
                        if !query.has_field(field, filter.search_all_text_fields) {
                            continue;
                        }
                        let matched = match field {
                            "name" => name_lower.contains(&word_lower),
                            "folder" => folder_lower.contains(&word_lower),
                            "path" => path_lower.contains(&path_needle),
                            "ext" => ext_lower.contains(&word_lower),
                            "tag" => tags_lower.contains(&word_lower),
                            "note" => note_lower.contains(&word_lower),
                            _ => false,
                        };
                        if matched {
                            fields.push(label);
                        }
                    }
                    if !fields.is_empty() {
                        lines.push(format!("{word} · {}", fields.join("、")));
                    }
                }
            }
        }
        let conditions: Vec<_> = query
            .conditions
            .iter()
            .filter(|(_, condition)| !matches!(condition, Condition::Fields(_)))
            .map(|(range, _)| &filter.query[range.clone()])
            .collect();
        if !conditions.is_empty() { lines.push(format!("筛选 · {}", conditions.join("　"))); }
        Ok(lines.join("\n"))
    }

    pub fn image_at_path(&self, path: &Path) -> Result<Option<ImageMeta>, CatalogError> {
        let sql = format!("SELECT {IMAGE_COLUMNS} FROM images WHERE canonical_path = ?1 AND missing = 0");
        Ok(self.conn.prepare_cached(&sql)?.query_row(params![path.to_string_lossy()], map_image).optional()?)
    }

    pub fn image_ids_for_paths(&self, paths: &[PathBuf]) -> Result<HashMap<PathBuf, i64>, CatalogError> {
        let mut found = HashMap::with_capacity(paths.len());
        if paths.is_empty() {
            return Ok(found);
        }
        let mut stmt = self.conn.prepare_cached(
            "SELECT canonical_path, id FROM images WHERE canonical_path IN (SELECT value FROM json_each(?1)) AND missing = 0",
        )?;
        for chunk in paths.chunks(200) {
            let names: Vec<_> = chunk.iter().map(|path| path.to_string_lossy()).collect();
            let json = serde_json::to_string(&names).expect("string lists are JSON serializable");
            let rows = stmt.query_map(params![json], |row| {
                Ok((PathBuf::from(row.get::<_, String>(0)?), row.get::<_, i64>(1)?))
            })?;
            for row in rows {
                let (path, id) = row?;
                found.insert(path, id);
            }
        }
        Ok(found)
    }

    /// Read just the columns needed by conversion, in browser order, without repeated COUNT/OFFSET.
    pub fn conversion_inputs(
        &self, folder: i64, sort: &SortSpec, filter: &ImageFilter, selected: Option<&[i64]>,
    ) -> Result<Vec<(i64, PathBuf)>, CatalogError> {
        let (mut predicate, mut args) = filter_predicate(folder, filter);
        if let Some(ids) = selected {
            predicate.push_str(" AND id IN (SELECT value FROM json_each(?))");
            args.push(Value::Text(serde_json::to_string(ids).expect("integer ids")));
        }
        let mut query = self.conn.prepare(&format!(
            "SELECT id, canonical_path FROM images WHERE {predicate} AND NOT is_video(format)
             ORDER BY {} LIMIT 200001", order_by(sort)
        ))?;
        let rows = query.query_map(params_from_iter(args), |row| {
            Ok((row.get::<_, i64>(0)?, PathBuf::from(row.get::<_, String>(1)?)))
        })?;
        let files = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        if files.len() > 200_000 {
            return Err(CatalogError::InvalidPath("超过 20 万张图片，请分批选择".into()));
        }
        Ok(files)
    }

    pub fn selected_paths(&self, folder: i64, filter: &ImageFilter, ids: &[i64]) -> Result<Vec<PathBuf>, CatalogError> {
        if ids.is_empty() { return Ok(Vec::new()); }
        let (predicate, mut args) = filter_predicate(folder, filter);
        let ids = serde_json::to_string(ids).expect("integer lists are JSON serializable");
        args.push(Value::Text(ids));
        let mut stmt = self.conn.prepare(&format!(
            "SELECT canonical_path FROM images WHERE {predicate} AND id IN (SELECT value FROM json_each(?))"
        ))?;
        let rows = stmt.query_map(params_from_iter(args.iter()), |row| row.get::<_, String>(0).map(PathBuf::from))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn indexed_folder_files(&self, folder_id: i64) -> Result<Vec<ScannedFile>, CatalogError> {
        let mut stmt = self.conn.prepare(
            "SELECT canonical_path, file_size, mtime_ns FROM images
             JOIN folder_images ON image_id = images.id
             WHERE folder_images.folder_id = ?1 AND folder_images.missing = 0 AND images.missing = 0",
        )?;
        let files = stmt.query_map([folder_id], |row| {
            let path = PathBuf::from(row.get::<_, String>(0)?);
            let size_bytes = row.get::<_, i64>(1)?.max(0) as u64;
            let modified_ns = row.get(2)?;
            Ok(ImageFormat::from_media_path(&path).map(|format| ScannedFile {
                path, size_bytes, modified_ns, format,
            }))
        })?;
        Ok(files.collect::<rusqlite::Result<Vec<_>>>()?.into_iter().flatten().collect())
    }

    pub fn folder_formats(&self, folder_id: i64) -> Result<Vec<ImageFormat>, CatalogError> {
        self.folder_formats_at_depth(folder_id, None)
    }

    pub fn folder_formats_at_depth(&self, folder_id: i64, depth: Option<u8>) -> Result<Vec<ImageFormat>, CatalogError> {
        let (predicate, params) = filter_predicate(folder_id, &ImageFilter {
            max_directory_depth: depth, ..Default::default()
        });
        let mut stmt = self.conn.prepare(&format!("SELECT DISTINCT format FROM images WHERE {predicate} ORDER BY format"))?;
        let rows = stmt.query_map(params_from_iter(params.iter()), |row| row.get::<_, String>(0))?;
        rows.map(|row| Ok(decode_format(&row?))).collect()
    }

    pub fn folder_extensions_at_depth(&self, folder_id: i64, depth: Option<u8>) -> Result<Vec<String>, CatalogError> {
        let (predicate, params) = filter_predicate(folder_id, &ImageFilter {
            max_directory_depth: depth, ..Default::default()
        });
        let mut stmt = self.conn.prepare(&format!(
            "SELECT DISTINCT file_extension(file_name) AS extension FROM images
             WHERE {predicate} AND extension <> '' ORDER BY extension"
        ))?;
        let rows = stmt.query_map(params_from_iter(params.iter()), |row| row.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn image_position(
        &self,
        folder_id: i64,
        sort: &SortSpec,
        filter: &ImageFilter,
        id: i64,
    ) -> Result<Option<u64>, CatalogError> {
        let (predicate, mut params) = filter_predicate(folder_id, filter);
        let key = sort_expression(sort.key);
        let anchor = format!("SELECT {key} FROM images WHERE {predicate} AND id = ?");
        let mut anchor_params = params.clone();
        anchor_params.push(Value::Integer(id));
        let value = self.conn.query_row(&anchor, params_from_iter(&anchor_params), |row| {
            row.get::<_, Value>(0)
        }).optional()?;
        let Some(value) = value else { return Ok(None); };
        let comparator = if sort.direction == SortDirection::Ascending { "<" } else { ">" };
        let before = format!("{predicate} AND ({key} {comparator} ? OR ({key} = ? AND id {comparator} ?))");
        params.extend([value.clone(), value, Value::Integer(id)]);
        Ok(Some(self.count_with(&before, &params)? + 1))
    }

    /// Previous/next image in the current sort order; `delta` is -1 or 1.
    pub fn neighbor(
        &self,
        folder_id: i64,
        sort: &SortSpec,
        filter: &ImageFilter,
        id: i64,
        delta: i32,
    ) -> Result<Option<ImageMeta>, CatalogError> {
        if delta == 0 {
            return Ok(None);
        }
        let (predicate, filter_params) = filter_predicate(folder_id, filter);
        let key_expr = sort_expression(sort.key);

        // Anchor row: if `id` is outside the filtered set there is no neighbour.
        let anchor_sql = format!("SELECT {key_expr} FROM images WHERE {predicate} AND id = ?");
        let mut anchor_params = filter_params.clone();
        anchor_params.push(Value::Integer(id));
        let anchor = self
            .conn
            .query_row(&anchor_sql, params_from_iter(anchor_params.iter()), |row| {
                row.get::<_, Value>(0)
            })
            .optional()?;
        let Some(anchor) = anchor else {
            return Ok(None);
        };

        // Walk forward or backward along the *display* order. For a descending
        // sort the comparison flips, and with it the subquery's ORDER BY.
        let ascending = sort.direction == SortDirection::Ascending;
        let forward = delta > 0;
        let greater = if ascending { forward } else { !forward };
        let comparator = if greater { ">" } else { "<" };
        let scan_direction = if greater { "ASC" } else { "DESC" };

        let sql = format!(
            "SELECT {IMAGE_COLUMNS} FROM images WHERE {predicate} \
             AND (({key_expr}) {comparator} ? OR (({key_expr}) = ? AND id {comparator} ?)) \
             ORDER BY {key_expr} {scan_direction}, id {scan_direction} LIMIT 1"
        );
        let mut neighbor_params = filter_params;
        neighbor_params.push(anchor.clone());
        neighbor_params.push(anchor);
        neighbor_params.push(Value::Integer(id));

        let image = self
            .conn
            .query_row(&sql, params_from_iter(neighbor_params.iter()), map_image)
            .optional()?;
        Ok(image)
    }

    /// Ignore late results from a previous file at the same path.
    pub fn update_probe(
        &self, id: i64, path: &Path, version: (u64, SystemTime), info: &ImageInfo,
    ) -> Result<bool, CatalogError> {
        let updated = self.conn.prepare_cached(
            "UPDATE images SET width = ?1, height = ?2, orientation = ?3, format = ?4,
             missing = 0 WHERE id = ?5 AND canonical_path = ?6 AND file_size = ?7 AND mtime_ns = ?8",
        )?.execute(
            params![i64::from(info.width), i64::from(info.height), i64::from(info.orientation),
                info.format.as_str(), id, path_to_string(path)?, i64::try_from(version.0).unwrap_or(i64::MAX),
                crate::scan::system_time_ns(Some(version.1))],
        )?;
        Ok(updated != 0)
    }

    /// Persist pre-publication page metadata in one short transaction.
    /// Keep the source format and availability unchanged, and never apply a
    /// result to a different file version or a now-missing catalog row.
    pub fn update_page_dimensions<'a>(
        &mut self, rows: impl IntoIterator<Item = &'a ImageMeta>,
    ) -> Result<Vec<bool>, CatalogError> {
        let tx = self.conn.transaction()?;
        let mut updated = Vec::new();
        {
            let mut statement = tx.prepare_cached(
                "UPDATE images SET width = ?1, height = ?2, orientation = ?3
                 WHERE id = ?4 AND canonical_path = ?5 AND file_size = ?6 AND mtime_ns = ?7
                 AND missing = 0",
            )?;
            for row in rows {
                let (Some(width), Some(height)) = (row.width, row.height) else {
                    updated.push(false);
                    continue;
                };
                if width == 0 || height == 0 || !(1..=8).contains(&row.orientation) {
                    updated.push(false);
                    continue;
                }
                updated.push(statement.execute(params![
                    i64::from(width), i64::from(height), i64::from(row.orientation),
                    row.id, path_to_string(&row.path)?,
                    i64::try_from(row.size_bytes).unwrap_or(i64::MAX), row.modified_ns,
                ])? != 0);
            }
        }
        tx.commit()?;
        Ok(updated)
    }

    /// Update file version and probed dimensions immediately after saving edits in-place.
    pub fn update_saved_image(
        &self, id: i64, path: &Path, version: (u64, SystemTime), info: &ImageInfo,
    ) -> Result<bool, CatalogError> {
        let updated = self.conn.prepare_cached(
            "UPDATE images SET file_size = ?1, mtime_ns = ?2, width = ?3, height = ?4,
             orientation = ?5, format = ?6, missing = 0, indexed_at = ?7
             WHERE id = ?8 AND canonical_path = ?9",
        )?.execute(
            params![
                i64::try_from(version.0).unwrap_or(i64::MAX),
                crate::scan::system_time_ns(Some(version.1)),
                i64::from(info.width),
                i64::from(info.height),
                i64::from(info.orientation),
                info.format.as_str(),
                now_ms(),
                id,
                path_to_string(path)?,
            ],
        )?;
        if updated != 0 {
            self.conn
                .prepare_cached("UPDATE folder_images SET missing = 0 WHERE image_id = ?1")?
                .execute(params![id])?;
        }
        Ok(updated != 0)
    }

    pub fn set_favorite(&self, id: i64, favorite: bool) -> Result<(), CatalogError> {
        self.conn
            .prepare_cached("UPDATE images SET favorite = ?1 WHERE id = ?2")?
            .execute(params![i64::from(favorite), id])?;
        Ok(())
    }

    pub fn set_missing(&self, id: i64, missing: bool) -> Result<(), CatalogError> {
        let flag = i64::from(missing);
        self.conn
            .prepare_cached("UPDATE images SET missing = ?1 WHERE id = ?2")?
            .execute(params![flag, id])?;
        self.conn
            .prepare_cached("UPDATE folder_images SET missing = ?1 WHERE image_id = ?2")?
            .execute(params![flag, id])?;
        Ok(())
    }

    pub fn load_edit_session(&self, id: i64) -> Result<EditSession, CatalogError> {
        let row = self
            .conn
            .prepare_cached(
                "SELECT params_json, version, updated_at FROM edit_sessions WHERE image_id = ?1",
            )?
            .query_row(params![id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .optional()?;
        let Some((json, version, updated_at)) = row else {
            return Ok(EditSession::new());
        };
        Ok(EditSession {
            params: EditParams::from_json(&json),
            revision: u32::try_from(version).unwrap_or(0),
            updated_at_ms: updated_at,
        })
    }

    pub fn save_edit_session(
        &self,
        id: i64,
        params: &EditParams,
        revision: u32,
    ) -> Result<(), CatalogError> {
        let json = params.normalized().to_json();
        self.conn.prepare_cached(
            "INSERT INTO edit_sessions (image_id, params_json, version, updated_at) \
             VALUES (?1, ?2, ?3, ?4) \
             ON CONFLICT(image_id) DO UPDATE SET \
                 params_json = excluded.params_json, \
                 version = excluded.version, \
                 updated_at = excluded.updated_at",
        )?.execute(params![id, json, i64::from(revision), now_ms()])?;
        Ok(())
    }

    pub fn clear_edit_session(&self, id: i64) -> Result<(), CatalogError> {
        self.conn
            .prepare_cached("DELETE FROM edit_sessions WHERE image_id = ?1")?
            .execute([id])?;
        Ok(())
    }

    pub fn db_stats(&self) -> Result<DbStats, CatalogError> {
        let images: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM images", [], |row| row.get(0))?;
        let folders: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM folders", [], |row| row.get(0))?;
        let favorites: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM images WHERE favorite = 1",
            [],
            |row| row.get(0),
        )?;
        let page_count: i64 = self
            .conn
            .query_row("PRAGMA page_count", [], |row| row.get(0))?;
        let page_size: i64 = self
            .conn
            .query_row("PRAGMA page_size", [], |row| row.get(0))?;
        Ok(DbStats {
            images: images.max(0) as u64,
            folders: folders.max(0) as u64,
            favorites: favorites.max(0) as u64,
            db_bytes: (page_count.max(0) as u64).saturating_mul(page_size.max(0) as u64),
        })
    }

    /// All indexed formats, for the format filter menu.
    pub fn distinct_formats(&self) -> Result<Vec<ImageFormat>, CatalogError> {
        let mut stmt = self
            .conn
            .prepare("SELECT DISTINCT format FROM images ORDER BY format COLLATE NOCASE")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut formats = Vec::new();
        for row in rows {
            let stored = row?;
            let format = decode_format(&stored);
            if !formats.contains(&format) {
                formats.push(format);
            }
        }
        Ok(formats)
    }

    fn count_with(&self, predicate: &str, params: &[Value]) -> Result<u64, CatalogError> {
        let sql = format!("SELECT COUNT(*) FROM images WHERE {predicate}");
        let count: i64 = self
            .conn
            .prepare_cached(&sql)?
            .query_row(params_from_iter(params.iter()), |row| row.get(0))?;
        Ok(count.max(0) as u64)
    }
}

/// One existing row of the folder being synced.
struct ExistingRow {
    id: i64,
    file_name: String,
    file_size: i64,
    mtime_ns: i64,
    format: String,
    image_missing: bool,
    folder_missing: bool,
}

fn path_prefix_range(source: &str) -> (String, String) {
    let sep = std::path::MAIN_SEPARATOR;
    let next_sep = char::from_u32(sep as u32 + 1).expect("path separator has a Unicode successor");
    let mut lower = source.to_owned();
    if !lower.ends_with(sep) {
        lower.push(sep);
    }
    let mut upper = source.to_owned();
    if upper.ends_with(sep) {
        upper.pop();
    }
    upper.push(next_sep);
    (lower, upper)
}

fn save_search_metadata_sql() -> String {
    format!(
        "INSERT INTO search_metadata (image_id, file_size, mtime_ns, fields, tags, note, rating, width, height, duration_ms)
         SELECT id, file_size, mtime_ns, ?5, ?6, ?7, ?8, ?9, ?10, ?11 FROM images
         WHERE id = ?1 AND canonical_path = ?2 AND file_size = ?3 AND mtime_ns = ?4
         ON CONFLICT(image_id) DO UPDATE SET
         file_size = excluded.file_size, mtime_ns = excluded.mtime_ns, fields = excluded.fields |
             CASE WHEN {same_version} THEN search_metadata.fields ELSE 0 END,
         {columns}",
        same_version = "search_metadata.file_size = excluded.file_size AND search_metadata.mtime_ns = excluded.mtime_ns",
        columns = ["tags", "note", "rating", "width", "height", "duration_ms"].into_iter()
            .map(|col| format!("{col} = coalesce(excluded.{col}, CASE WHEN search_metadata.file_size = excluded.file_size
                AND search_metadata.mtime_ns = excluded.mtime_ns THEN search_metadata.{col} END)"))
            .collect::<Vec<_>>().join(", ")
    )
}

fn register_functions(conn: &Connection) -> Result<(), CatalogError> {
    use rusqlite::functions::FunctionFlags;
    conn.create_scalar_function(
        "file_extension", 1, FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |context| {
            let name = context.get::<String>(0)?;
            Ok(Path::new(&name).extension().and_then(|extension| extension.to_str())
                .unwrap_or_default().to_ascii_lowercase())
        },
    )?;
    for (name, transform) in [
        ("search_folder_name", search_folder_name as fn(&str) -> String),
        ("search_path", search_path),
        ("search_lower", str::to_lowercase),
    ] {
        conn.create_scalar_function(name, 1, FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            move |context| Ok(transform(&context.get::<String>(0)?)))?;
    }
    conn.create_scalar_function("is_video", 1, FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |context| Ok(decode_format(&context.get::<String>(0)?).is_video()))?;
    Ok(())
}

fn configure(conn: &Connection) -> Result<(), CatalogError> {
    register_functions(conn)?;
    // WAL keeps reads cheap while the background scanner writes. In-memory
    // databases answer "memory" here, which is fine.
    conn.query_row("PRAGMA journal_mode = WAL", [], |row| {
        row.get::<_, String>(0)
    })?;
    conn.pragma_update(None, "synchronous", 1i64)?; // NORMAL
    conn.pragma_update(None, "foreign_keys", 1i64)?;
    conn.pragma_update(None, "temp_store", 2i64)?; // MEMORY
    conn.pragma_update(None, "busy_timeout", 5_000i64)?;
    Ok(())
}

fn has_column(conn: &Connection, table: &str, column: &str) -> Result<bool, CatalogError> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        if row.get::<_, String>(1)?.eq_ignore_ascii_case(column) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn migrate(conn: &mut Connection) -> Result<(), CatalogError> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version > SCHEMA_VERSION {
        return Err(CatalogError::Migration(format!(
            "数据库结构版本 {version} 高于本程序支持的版本 {SCHEMA_VERSION}"
        )));
    }
    if version == SCHEMA_VERSION {
        return Ok(());
    }
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let version: i64 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version > SCHEMA_VERSION {
        return Err(CatalogError::Migration(format!(
            "数据库结构版本 {version} 高于本程序支持的版本 {SCHEMA_VERSION}"
        )));
    }
    if version == SCHEMA_VERSION {
        return Ok(());
    }
    tx.execute_batch(SCHEMA_SQL)?;
    if version < 2 {
        tx.execute_batch(FOLDER_MEMBERSHIP_SQL)?;
    }
    if version < 3 && !has_column(&tx, "folders", "last_opened_at")? {
        tx.execute_batch("ALTER TABLE folders ADD COLUMN last_opened_at INTEGER;
             UPDATE folders SET last_opened_at = last_scan_at;")?;
    }
    tx.execute_batch(SEARCH_METADATA_SQL)?;
    if version == 4 {
        tx.execute("UPDATE search_metadata SET fields = fields & ~1, rating = NULL", [])?;
    }
    if version < 6 {
        tx.execute_batch(V6_INDEXES_SQL)?;
    }
    tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    tx.commit()?;
    Ok(())
}

fn now_ms() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_millis().min(i64::MAX as u128) as i64,
        Err(_) => 0,
    }
}

fn path_to_string(path: &Path) -> Result<String, CatalogError> {
    path.to_str().map(str::to_owned).ok_or_else(|| {
        CatalogError::InvalidPath(format!("无法索引非 UTF-8 路径：{}", path.display()))
    })
}

fn decode_format(stored: &str) -> ImageFormat {
    ImageFormat::from_catalog_extension(stored).unwrap_or_else(|| ImageFormat::Other(stored.to_owned()))
}

fn map_image(row: &rusqlite::Row<'_>) -> rusqlite::Result<ImageMeta> {
    let canonical_path: String = row.get(1)?;
    let path = PathBuf::from(&canonical_path);
    let file_name: String = row.get(2)?;
    let size_bytes: i64 = row.get(3)?;
    let mtime_ns: i64 = row.get(4)?;
    let width: Option<i64> = row.get(5)?;
    let height: Option<i64> = row.get(6)?;
    let stored_format: String = row.get(7)?;
    let orientation: i64 = row.get(8)?;
    let favorite: i64 = row.get(9)?;
    let missing: i64 = row.get(10)?;
    Ok(ImageMeta {
        id: row.get(0)?,
        dir: path.parent().map(Path::to_path_buf).unwrap_or_default(),
        path,
        file_name,
        size_bytes: size_bytes.max(0) as u64,
        modified_ns: mtime_ns,
        width: width.and_then(|value| u32::try_from(value).ok()),
        height: height.and_then(|value| u32::try_from(value).ok()),
        format: decode_format(&stored_format),
        orientation: u16::try_from(orientation).unwrap_or(1),
        favorite: favorite != 0,
        missing: missing != 0,
    })
}

fn sort_expression(key: SortKey) -> &'static str {
    match key {
        SortKey::Name => "file_name COLLATE NOCASE",
        SortKey::Modified => "mtime_ns",
        SortKey::Size => "file_size",
        SortKey::Format => "format COLLATE NOCASE",
    }
}

fn order_by(sort: &SortSpec) -> String {
    let direction = match sort.direction {
        SortDirection::Ascending => "ASC",
        SortDirection::Descending => "DESC",
    };
    format!("{} {direction}, id {direction}", sort_expression(sort.key))
}

/// Escape user text for `LIKE ... ESCAPE '\'` so `%` and `_` are literals.
fn escape_like(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

fn search_path(value: &str) -> String {
    let path = value.replace('\\', "/");
    if path.get(..8).is_some_and(|prefix| prefix.eq_ignore_ascii_case("//?/unc/")) {
        format!("//{}", &path[8..])
    } else if path.get(..6).is_some_and(|prefix| prefix.eq_ignore_ascii_case("smb://")) {
        format!("//{}", &path[6..])
    } else if path.starts_with("//?/") && path.as_bytes().get(5) == Some(&b':') {
        path[4..].to_owned()
    } else {
        path
    }
}

fn search_folder_name(value: &str) -> String {
    let path = search_path(value);
    path.rsplit('/').nth(1).unwrap_or_default().to_owned()
}

fn search_metadata_column(field: &str) -> String {
    format!("(SELECT {field} FROM search_metadata WHERE {CURRENT_METADATA})")
}

fn keyword_predicates(query: &SearchQuery, word: &str, all: bool) -> Vec<(&'static str, String, Vec<Value>)> {
    let text_fields = [
        "file_name".to_owned(),
        "search_folder_name(canonical_path)".to_owned(),
        "search_path(canonical_path)".to_owned(),
        "file_extension(file_name)".to_owned(),
        format!("coalesce({}, '')", search_metadata_column("tags")),
        format!("coalesce({}, '')", search_metadata_column("note")),
    ];
    gimage_core::search::TEXT_FIELDS.into_iter().zip(text_fields).filter_map(|((field, label), expression)| {
        if !query.has_field(field, all) { return None; }
        let value = if field == "path" { search_path(word) } else { word.to_owned() };
        let pattern = Value::Text(format!("%{}%", escape_like(&value.to_lowercase())));
        let predicate = format!("search_lower({expression}) LIKE ? ESCAPE '\\'");
        Some((label, format!("({predicate})"), vec![pattern]))
    }).collect()
}

fn append_search(query: SearchQuery, all_by_default: bool, clauses: &mut Vec<String>, params: &mut Vec<Value>) {
    let metadata = search_metadata_column;
    for keyword in &query.keywords {
        let mut alternatives = Vec::new();
        for (_, predicate, args) in keyword_predicates(&query, keyword, all_by_default) {
            alternatives.push(predicate);
            params.extend(args);
        }
        clauses.push(format!("({})", alternatives.join(" OR ")));
    }

    for (_, condition) in query.conditions {
        match condition {
            Condition::Fields(_) => {}
            Condition::Format(formats) => {
                clauses.push(format!("format IN ({})", vec!["?"; formats.len()].join(", ")));
                params.extend(formats.iter().map(|format| Value::Text(format.as_str().to_owned())));
            }
            Condition::Dimensions(values) => {
                let width = format!("coalesce({}, CASE WHEN orientation BETWEEN 5 AND 8 THEN height ELSE width END)", metadata("width"));
                let height = format!("coalesce({}, CASE WHEN orientation BETWEEN 5 AND 8 THEN width ELSE height END)", metadata("height"));
                let dimensions = serde_json::to_string(&values).expect("dimensions are JSON serializable");
                clauses.push(format!("EXISTS (SELECT 1 FROM json_each(?) AS sizes
                    WHERE json_extract(sizes.value, '$[0]') = {width} AND json_extract(sizes.value, '$[1]') = {height})"));
                params.push(Value::Text(dimensions));
            }
            Condition::Size(op, value) => {
                clauses.push(format!("file_size {} ?", op.sql()));
                params.push(Value::Integer(value));
            }
            Condition::Date(op, value) => {
                clauses.push(format!("date(mtime_ns / 1000000000.0, 'unixepoch', 'localtime') {} ?", op.sql()));
                params.push(Value::Text(value));
            }
            Condition::Duration(op, value) => {
                clauses.push(format!("{} {} ?", metadata("duration_ms"), op.sql()));
                params.push(Value::Integer(value));
            }
            Condition::Rating(op, values) => {
                let rating = format!("coalesce({}, 0)", metadata("rating"));
                if values.len() == 1 {
                    clauses.push(format!("{rating} {} ?", op.sql()));
                } else {
                    clauses.push(format!("{rating} IN ({})", vec!["?"; values.len()].join(", ")));
                }
                params.extend(values.into_iter().map(Value::Integer));
            }
            Condition::Favorite(value) => {
                clauses.push("favorite = ?".into());
                params.push(Value::Integer(value.into()));
            }
        }
    }
}

/// Build the shared WHERE clause. Every user value is bound, never interpolated.
fn filter_predicate(folder_id: i64, filter: &ImageFilter) -> (String, Vec<Value>) {
    let member_status = if filter.include_missing { "" } else { " AND missing = 0" };
    let mut clauses = vec![format!(
        "id IN (SELECT image_id FROM folder_images WHERE folder_id = ?{member_status})"
    )];
    let mut params = vec![Value::Integer(folder_id)];
    #[cfg(windows)]
    let relative = r"ltrim(substr(images.canonical_path, length((SELECT canonical_path FROM folders WHERE id = ?1)) + 1), '/\')";
    #[cfg(not(windows))]
    let relative = "ltrim(substr(images.canonical_path, length((SELECT canonical_path FROM folders WHERE id = ?1)) + 1), '/')";
    #[cfg(windows)]
    let depth_expr = format!("length({relative}) - length(replace(replace({relative}, '/', ''), char(92), ''))");
    #[cfg(not(windows))]
    let depth_expr = format!("length({relative}) - length(replace({relative}, '/', ''))");
    if let Some(depth) = filter.max_directory_depth {
        clauses.push(format!("({depth_expr}) <= ?"));
        params.push(Value::Integer(i64::from(depth)));
    }
    if let Some(depth) = filter.min_directory_depth {
        clauses.push(format!("({depth_expr}) >= ?"));
        params.push(Value::Integer(i64::from(depth)));
    }

    if let Some(directory) = &filter.directory_prefix {
        let mut prefix = directory.to_string_lossy().into_owned();
        if !prefix.ends_with(std::path::MAIN_SEPARATOR) {
            prefix.push(std::path::MAIN_SEPARATOR);
        }
        clauses.push(if filter.split_subassets {
            format!("(({depth_expr}) = 0 OR canonical_path LIKE ? ESCAPE '\\')")
        } else { "canonical_path LIKE ? ESCAPE '\\'".to_string() });
        params.push(Value::Text(format!("{}%", escape_like(&prefix))));
    }

    if !filter.excluded_paths.is_empty() {
        let paths: Vec<_> = filter.excluded_paths.iter().map(|path| path.to_string_lossy()).collect();
        let excluded = serde_json::to_string(&paths).expect("string lists are JSON serializable");
        clauses.push("canonical_path NOT IN (SELECT value FROM json_each(?))".to_string());
        params.push(Value::Text(excluded));
    }

    let text = filter.query.trim();
    if !text.is_empty() {
        let query = SearchQuery::parse(text);
        append_search(query, filter.search_all_text_fields, &mut clauses, &mut params);
    }

    if !filter.formats.is_empty() {
        let placeholders = std::iter::repeat_n("?", filter.formats.len())
            .collect::<Vec<_>>()
            .join(", ");
        clauses.push(format!("format IN ({placeholders})"));
        params.extend(
            filter
                .formats
                .iter()
                .map(|format| Value::Text(format.as_str().to_owned())),
        );
    }

    if !filter.extensions.is_empty() {
        let placeholders = vec!["?"; filter.extensions.len()].join(", ");
        clauses.push(format!("file_extension(file_name) IN ({placeholders})"));
        params.extend(filter.extensions.iter().cloned().map(Value::Text));
    }

    if filter.favorites_only {
        clauses.push("favorite = 1".to_string());
    }
    if !filter.include_missing {
        clauses.push("missing = 0".to_string());
    }

    (clauses.join(" AND "), params)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::{ScanOptions, scan_folder};
    use gimage_core::{CancellationToken, Rotation};
    use std::time::Duration;

    fn write_file(path: &Path, len: usize) -> PathBuf {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, vec![0u8; len]).unwrap();
        path.to_path_buf()
    }

    fn new_catalog() -> (tempfile::TempDir, Catalog) {
        let tmp = tempfile::tempdir().unwrap();
        let catalog = Catalog::open(&tmp.path().join("catalog.db")).unwrap();
        (tmp, catalog)
    }

    fn index_folder(catalog: &mut Catalog, root: &Path) -> (i64, SyncSummary) {
        let scanned = scan_folder(
            root,
            &ScanOptions::default(),
            &CancellationToken::new(),
            |_| {},
        )
        .unwrap();
        assert!(!scanned.canceled);
        let folder_id = catalog.upsert_folder(root).unwrap();
        let summary = catalog.sync_folder(folder_id, &scanned.files).unwrap();
        (folder_id, summary)
    }

    fn name_sort(direction: SortDirection) -> SortSpec {
        SortSpec {
            key: SortKey::Name,
            direction,
        }
    }

    fn page_names(page: &QueryPage) -> Vec<String> {
        page.items
            .iter()
            .map(|image| image.file_name.clone())
            .collect()
    }

    fn page(
        catalog: &Catalog,
        folder_id: i64,
        sort: &SortSpec,
        filter: &ImageFilter,
        offset: u32,
        limit: u32,
    ) -> QueryPage {
        catalog
            .images_page(folder_id, sort, filter, offset, limit)
            .unwrap()
    }

    fn image_id(catalog: &Catalog, folder_id: i64, file_name: &str) -> i64 {
        catalog
            .images_page(
                folder_id,
                &name_sort(SortDirection::Ascending),
                &ImageFilter::default(),
                0,
                1000,
            )
            .unwrap()
            .items
            .into_iter()
            .find(|image| image.file_name == file_name)
            .unwrap_or_else(|| panic!("missing indexed image {file_name}"))
            .id
    }

    #[test]
    fn extension_filters_split_aliases_and_match_uppercase_names() {
        let root = tempfile::tempdir().unwrap();
        for name in ["image.HEIC", "image.hif", "image.heif"] {
            fs::write(root.path().join(name), b"").unwrap();
        }
        let files = crate::scan_folder(
            root.path(), &crate::ScanOptions::default(), &gimage_core::CancellationToken::new(), |_| {},
        ).unwrap();
        let (catalog, folder) = Catalog::from_file_list(files.files, 0).unwrap();
        assert_eq!(catalog.folder_extensions_at_depth(folder, None).unwrap(), ["heic", "heif", "hif"]);
        let filter = ImageFilter { extensions: vec!["heic".into()], ..Default::default() };
        let found = page(&catalog, folder, &name_sort(SortDirection::Ascending), &filter, 0, 10);
        assert_eq!(page_names(&found), ["image.HEIC"]);
        assert_eq!(catalog.folder_formats(folder).unwrap(), [ImageFormat::Heic]);
    }

    #[test]
    fn overlapping_scans_and_renames_keep_one_asset_identity() {
        let temp = tempfile::tempdir().unwrap();
        let child = temp.path().join("child");
        let input = child.join("asset.png");
        write_file(&input, 8);
        let mut catalog = Catalog::open_in_memory().unwrap();
        let (root_id, _) = index_folder(&mut catalog, temp.path());
        let id = image_id(&catalog, root_id, "asset.png");
        catalog.set_favorite(id, true).unwrap();
        let (child_id, _) = index_folder(&mut catalog, &child);
        assert_eq!(image_id(&catalog, child_id, "asset.png"), id);
        assert_eq!(image_id(&catalog, root_id, "asset.png"), id);

        let old = input.canonicalize().unwrap();
        let output = child.join("renamed.png");
        fs::rename(input, &output).unwrap();
        let new = output.canonicalize().unwrap();
        catalog.remap_path(&old, &new).unwrap();
        assert_eq!(image_id(&catalog, root_id, "renamed.png"), id);
        assert_eq!(image_id(&catalog, child_id, "renamed.png"), id);
        assert!(catalog.get_image(id).unwrap().unwrap().favorite);
    }

    #[test]
    fn temporary_lists_keep_a_moved_file_from_another_directory() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("first");
        let source = write_file(&root.join("asset.png"), 8);
        let scan = scan_folder(&root, &ScanOptions::default(), &CancellationToken::new(), |_| {}).unwrap();
        let (mut catalog, folder) = Catalog::from_file_list(scan.files, 1_500_000_000).unwrap();
        let id = image_id(&catalog, folder, "asset.png");
        assert_eq!(id, 1_500_000_001);
        let old = source.canonicalize().unwrap();
        let destination = temp.path().join("asset.png");
        fs::rename(source, &destination).unwrap();
        let destination = destination.canonicalize().unwrap();
        catalog.remap_path(&old, &destination).unwrap();
        assert_eq!(image_id(&catalog, folder, "asset.png"), id);
        assert_eq!(catalog.get_image(id).unwrap().unwrap().path, destination);
    }

    #[test]
    fn migrating_v1_index_preserves_asset_identity_and_membership() {
        let temp = tempfile::tempdir().unwrap();
        let database = temp.path().join("old.sqlite3");
        let input = temp.path().join("asset.png");
        write_file(&input, 8);
        let canonical = temp.path().canonicalize().unwrap();
        let old = Connection::open(&database).unwrap();
        old.execute_batch(SCHEMA_SQL).unwrap();
        old.pragma_update(None, "user_version", 1).unwrap();
        old.execute("INSERT INTO folders (id, canonical_path) VALUES (7, ?1)",
            [path_to_string(&canonical).unwrap()]).unwrap();
        old.execute(
            "INSERT INTO images (id, folder_id, canonical_path, file_name, file_size, mtime_ns, format, indexed_at, favorite)
             VALUES (9, 7, ?1, 'asset.png', 8, 1, 'png', 1, 1)",
            [path_to_string(&input.canonicalize().unwrap()).unwrap()],
        ).unwrap();
        drop(old);

        let catalog = Catalog::open(&database).unwrap();
        assert_eq!(image_id(&catalog, 7, "asset.png"), 9);
        assert!(catalog.get_image(9).unwrap().unwrap().favorite);
    }

    #[test]
    fn directory_filter_respects_boundaries_and_scan_depth() {
        let (temp, mut catalog) = new_catalog();
        let gallery = temp.path().join("gallery");
        write_file(&gallery.join("Set_1/clip.mp4"), 12);
        write_file(&gallery.join("Set_1/nested/photo.png"), 12);
        write_file(&gallery.join("Set_11/elsewhere.png"), 12);
        let (id, _) = index_folder(&mut catalog, &gallery);
        let mut filter = ImageFilter {
            directory_prefix: Some(gallery.join("Set_1").canonicalize().unwrap()),
            max_directory_depth: Some(1),
            ..Default::default()
        };
        let page = catalog.images_page(id, &SortSpec::default(), &filter, 0, 10).unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(page.items[0].file_name, "clip.mp4");
        filter.max_directory_depth = Some(2);
        assert_eq!(catalog.count_images(id, &filter).unwrap(), 2);
        filter.excluded_paths.push(gallery.join("Set_1/clip.mp4").canonicalize().unwrap());
        assert_eq!(catalog.count_images(id, &filter).unwrap(), 1);
    }

    #[test]
    fn partial_scans_preserve_unseen_images_and_saved_edits() {
        for reason in ["canceled", "truncated", "unreadable"] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            write_file(&root.join("one.jpg"), 1);
            let other = write_file(&root.join("two.png"), 1);
            let other_canonical = other.canonicalize().unwrap();
            let mut catalog = Catalog::open_in_memory().unwrap();
            let (folder_id, _) = index_folder(&mut catalog, root);
            let other_id = image_id(&catalog, folder_id, "two.png");
            catalog.set_favorite(other_id, true).unwrap();
            let edits = EditParams {
                rotation: Rotation::Cw90,
                ..EditParams::default()
            };
            catalog.save_edit_session(other_id, &edits, 1).unwrap();

            fs::remove_file(&other).unwrap();
            write_file(&root.join("new.jpg"), 1);
            let mut output = scan_folder(
                root,
                &ScanOptions::default(),
                &CancellationToken::new(),
                |_| {},
            )
            .unwrap();
            match reason {
                "canceled" => output.canceled = true,
                "truncated" => output.truncated = true,
                // An unreadable entry is named by path now, not by a bare counter.
                _ => {
                    output.errors = 1;
                    output.unreadable.push(other_canonical);
                }
            }
            let summary = catalog.sync_scan(folder_id, &output).unwrap();
            assert_eq!(summary.added, 1, "{reason}");
            assert_eq!(summary.removed, 0, "{reason}");
            let unseen = catalog.get_image(other_id).unwrap().unwrap();
            assert!(!unseen.missing, "{reason}");
            assert!(unseen.favorite);
            assert_eq!(
                catalog.load_edit_session(other_id).unwrap().params.rotation,
                Rotation::Cw90
            );

            // A later successful full scan can mark a truly deleted file missing.
            output.canceled = false;
            output.truncated = false;
            output.errors = 0;
            output.unreadable.clear();
            assert_eq!(catalog.sync_scan(folder_id, &output).unwrap().removed, 1);
            assert!(catalog.get_image(other_id).unwrap().unwrap().missing);
        }
    }

    #[test]
    fn indexed_folder_files_returns_every_depth() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("a/b")).unwrap();
        write_file(&root.join("top.png"), 1);
        write_file(&root.join("a/mid.png"), 1);
        write_file(&root.join("a/b/deep.png"), 1);
        let mut catalog = Catalog::open_in_memory().unwrap();
        let (folder_id, summary) = index_folder(&mut catalog, &root);
        assert_eq!(summary.added, 3);
        let mut paths: Vec<_> = catalog
            .indexed_folder_files(folder_id)
            .unwrap()
            .into_iter()
            .map(|file| file.path.strip_prefix(&root).unwrap().to_path_buf())
            .collect();
        paths.sort();
        assert_eq!(paths, [PathBuf::from("a/b/deep.png"), PathBuf::from("a/mid.png"), PathBuf::from("top.png")]);
    }

    #[test]
    fn partial_scan_can_reconcile_a_rename_outside_an_unreadable_subtree() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let protected = root.join("unreadable");
        fs::create_dir(&protected).unwrap();
        let blocked = write_file(&protected.join("keep.png"), 1);
        let old = write_file(&root.join("old.png"), 1);
        let mut catalog = Catalog::open_in_memory().unwrap();
        let (folder_id, _) = index_folder(&mut catalog, &root);
        let old_id = image_id(&catalog, folder_id, "old.png");
        let blocked_id = image_id(&catalog, folder_id, "keep.png");

        fs::rename(old, root.join("new.png")).unwrap();
        fs::remove_file(blocked).unwrap();
        let mut output = scan_folder(&root, &ScanOptions::default(), &CancellationToken::new(), |_| {}).unwrap();
        output.errors = 1;
        output.unreadable.push(protected);
        let summary = catalog.sync_scan(folder_id, &output).unwrap();
        assert_eq!((summary.added, summary.removed), (1, 1));
        assert!(catalog.get_image(old_id).unwrap().unwrap().missing);
        assert!(!catalog.get_image(blocked_id).unwrap().unwrap().missing);
    }

    #[test]
    fn capped_scan_does_not_hide_existing_catalog_entries() {
        let tmp = tempfile::tempdir().unwrap();
        for i in 0..3 {
            write_file(&tmp.path().join(format!("{i}.jpg")), 1);
        }
        let mut catalog = Catalog::open_in_memory().unwrap();
        let (folder_id, _) = index_folder(&mut catalog, tmp.path());
        let options = ScanOptions {
            max_files: 1,
            ..ScanOptions::default()
        };
        let output = scan_folder(tmp.path(), &options, &CancellationToken::new(), |_| {}).unwrap();
        assert!(output.truncated);
        assert_eq!(catalog.sync_scan(folder_id, &output).unwrap().removed, 0);
        assert_eq!(
            catalog
                .count_images(folder_id, &ImageFilter::default())
                .unwrap(),
            3
        );
    }

    #[test]
    fn migration_is_idempotent_and_persisted() {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("nested/catalog.db");

        {
            let catalog = Catalog::open(&db_path).unwrap();
            let version: i64 = catalog
                .conn
                .query_row("PRAGMA user_version", [], |row| row.get(0))
                .unwrap();
            assert_eq!(version, SCHEMA_VERSION);
            catalog.upsert_folder(tmp.path()).unwrap();
        }

        // Re-opening the same file must not fail on the already-applied schema.
        let catalog = Catalog::open(&db_path).unwrap();
        let version: i64 = catalog
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        assert_eq!(catalog.db_stats().unwrap().folders, 1);
    }

    #[test]
    fn in_memory_catalog_opens() {
        let catalog = Catalog::open_in_memory().unwrap();
        let stats = catalog.db_stats().unwrap();
        assert_eq!(stats.images, 0);
        assert_eq!(stats.folders, 0);
        assert_eq!(stats.favorites, 0);
        assert!(catalog.distinct_formats().unwrap().is_empty());
    }

    #[test]
    fn upsert_folder_is_idempotent_and_validates() {
        let (tmp, catalog) = new_catalog();

        let first = catalog.upsert_folder(tmp.path()).unwrap();
        let second = catalog.upsert_folder(tmp.path()).unwrap();
        assert_eq!(first, second);

        catalog.touch_folder_scan(first).unwrap();
        let folders = catalog.list_folders().unwrap();
        assert_eq!(folders.len(), 1);
        assert!(folders[0].last_scan_at_ms > 0);
        assert_eq!(folders[0].path, fs::canonicalize(tmp.path()).unwrap());

        let missing = tmp.path().join("missing");
        assert!(matches!(
            catalog.upsert_folder(&missing),
            Err(CatalogError::InvalidPath(_))
        ));

        let file = write_file(&tmp.path().join("not-a-dir.jpg"), 1);
        assert!(matches!(
            catalog.upsert_folder(&file),
            Err(CatalogError::InvalidPath(_))
        ));
    }

    #[test]
    fn sync_adds_updates_and_marks_missing() {
        let (tmp, mut catalog) = new_catalog();
        let root = tmp.path().join("photos");
        fs::create_dir_all(&root).unwrap();
        let a = write_file(&root.join("a.jpg"), 10);
        write_file(&root.join("b.png"), 20);

        let (folder_id, first) = index_folder(&mut catalog, &root);
        assert_eq!(
            first,
            SyncSummary {
                added: 2,
                updated: 0,
                removed: 0
            }
        );

        let (_, second) = index_folder(&mut catalog, &root);
        assert_eq!(second, SyncSummary::default());

        let a_id = image_id(&catalog, folder_id, "a.jpg");

        // Favourite + edit session must survive every later sync.
        catalog.set_favorite(a_id, true).unwrap();
        let session = EditParams {
            exposure: 0.5,
            ..EditParams::default()
        };
        catalog.save_edit_session(a_id, &session, 4).unwrap();

        // Modification is detected through mtime alone (size is unchanged).
        let handle = fs::OpenOptions::new().write(true).open(&a).unwrap();
        handle
            .set_modified(SystemTime::now() + Duration::from_secs(120))
            .unwrap();
        drop(handle);

        let (_, third) = index_folder(&mut catalog, &root);
        assert_eq!(
            third,
            SyncSummary {
                added: 0,
                updated: 1,
                removed: 0
            }
        );

        let meta = catalog.get_image(a_id).unwrap().unwrap();
        assert!(meta.favorite);
        assert!(!meta.missing);
        assert_eq!(meta.path, fs::canonicalize(&a).unwrap());

        // Removing from disk keeps the row but flags it missing; dependent
        // state (favourites, edit sessions) remains loadable.
        fs::remove_file(&a).unwrap();
        let (_, fourth) = index_folder(&mut catalog, &root);
        assert_eq!(
            fourth,
            SyncSummary {
                added: 0,
                updated: 0,
                removed: 1
            }
        );

        let meta = catalog.get_image(a_id).unwrap().unwrap();
        assert!(meta.missing);
        assert!(meta.favorite);

        let loaded = catalog.load_edit_session(a_id).unwrap();
        assert_eq!(loaded.revision, 4);
        assert_eq!(loaded.params, session.normalized());

        // Already-missing rows are not counted as removed again.
        let (_, fifth) = index_folder(&mut catalog, &root);
        assert_eq!(fifth, SyncSummary::default());
        assert_eq!(catalog.db_stats().unwrap().images, 2);
    }

    #[test]
    fn sync_clears_missing_when_the_file_returns() {
        let (tmp, mut catalog) = new_catalog();
        let root = tmp.path().join("photos");
        fs::create_dir_all(&root).unwrap();
        let a = write_file(&root.join("a.jpg"), 10);

        let (folder_id, _) = index_folder(&mut catalog, &root);
        let a_id = image_id(&catalog, folder_id, "a.jpg");

        fs::remove_file(&a).unwrap();
        let (_, removed) = index_folder(&mut catalog, &root);
        assert_eq!(removed.removed, 1);
        assert!(catalog.get_image(a_id).unwrap().unwrap().missing);

        write_file(&a, 10);
        let (_, restored) = index_folder(&mut catalog, &root);
        assert_eq!(
            restored,
            SyncSummary {
                added: 0,
                updated: 1,
                removed: 0
            }
        );
        assert!(!catalog.get_image(a_id).unwrap().unwrap().missing);
    }

    #[test]
    fn paging_sorting_and_filtering() {
        let (tmp, mut catalog) = new_catalog();
        let root = tmp.path().join("photos");
        fs::create_dir_all(&root).unwrap();
        write_file(&root.join("alpha.jpg"), 50);
        write_file(&root.join("Beta.png"), 100);
        write_file(&root.join("gamma.JPG"), 150);
        write_file(&root.join("delta_1.bmp"), 200);
        write_file(&root.join("epsilon.webp"), 250);

        let (folder_id, summary) = index_folder(&mut catalog, &root);
        assert_eq!(summary.added, 5);

        let asc = page(
            &catalog,
            folder_id,
            &name_sort(SortDirection::Ascending),
            &ImageFilter::default(),
            0,
            100,
        );
        assert_eq!(asc.total, 5);
        assert_eq!(
            page_names(&asc),
            vec![
                "alpha.jpg",
                "Beta.png",
                "delta_1.bmp",
                "epsilon.webp",
                "gamma.JPG"
            ]
        );

        let desc = page(
            &catalog,
            folder_id,
            &name_sort(SortDirection::Descending),
            &ImageFilter::default(),
            0,
            100,
        );
        assert_eq!(
            page_names(&desc),
            vec![
                "gamma.JPG",
                "epsilon.webp",
                "delta_1.bmp",
                "Beta.png",
                "alpha.jpg"
            ]
        );

        let size_asc = page(
            &catalog,
            folder_id,
            &SortSpec {
                key: SortKey::Size,
                direction: SortDirection::Ascending,
            },
            &ImageFilter::default(),
            0,
            100,
        );
        assert_eq!(page_names(&size_asc)[0], "alpha.jpg");
        assert_eq!(page_names(&size_asc)[4], "epsilon.webp");

        // Paging keeps the filtered total, not the page length.
        let page_two = page(
            &catalog,
            folder_id,
            &name_sort(SortDirection::Ascending),
            &ImageFilter::default(),
            2,
            2,
        );
        assert_eq!(page_two.total, 5);
        assert_eq!(page_names(&page_two), vec!["delta_1.bmp", "epsilon.webp"]);

        let beyond = page(
            &catalog,
            folder_id,
            &name_sort(SortDirection::Ascending),
            &ImageFilter::default(),
            99,
            10,
        );
        assert!(beyond.items.is_empty());
        assert_eq!(beyond.total, 5);

        // Search is a case-insensitive substring match.
        let query = ImageFilter {
            query: "A".to_string(),
            ..ImageFilter::default()
        };
        let by_query = page(
            &catalog,
            folder_id,
            &name_sort(SortDirection::Ascending),
            &query,
            0,
            100,
        );
        assert_eq!(by_query.total, 4);

        let query = ImageFilter {
            query: "GAMMA".to_string(),
            ..ImageFilter::default()
        };
        assert_eq!(
            page(
                &catalog,
                folder_id,
                &name_sort(SortDirection::Ascending),
                &query,
                0,
                100
            )
            .total,
            1
        );

        // Format filter uses the canonical format ids, not the file extension.
        let formats = ImageFilter {
            formats: vec![ImageFormat::Jpeg],
            ..ImageFilter::default()
        };
        let by_format = page(
            &catalog,
            folder_id,
            &name_sort(SortDirection::Ascending),
            &formats,
            0,
            100,
        );
        assert_eq!(page_names(&by_format), vec!["alpha.jpg", "gamma.JPG"]);

        let formats = ImageFilter {
            formats: vec![ImageFormat::Jpeg, ImageFormat::Png],
            ..ImageFilter::default()
        };
        assert_eq!(
            page(
                &catalog,
                folder_id,
                &name_sort(SortDirection::Ascending),
                &formats,
                0,
                100
            )
            .total,
            3
        );

        // Favourites only.
        let gamma_id = image_id(&catalog, folder_id, "gamma.JPG");
        let alpha_id = image_id(&catalog, folder_id, "alpha.jpg");
        catalog.set_favorite(alpha_id, true).unwrap();
        let favorites = ImageFilter {
            favorites_only: true,
            ..ImageFilter::default()
        };
        let by_favorite = page(
            &catalog,
            folder_id,
            &name_sort(SortDirection::Ascending),
            &favorites,
            0,
            100,
        );
        assert_eq!(page_names(&by_favorite), vec!["alpha.jpg"]);

        // Missing images are hidden by default and opt-in via include_missing.
        catalog.set_missing(gamma_id, true).unwrap();
        let visible = page(
            &catalog,
            folder_id,
            &name_sort(SortDirection::Ascending),
            &ImageFilter::default(),
            0,
            100,
        );
        assert_eq!(visible.total, 4);
        assert!(!page_names(&visible).contains(&"gamma.JPG".to_string()));

        let with_missing = ImageFilter {
            include_missing: true,
            ..ImageFilter::default()
        };
        let all = page(
            &catalog,
            folder_id,
            &name_sort(SortDirection::Ascending),
            &with_missing,
            0,
            100,
        );
        assert_eq!(all.total, 5);
        assert!(page_names(&all).contains(&"gamma.JPG".to_string()));

        // Both filters combine with AND.
        let combined = ImageFilter {
            formats: vec![ImageFormat::Jpeg],
            include_missing: true,
            favorites_only: true,
            ..ImageFilter::default()
        };
        assert_eq!(
            page(
                &catalog,
                folder_id,
                &name_sort(SortDirection::Ascending),
                &combined,
                0,
                100
            )
            .total,
            1
        );
    }

    #[test]
    fn structured_search_combines_scoped_keywords_with_versioned_metadata() {
        let (tmp, mut catalog) = new_catalog();
        let root = tmp.path().join("assets");
        let clip = write_file(&root.join("旅行").join("clip.mp4"), 2048);
        write_file(&root.join("outside.png"), 90);
        let (folder, _) = index_folder(&mut catalog, &root);
        let scope = ImageFilter { max_directory_depth: Some(1), ..Default::default() };
        let rows = catalog.search_metadata_candidates(folder, &scope, 0, 1, 3).unwrap();
        assert_eq!(rows.len(), 2);
        let (video, mask) = rows.iter().find(|(item, _)| item.format.is_video()).unwrap();
        assert_eq!(*mask, 3);
        catalog.save_search_metadata(video, 1, &SearchMetadata {
            note: Some("已审核".into()),
            tags: Some("海岸".into()),
            rating: Some(4),
            ..Default::default()
        }).unwrap();
        catalog.save_search_metadata(video, 2, &SearchMetadata {
            width: Some(1920), height: Some(1080), duration_ms: Some(2900),
            ..Default::default()
        }).unwrap();
        catalog.set_favorite(video.id, true).unwrap();
        assert_eq!(catalog.search_metadata_candidates(folder, &scope, 0, 1, 3).unwrap().len(), 1);
        let search = |query: &str| ImageFilter { query: query.into(), ..scope.clone() };
        let matching = "旅行 海岸 已审核 in:folder,tag,note format:mp4 dimensions:1920x1080 size:>=2KB date:>=2000-01-01 duration:<3s rating:>=4 favorite:yes";
        assert_eq!(catalog.count_images(folder, &search(matching)).unwrap(), 1);
        let hits = catalog.search_hits(video.id, &search(matching)).unwrap();
        assert!(hits.contains("旅行 · 文件夹名"));
        assert!(hits.contains("海岸 · 标签"));
        assert!(hits.contains("已审核 · 备注"));
        assert!(hits.contains("rating:>=4"));
        assert_eq!(catalog.count_images(folder, &search("rating:2,4 dimensions:1280x720,1920x1080")).unwrap(), 1);
        assert_eq!(catalog.count_images(folder, &search("rating:2,5")).unwrap(), 0);
        assert_eq!(catalog.count_images(folder, &search("rating:0")).unwrap(), 1);
        assert_eq!(catalog.count_images(folder, &search("旅行 in:name")).unwrap(), 0);
        assert_eq!(catalog.count_images(folder, &search("已审核 favorite:no")).unwrap(), 0);
        assert_eq!(catalog.count_images(folder, &search("MP4 in:ext")).unwrap(), 1);

        write_file(&clip, 4096);
        index_folder(&mut catalog, &root);
        assert_eq!(catalog.count_images(folder, &search(matching)).unwrap(), 0);
        catalog.save_search_metadata(video, 3, &SearchMetadata { rating: Some(5), ..Default::default() }).unwrap();
        assert_eq!(catalog.count_images(folder, &search("rating:5")).unwrap(), 0);
        assert_eq!(catalog.search_metadata_candidates(folder, &scope, 0, 0, 3).unwrap().len(), 1);
    }

    #[test]
    fn query_escapes_like_wildcards() {
        let (tmp, mut catalog) = new_catalog();
        let root = tmp.path().join("photos");
        fs::create_dir_all(&root).unwrap();
        write_file(&root.join("under_score.jpg"), 1);
        write_file(&root.join("underXscore.jpg"), 1);
        write_file(&root.join("100%_done.jpg"), 1);
        write_file(&root.join("plain.jpg"), 1);

        let (folder_id, _) = index_folder(&mut catalog, &root);

        let search = |query: &str| {
            let filter = ImageFilter {
                query: query.to_string(),
                ..ImageFilter::default()
            };
            page(
                &catalog,
                folder_id,
                &name_sort(SortDirection::Ascending),
                &filter,
                0,
                100,
            )
            .total
        };

        assert_eq!(search("under_score"), 1);
        assert_eq!(search("under%score"), 0);
        assert_eq!(search("_"), 2); // under_score + 100%_done, not underXscore
        assert_eq!(search("%"), 1); // only the literal percent name
        assert_eq!(search("under_"), 1); // literal underscore, not a wildcard
    }

    #[test]
    fn neighbor_navigation_follows_sort_and_filter() {
        let (tmp, mut catalog) = new_catalog();
        let root = tmp.path().join("photos");
        fs::create_dir_all(&root).unwrap();
        for name in ["a.jpg", "b.jpg", "c.jpg", "d.jpg", "e.jpg"] {
            write_file(&root.join(name), 10);
        }

        let (folder_id, _) = index_folder(&mut catalog, &root);
        let filter = ImageFilter::default();
        let sort = name_sort(SortDirection::Ascending);
        let ids: Vec<i64> = catalog
            .images_page(folder_id, &sort, &filter, 0, 100)
            .unwrap()
            .items
            .iter()
            .map(|image| image.id)
            .collect();
        assert_eq!(ids.len(), 5);

        for window in ids.windows(2) {
            let next = catalog
                .neighbor(folder_id, &sort, &filter, window[0], 1)
                .unwrap();
            assert_eq!(next.map(|image| image.id), Some(window[1]));
            let previous = catalog
                .neighbor(folder_id, &sort, &filter, window[1], -1)
                .unwrap();
            assert_eq!(previous.map(|image| image.id), Some(window[0]));
        }
        assert!(
            catalog
                .neighbor(folder_id, &sort, &filter, ids[0], -1)
                .unwrap()
                .is_none()
        );
        assert!(
            catalog
                .neighbor(folder_id, &sort, &filter, ids[4], 1)
                .unwrap()
                .is_none()
        );

        // Descending display order: the same ids walk backwards.
        let desc = name_sort(SortDirection::Descending);
        let desc_ids: Vec<i64> = catalog
            .images_page(folder_id, &desc, &filter, 0, 100)
            .unwrap()
            .items
            .iter()
            .map(|image| image.id)
            .collect();
        assert_eq!(desc_ids, ids.iter().rev().copied().collect::<Vec<_>>());
        assert_eq!(
            catalog
                .neighbor(folder_id, &desc, &filter, desc_ids[0], 1)
                .unwrap()
                .map(|i| i.id),
            Some(desc_ids[1])
        );

        // A filtered-out anchor has no neighbour, and missing rows are skipped.
        catalog.set_missing(ids[2], true).unwrap();
        assert!(
            catalog
                .neighbor(folder_id, &sort, &filter, ids[2], 1)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            catalog
                .neighbor(folder_id, &sort, &filter, ids[1], 1)
                .unwrap()
                .map(|i| i.id),
            Some(ids[3])
        );
        let with_missing = ImageFilter {
            include_missing: true,
            ..ImageFilter::default()
        };
        assert_eq!(
            catalog
                .neighbor(folder_id, &sort, &with_missing, ids[1], 1)
                .unwrap()
                .map(|i| i.id),
            Some(ids[2])
        );
    }

    #[test]
    fn favorite_and_edit_session_round_trip() {
        let (tmp, mut catalog) = new_catalog();
        let root = tmp.path().join("photos");
        fs::create_dir_all(&root).unwrap();
        write_file(&root.join("a.jpg"), 10);
        write_file(&root.join("b.jpg"), 10);

        let (folder_id, _) = index_folder(&mut catalog, &root);
        let a_id = image_id(&catalog, folder_id, "a.jpg");
        let b_id = image_id(&catalog, folder_id, "b.jpg");

        assert!(!catalog.get_image(a_id).unwrap().unwrap().favorite);
        catalog.set_favorite(a_id, true).unwrap();
        assert!(catalog.get_image(a_id).unwrap().unwrap().favorite);
        assert_eq!(catalog.db_stats().unwrap().favorites, 1);
        catalog.set_favorite(a_id, false).unwrap();
        assert_eq!(catalog.db_stats().unwrap().favorites, 0);

        // Absent session -> defaults.
        let missing_session = catalog.load_edit_session(b_id).unwrap();
        assert_eq!(missing_session, EditSession::new());
        assert_eq!(missing_session.revision, 0);
        assert_eq!(missing_session.updated_at_ms, 0);

        let params = EditParams {
            rotation: Rotation::Cw90,
            exposure: 1.25,
            saturation: -0.5,
            ..EditParams::default()
        };
        catalog.save_edit_session(b_id, &params, 7).unwrap();
        let loaded = catalog.load_edit_session(b_id).unwrap();
        assert_eq!(loaded.params, params.normalized());
        assert_eq!(loaded.revision, 7);
        assert!(loaded.updated_at_ms > 0);

        // Re-saving replaces the row instead of failing on the primary key.
        let params = EditParams {
            contrast: 0.25,
            ..EditParams::default()
        };
        catalog.save_edit_session(b_id, &params, 8).unwrap();
        let loaded = catalog.load_edit_session(b_id).unwrap();
        assert_eq!(loaded.params, params.normalized());
        assert_eq!(loaded.revision, 8);

        // Out-of-range values are clamped on the way in.
        let wild = EditParams {
            exposure: 9.0,
            ..EditParams::default()
        };
        catalog.save_edit_session(b_id, &wild, 9).unwrap();
        assert_eq!(
            catalog.load_edit_session(b_id).unwrap().params.exposure,
            3.0
        );
    }

    #[test]
    fn conversion_respects_selection_hidden_paths_and_media_type() {
        let (tmp, mut catalog) = new_catalog();
        let root = tmp.path().join("photos");
        for file in ["a.jpg", "b.png", "hidden.jpg", "video.mp4"] {
            write_file(&root.join(file), 10);
        }
        let (folder, _) = index_folder(&mut catalog, &root);
        let filter = ImageFilter {
            excluded_paths: vec![root.join("hidden.jpg").canonicalize().unwrap()],
            ..Default::default()
        };
        let sort = SortSpec::default();
        let b = image_id(&catalog, folder, "b.png");
        assert_eq!(catalog.conversion_inputs(folder, &sort, &filter, None).unwrap().len(), 2);
        let selected = catalog.conversion_inputs(folder, &sort, &filter, Some(&[b])).unwrap();
        assert_eq!(selected, vec![(b, root.join("b.png").canonicalize().unwrap())]);
        assert!(catalog.conversion_inputs(folder, &sort, &filter, Some(&[])).unwrap().is_empty());
    }

    #[test]
    fn update_probe_persists_dimensions_and_clears_missing() {
        let (tmp, mut catalog) = new_catalog();
        let root = tmp.path().join("photos");
        fs::create_dir_all(&root).unwrap();
        write_file(&root.join("a.jpg"), 10);

        let (folder_id, _) = index_folder(&mut catalog, &root);
        let a_id = image_id(&catalog, folder_id, "a.jpg");
        catalog.set_missing(a_id, true).unwrap();

        let info = ImageInfo {
            width: 1920,
            height: 1080,
            format: ImageFormat::Jpeg,
            orientation: 6,
            has_alpha: false,
            animated: false,
            frames: 1,
        };
        let path = root.join("a.jpg").canonicalize().unwrap();
        let version = (10, path.metadata().unwrap().modified().unwrap());
        assert!(catalog.update_probe(a_id, &path, version, &info).unwrap());

        let meta = catalog.get_image(a_id).unwrap().unwrap();
        assert_eq!(meta.width, Some(1920));
        assert_eq!(meta.height, Some(1080));
        assert_eq!(meta.orientation, 6);
        assert_eq!(meta.format, ImageFormat::Jpeg);
        assert!(!meta.missing);

        write_file(&path, 20);
        index_folder(&mut catalog, &root);
        let changed = catalog.get_image(a_id).unwrap().unwrap();
        assert_eq!((changed.width, changed.height, changed.orientation), (None, None, 1));
        assert!(!catalog.update_probe(a_id, &path, version, &info).unwrap());
    }

    #[test]
    fn get_image_builds_path_and_metadata() {
        let (tmp, mut catalog) = new_catalog();
        let root = tmp.path().join("photos");
        fs::create_dir_all(&root).unwrap();
        let file = write_file(&root.join("nested/photo.png"), 42);

        let (folder_id, _) = index_folder(&mut catalog, &root);
        let id = image_id(&catalog, folder_id, "photo.png");
        let meta = catalog.get_image(id).unwrap().unwrap();

        assert_eq!(meta.path, fs::canonicalize(&file).unwrap());
        assert_eq!(meta.dir, fs::canonicalize(&file).unwrap().parent().unwrap());
        assert_eq!(meta.file_name, "photo.png");
        assert_eq!(meta.size_bytes, 42);
        assert!(meta.modified_ns > 0);
        assert_eq!(meta.format, ImageFormat::Png);
        assert_eq!(meta.orientation, 1);
        assert!(!meta.favorite);
        assert!(!meta.missing);
        assert!(meta.dimension_text().is_none());
        assert!(catalog.get_image(999_999).unwrap().is_none());
    }

    #[test]
    fn db_stats_and_distinct_formats() {
        let (tmp, mut catalog) = new_catalog();
        let root = tmp.path().join("photos");
        fs::create_dir_all(&root).unwrap();
        write_file(&root.join("a.jpg"), 10);
        write_file(&root.join("b.png"), 20);
        write_file(&root.join("c.webp"), 30);

        let (folder_id, _) = index_folder(&mut catalog, &root);
        let a_id = image_id(&catalog, folder_id, "a.jpg");
        catalog.set_favorite(a_id, true).unwrap();
        catalog.touch_folder_scan(folder_id).unwrap();

        let stats = catalog.db_stats().unwrap();
        assert_eq!(stats.images, 3);
        assert_eq!(stats.folders, 1);
        assert_eq!(stats.favorites, 1);
        assert!(stats.db_bytes > 0);

        assert_eq!(
            catalog.distinct_formats().unwrap(),
            vec![ImageFormat::Jpeg, ImageFormat::Png, ImageFormat::WebP]
        );
    }

    #[test]
    fn count_images_matches_page_total() {
        let (tmp, mut catalog) = new_catalog();
        let root = tmp.path().join("photos");
        fs::create_dir_all(&root).unwrap();
        write_file(&root.join("a.jpg"), 1);
        write_file(&root.join("b.png"), 1);

        let (folder_id, _) = index_folder(&mut catalog, &root);
        let filter = ImageFilter {
            formats: vec![ImageFormat::Jpeg],
            ..ImageFilter::default()
        };
        assert_eq!(catalog.count_images(folder_id, &filter).unwrap(), 1);
        assert_eq!(
            catalog
                .count_images(folder_id, &ImageFilter::default())
                .unwrap(),
            2
        );
        assert_eq!(
            page(
                &catalog,
                folder_id,
                &name_sort(SortDirection::Ascending),
                &filter,
                0,
                10
            )
            .total,
            1
        );
    }

    #[test]
    fn limit_is_clamped() {
        let (tmp, mut catalog) = new_catalog();
        let root = tmp.path().join("photos");
        fs::create_dir_all(&root).unwrap();
        for index in 0..3 {
            write_file(&root.join(format!("img{index}.jpg")), 1);
        }
        let (folder_id, _) = index_folder(&mut catalog, &root);
        let sort = name_sort(SortDirection::Ascending);

        assert_eq!(
            page(&catalog, folder_id, &sort, &ImageFilter::default(), 0, 0)
                .items
                .len(),
            1
        );
        assert_eq!(
            page(
                &catalog,
                folder_id,
                &sort,
                &ImageFilter::default(),
                0,
                10_000
            )
            .items
            .len(),
            3
        );
    }

    #[test]
    fn update_saved_image_refreshes_metadata_and_clears_missing() {
        let (tmp, mut catalog) = new_catalog();
        let root = tmp.path().join("edit_root");
        fs::create_dir_all(&root).unwrap();
        let file = root.join("photo.png");
        write_file(&file, 100);
        let canonical = file.canonicalize().unwrap();
        let (folder_id, _) = index_folder(&mut catalog, &root);
        let img = catalog.image_at_path(&canonical).unwrap().unwrap();
        catalog.set_missing(img.id, true).unwrap();

        let new_time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let info = gimage_core::ImageInfo {
            width: 640,
            height: 480,
            orientation: 1,
            has_alpha: true,
            format: ImageFormat::Png,
            animated: false,
            frames: 1,
        };
        assert!(
            catalog
                .update_saved_image(img.id, &canonical, (2048, new_time), &info)
                .unwrap()
        );
        let updated = catalog.image_at_path(&canonical).unwrap().unwrap();
        assert_eq!(updated.size_bytes, 2048);
        assert_eq!(updated.width, Some(640));
        assert_eq!(updated.height, Some(480));
        assert!(!updated.missing);
        assert_eq!(
            catalog
                .count_images(folder_id, &ImageFilter::default())
                .unwrap(),
            1
        );
    }

    #[test]
    fn remap_paths_updates_folder_membership_across_directories() {
        let (tmp, mut catalog) = new_catalog();
        let a = tmp.path().join("a");
        let b = tmp.path().join("b");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        let old = a.join("pic.png");
        write_file(&old, 12);
        let old_canonical = old.canonicalize().unwrap();
        let (folder_a, _) = index_folder(&mut catalog, &a);
        let (folder_b, _) = index_folder(&mut catalog, &b);
        let id = catalog.image_at_path(&old_canonical).unwrap().unwrap().id;
        catalog.set_favorite(id, true).unwrap();

        let moved = b.join("moved.png");
        fs::rename(&old, &moved).unwrap();
        let moved_canonical = moved.canonicalize().unwrap();
        catalog
            .remap_paths(&[(old_canonical, moved_canonical.clone())])
            .unwrap();

        assert_eq!(
            catalog
                .count_images(folder_a, &ImageFilter::default())
                .unwrap(),
            0
        );
        assert_eq!(
            catalog
                .count_images(folder_b, &ImageFilter::default())
                .unwrap(),
            1
        );
        let reloaded = catalog.image_at_path(&moved_canonical).unwrap().unwrap();
        assert_eq!(reloaded.id, id);
        assert!(reloaded.favorite);
    }

    #[test]
    fn wal_reader_can_query_while_writer_holds_an_uncommitted_transaction() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("wal-concurrent.sqlite3");
        let mut writer = Catalog::open(&db).unwrap();
        let root = tmp.path().join("photos");
        fs::create_dir_all(&root).unwrap();
        let shot = root.join("shot.jpg");
        write_file(&shot, 42);
        let (folder_id, _) = index_folder(&mut writer, &root);
        let reader = Catalog::open_reader(&db).unwrap();
        let tx = writer.conn.transaction().unwrap();
        tx.execute("UPDATE images SET missing=1 WHERE folder_id=?1", [folder_id]).unwrap();
        let start = std::time::Instant::now();
        for _ in 0..1000 {
            assert_eq!(reader.count_images(folder_id, &ImageFilter::default()).unwrap(), 1);
        }
        eprintln!("1000 actual WAL reader queries during an uncommitted writer: {:?}", start.elapsed());
        tx.commit().unwrap();
        assert_eq!(reader.count_images(folder_id, &ImageFilter::default()).unwrap(), 0);
    }

    #[test]
    fn wal_reader_observes_committed_writes_without_blocking() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("wal.sqlite3");
        let mut writer = Catalog::open(&db).unwrap();
        let reader = Catalog::open_reader(&db).unwrap();
        let root = tmp.path().join("photos");
        fs::create_dir_all(&root).unwrap();
        let shot = root.join("shot.jpg");
        write_file(&shot, 42);
        let shot_canonical = shot.canonicalize().unwrap();
        let (folder_id, _) = index_folder(&mut writer, &root);

        assert_eq!(
            reader
                .count_images(folder_id, &ImageFilter::default())
                .unwrap(),
            1
        );
        assert!(reader.image_at_path(&shot_canonical).unwrap().is_some());
    }
}
