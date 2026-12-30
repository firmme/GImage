use std::path::PathBuf;

use gimage_core::{ImageInfo, ImageMeta, RgbaImage};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderKind {
    Preview,
    Editor,
    Conversion,
}

/// A full task-row snapshot; the UI maps it 1:1 onto the Slint model.
#[derive(Clone, Debug)]
pub struct TaskSnapshot {
    pub id: u64,
    pub title: String,
    pub detail: String,
    pub status: String,
    pub progress: f32,
    pub done: usize,
    pub total: usize,
    pub failed: usize,
    /// 0 queued, 1 running, 2 done, 3 partial, 4 failed, 5 canceled, 6 interrupted
    pub state: i32,
    pub cancelable: bool,
    pub retryable: bool,
}

#[derive(Clone, Debug)]
pub struct ScanReport {
    pub max_image_depth: usize,
    pub added: u32,
    pub updated: u32,
    pub removed: u32,
    pub canceled: bool,
    pub truncated: bool,
    pub errors: u64,
    pub total: u64,
    pub elapsed_ms: u64,
}

#[derive(Clone, Debug)]
pub struct FolderSummary {
    pub id: i64,
    pub name: String,
    pub path: String,
    pub count: i64,
}

#[derive(Debug)]
pub struct ChildFolderInfo {
    pub path: PathBuf,
    pub media: i32,
    pub media_bytes: u64,
    pub color_index: i32,
    pub pinned: bool,
    pub covers: Vec<gimage_catalog::ScannedFile>,
}

#[derive(Debug, Default)]
pub struct DirectoryStats {
    pub directories: u64,
    pub files: u64,
    pub bytes: u64,
    pub types: Vec<(String, u64, u64)>,
    pub partial: bool,
}

#[derive(Debug)]
pub enum AppEvent {
    ClipboardPaths(Vec<crate::ui::clipboard_preview::ClipboardItem>),
    LibraryTreeReady { serial: u64, rows: Vec<crate::LibraryRow>, paths: Vec<PathBuf>, libraries: Vec<crate::LibraryRow> },
    LibraryValidated { smb: bool, result: Result<PathBuf, String> },
    TreeBranchesReady { serial: u64, branches: Vec<PathBuf> },
    FileOperationFinished {
        generation: u64,
        result: crate::transfer::FileOperationResult,
        changes: crate::folder_watch::FolderChanges,
        intake: bool,
        entry: crate::file_history::Entry,
        replay: Option<crate::file_history::Replay>,
        replayed_assets: Vec<crate::intake_watch::Asset>,
    },
    WatchDirectoryValidated(Result<PathBuf, String>),
    InboxFolderMoveReady(Result<crate::ui::inbox::InboxFolderMove, String>),
    InboxTreeReady { serial: u64, rows: Vec<crate::InboxFolderRow> },
    InboxChanged { revision: u64, snapshot: crate::intake_watch::WatchSnapshot },
    InboxBrowserReady(crate::ui::inbox::InboxBrowserReady),
    UpdateChecked { result: Result<Option<crate::updater::Update>, String>, automatic: bool },
    UpdateDownloaded(Result<crate::updater::StagedUpdate, String>),
    DroppedBrowser {
        request: u64, generation: u64, page: i32, preview: bool,
        result: Result<(crate::core::FolderSession, Vec<ImageMeta>), String>,
    },
    DroppedConversion { token: u64, items: Result<Vec<crate::core::TaskItem>, String> },
    BrowserAllSelected { generation: u64, request: u64, ids: Result<Vec<i64>, String>, include_folders: bool },
    RenameLoaded { token: u64, entries: Result<(Vec<crate::ui::rename_page::RenameEntry>, usize), String> },
    RenamePreview { token: u64, revision: u64, order: Vec<usize>, targets: Result<Vec<Option<String>>, String> },
    SettingsStats { cache: String, catalog: String, engine: String },
    ConversionLoaded {
        token: u64,
        items: Result<Vec<crate::core::TaskItem>, String>,
    },
    OpenFileFailed { generation: u64, path: PathBuf, error: String, missing: bool },
    CopyImage(Result<RgbaImage, String>),
    EditSaved {
        id: i64,
        path: PathBuf,
        result: Result<Option<(crate::util::FileVersion, ImageInfo)>, String>,
    },
    AssetDetailsReady { revision: u64, details: crate::util::AssetDetails },
    ScanProgress {
        generation: u64,
        scanned: u64,
        found: u64,
        current: String,
    },
    ScanFinished {
        generation: u64,
        report: Result<ScanReport, String>,
    },
    DirectoryContents { generation: u64, children: Vec<ChildFolderInfo>, descendants: bool, split_subassets: bool, sort: gimage_core::SortSpec },
    DirectoryStats { generation: u64, stats: Result<DirectoryStats, String> },
    FolderCardOrder { revision: u64, parent: PathBuf, paths: Vec<PathBuf> },
    PageReady {
        generation: u64,
        offset: u32,
        total: u64,
        items: Vec<ImageMeta>,
    },
    PageFailed {
        generation: u64,
        error: String,
    },
    ThumbnailCacheHit,
    Thumbnail {
        request: crate::core::ThumbRequest,
        result: Result<std::sync::Arc<RgbaImage>, String>,
    },
    ProbeReady {
        id: i64,
        path: PathBuf,
        version: crate::util::FileVersion,
        info: ImageInfo,
    },
    RenderReady {
        seq: u64,
        kind: RenderKind,
        id: i64,
        image: slint::SharedPixelBuffer<slint::Rgba8Pixel>,
    },
    PreviewTilesReady {
        seq: u64,
        id: i64,
        width: u32,
        height: u32,
        tiles: Vec<crate::preview_buffer::PreviewPixelTile>,
    },
    RenderFailed {
        seq: u64,
        kind: RenderKind,
        path: PathBuf,
        error: String,
        missing: bool,
    },
    Task(TaskSnapshot),
    Toast {
        message: String,
        error: bool,
    },
    LibraryUpdated {
        folders: Vec<FolderSummary>,
        stats: String,
    },
    CacheMaintained { cleared: bool, budget: u64, result: Result<String, String> },
    BatchRenamed {
        moves: Vec<(PathBuf, PathBuf)>,
        history: crate::file_history::Entry,
    },
}
