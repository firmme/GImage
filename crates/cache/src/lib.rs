//! Two-level thumbnail cache.
//!
//! Level 1: a byte-budgeted O(1) in-memory LRU of decoded RGBA thumbnails.
//! Level 2: one file per thumbnail on disk, written via temp-file + rename so a
//! crash can never leave a half-written entry visible.
//!
//! The cache key includes the file size and mtime, so editing or replacing a
//! source image invalidates its thumbnails without any explicit bookkeeping.

use std::collections::HashMap;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use gimage_core::RgbaImage;
use image::codecs::{jpeg::JpegEncoder, png::PngEncoder};
use image::{
    DynamicImage, ExtendedColorType, ImageDecoder, ImageEncoder, ImageFormat, ImageReader,
};
use parking_lot::Mutex;

/// Bump when the thumbnail pipeline or hash format changes, to invalidate all cached images.
pub const CACHE_VERSION: u32 = 3;

const CACHE_EXT: &str = "gthc";
const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn jpeg_limit(edge: u32) -> usize {
    match edge {
        0..=160 => 24 * 1024,
        161..=320 => 64 * 1024,
        _ => 160 * 1024,
    }
}

fn png_limit(edge: u32) -> usize {
    match edge {
        0..=160 => 96 * 1024,
        161..=320 => 256 * 1024,
        _ => 512 * 1024,
    }
}

fn fnv1a_update(mut hash: u64, bytes: &[u8]) -> u64 {
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ThumbKey {
    pub path_hash: u64,
    pub file_size: u64,
    pub mtime_ns: i64,
    pub max_edge: u32,
    pub version: u32,
}

impl ThumbKey {
    pub fn for_path(path: &Path, file_size: u64, mtime_ns: i64, max_edge: u32) -> Self {
        Self {
            path_hash: hash_path(path),
            file_size,
            mtime_ns,
            max_edge,
            version: CACHE_VERSION,
        }
    }

    fn legacy_v2_stem(&self, path: &Path) -> Option<String> {
        use gimage_core::ImageFormat::*;
        // The ordinary raster thumbnail pipeline is compatible. Native
        // formats, documents and videos with changed decoders must regenerate.
        if self.version != CACHE_VERSION || self.path_hash != hash_path(path) || !matches!(
            gimage_core::ImageFormat::from_path(path),
            Some(Jpeg | Png | WebP | Gif | Bmp | Tiff | Ico)
        ) {
            return None;
        }
        let mut path_hasher = DefaultHasher::new();
        path.hash(&mut path_hasher);
        let old = Self { path_hash: path_hasher.finish(), version: 2, ..self.clone() };
        let mut key_hasher = DefaultHasher::new();
        old.hash(&mut key_hasher);
        Some(format!("{:016x}", key_hasher.finish()))
    }

    fn file_stem(&self) -> String {
        let mut h = FNV_OFFSET_BASIS;
        h = fnv1a_update(h, &self.path_hash.to_le_bytes());
        h = fnv1a_update(h, &self.file_size.to_le_bytes());
        h = fnv1a_update(h, &self.mtime_ns.to_le_bytes());
        h = fnv1a_update(h, &self.max_edge.to_le_bytes());
        h = fnv1a_update(h, &self.version.to_le_bytes());
        format!("{h:016x}")
    }
}

/// Stable deterministic 64-bit hash of a path across runs and Rust compiler upgrades.
pub fn hash_path(path: &Path) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        fnv1a_update(FNV_OFFSET_BASIS, path.as_os_str().as_bytes())
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let mut h = FNV_OFFSET_BASIS;
        for unit in path.as_os_str().encode_wide() {
            h = fnv1a_update(h, &unit.to_le_bytes());
        }
        h
    }
    #[cfg(not(any(unix, windows)))]
    {
        fnv1a_update(FNV_OFFSET_BASIS, path.to_string_lossy().as_bytes())
    }
}

#[derive(Clone, Debug, Default)]
pub struct CacheStats {
    pub memory_bytes: usize,
    pub memory_items: usize,
    pub disk_bytes: u64,
    pub disk_files: usize,
    pub disk_hits: u64,
    pub memory_hits: u64,
    pub misses: u64,
}

struct LruNode {
    key: ThumbKey,
    image: Arc<RgbaImage>,
    bytes: usize,
    prev: Option<usize>,
    next: Option<usize>,
}

/// O(1) doubly-linked intrusive LRU cache backed by a slot vector and free list.
struct MemCache {
    index: HashMap<ThumbKey, usize>,
    nodes: Vec<Option<LruNode>>,
    free: Vec<usize>,
    head: Option<usize>, // most recently used
    tail: Option<usize>, // least recently used
    budget: usize,
    used: usize,
}

impl MemCache {
    fn new(budget: usize) -> Self {
        Self {
            index: HashMap::new(),
            nodes: Vec::new(),
            free: Vec::new(),
            head: None,
            tail: None,
            budget,
            used: 0,
        }
    }

    fn len(&self) -> usize {
        self.index.len()
    }

    fn detach(&mut self, idx: usize) {
        let (prev, next) = {
            let node = self.nodes[idx].as_ref().expect("valid LRU node");
            (node.prev, node.next)
        };
        if let Some(p) = prev {
            self.nodes[p].as_mut().expect("valid prev node").next = next;
        } else {
            self.head = next;
        }
        if let Some(n) = next {
            self.nodes[n].as_mut().expect("valid next node").prev = prev;
        } else {
            self.tail = prev;
        }
        let node = self.nodes[idx].as_mut().expect("valid LRU node");
        node.prev = None;
        node.next = None;
    }

    fn attach_front(&mut self, idx: usize) {
        let old_head = self.head;
        {
            let node = self.nodes[idx].as_mut().expect("valid LRU node");
            node.prev = None;
            node.next = old_head;
        }
        if let Some(h) = old_head {
            self.nodes[h].as_mut().expect("valid head node").prev = Some(idx);
        } else {
            self.tail = Some(idx);
        }
        self.head = Some(idx);
    }

    fn remove_idx(&mut self, idx: usize) {
        self.detach(idx);
        if let Some(node) = self.nodes[idx].take() {
            self.used = self.used.saturating_sub(node.bytes);
            self.index.remove(&node.key);
            self.free.push(idx);
        }
    }

    fn evict_to_budget(&mut self, extra_bytes: usize) {
        while self.used.saturating_add(extra_bytes) > self.budget {
            let Some(victim) = self.tail else {
                break;
            };
            self.remove_idx(victim);
        }
    }

    fn get(&mut self, key: &ThumbKey) -> Option<Arc<RgbaImage>> {
        let idx = *self.index.get(key)?;
        if self.head != Some(idx) {
            self.detach(idx);
            self.attach_front(idx);
        }
        self.nodes[idx].as_ref().map(|node| node.image.clone())
    }

    fn put(&mut self, key: ThumbKey, image: Arc<RgbaImage>) {
        let bytes = image.byte_len();
        if bytes > self.budget {
            return;
        }
        if let Some(&idx) = self.index.get(&key) {
            self.remove_idx(idx);
        }
        self.evict_to_budget(bytes);
        let node = LruNode {
            key: key.clone(),
            image,
            bytes,
            prev: None,
            next: None,
        };
        let idx = if let Some(slot) = self.free.pop() {
            self.nodes[slot] = Some(node);
            slot
        } else {
            let slot = self.nodes.len();
            self.nodes.push(Some(node));
            slot
        };
        self.index.insert(key, idx);
        self.attach_front(idx);
        self.used = self.used.saturating_add(bytes);
    }

    fn set_budget(&mut self, budget: usize) {
        self.budget = budget;
        self.evict_to_budget(0);
    }

    fn clear(&mut self) {
        self.index.clear();
        self.nodes.clear();
        self.free.clear();
        self.head = None;
        self.tail = None;
        self.used = 0;
    }
}

pub struct ThumbnailCache {
    root: PathBuf,
    mem: Mutex<MemCache>,
    memory_hits: AtomicU64,
    disk_hits: AtomicU64,
    misses: AtomicU64,
    disk: Mutex<DiskState>,
    epoch: AtomicU64,
}

struct DiskState {
    bytes: u64,
    files: usize,
    budget: u64,
}

impl ThumbnailCache {
    /// Creates the cache directory and removes leftover temp files.
    pub fn new(root: PathBuf, memory_budget_bytes: usize) -> io::Result<Self> {
        fs::create_dir_all(&root)?;
        remove_stale_temp_files(&root);
        let (bytes, files) = disk_usage(&root)?;
        Ok(Self {
            root,
            mem: Mutex::new(MemCache::new(memory_budget_bytes)),
            memory_hits: AtomicU64::new(0),
            disk_hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            disk: Mutex::new(DiskState {
                bytes,
                files,
                budget: u64::MAX,
            }),
            epoch: AtomicU64::new(0),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn file_path(&self, key: &ThumbKey) -> PathBuf {
        self.root.join(format!("{}.{CACHE_EXT}", key.file_stem()))
    }

    /// Fast in-memory LRU lookup only (no disk I/O). Safe to call on the UI thread.
    pub fn get_memory(&self, key: &ThumbKey) -> Option<Arc<RgbaImage>> {
        let hit = self.mem.lock().get(key);
        if hit.is_some() {
            self.memory_hits.fetch_add(1, Ordering::Relaxed);
        }
        hit
    }

    /// Memory hit -> disk hit -> miss. Disk hits are promoted into memory.
    pub fn get(&self, key: &ThumbKey) -> Option<Arc<RgbaImage>> {
        self.get_inner(key, None)
    }

    /// Reuse compatible pre-v3 disk entries on demand. No rescan of the
    /// library, no source decode and no re-encoding of a valid cache image.
    pub fn get_for_path(&self, key: &ThumbKey, path: &Path) -> Option<Arc<RgbaImage>> {
        self.get_inner(key, Some(path))
    }

    fn get_inner(&self, key: &ThumbKey, source_path: Option<&Path>) -> Option<Arc<RgbaImage>> {
        let epoch = self.epoch();
        if let Some(hit) = self.mem.lock().get(key) {
            self.memory_hits.fetch_add(1, Ordering::Relaxed);
            return Some(hit);
        }
        let current = self.file_path(key);
        let disk_hit = self.read_disk_path(&current, key.max_edge).or_else(|| {
            let legacy = self.root.join(format!("{}.{CACHE_EXT}", key.legacy_v2_stem(source_path?)?));
            let image = self.read_disk_path(&legacy, key.max_edge)?;
            let _disk = self.disk.lock();
            if epoch == self.epoch() && !current.exists() {
                // Same directory rename: byte and file counts stay unchanged.
                let _ = fs::rename(&legacy, &current);
            }
            Some(image)
        });
        match disk_hit {
            Some(image) => {
                let image = Arc::new(image);
                self.put_memory(key, image.clone(), epoch);
                self.disk_hits.fetch_add(1, Ordering::Relaxed);
                Some(image)
            }
            None => {
                self.misses.fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }

    /// Disk write is best-effort: a failure must not break browsing.
    pub fn put(&self, key: &ThumbKey, image: Arc<RgbaImage>) {
        let epoch = self.epoch();
        self.put_memory(key, image.clone(), epoch);
        self.persist(key, &image, epoch);
    }

    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    pub fn put_memory(&self, key: &ThumbKey, image: Arc<RgbaImage>, epoch: u64) {
        let mut mem = self.mem.lock();
        if epoch == self.epoch() {
            mem.put(key.clone(), image);
        }
    }

    pub fn set_memory_budget(&self, budget: usize) {
        self.mem.lock().set_budget(budget);
    }

    pub fn persist(&self, key: &ThumbKey, image: &RgbaImage, epoch: u64) {
        if epoch != self.epoch() {
            return;
        }
        let encoded = match encode_thumbnail(image, key.max_edge) {
            Ok(Some(encoded)) => encoded,
            Ok(None) => return,
            Err(err) => {
                tracing::warn!(error = %err, "thumbnail cache encoding failed");
                return;
            }
        };
        let mut disk = self.disk.lock();
        if epoch != self.epoch() || encoded.len() as u64 > disk.budget {
            return;
        }
        let path = self.file_path(key);
        let previous = path.metadata().ok().map(|meta| meta.len());
        match write_disk(&path, &encoded) {
            Ok(()) => {
                match previous {
                    Some(old) => disk.bytes = disk.bytes.saturating_sub(old) + encoded.len() as u64,
                    None => {
                        disk.bytes = disk.bytes.saturating_add(encoded.len() as u64);
                        disk.files = disk.files.saturating_add(1);
                    }
                }
                if disk.bytes > disk.budget {
                    let target = disk.budget - disk.budget / 10;
                    if let Err(err) = self.prune_locked(&mut disk, target) {
                        tracing::warn!(error = %err, "thumbnail cache pruning failed");
                    }
                }
            }
            Err(err) => tracing::warn!(error = %err, "thumbnail disk cache write failed"),
        }
    }

    fn read_disk_path(&self, path: &Path, max_edge: u32) -> Option<RgbaImage> {
        let max_bytes = png_limit(max_edge);
        let mut file = fs::File::open(path).ok()?;
        let mut bytes = Vec::new();
        let read_ok = (&mut file)
            .take((max_bytes + 1) as u64)
            .read_to_end(&mut bytes)
            .is_ok();
        drop(file);
        if !read_ok {
            return None;
        }
        if bytes.len() > max_bytes {
            self.remove_corrupt_file(path);
            return None;
        }
        let Some(image) = decode_cached_bytes(bytes, max_edge) else {
            self.remove_corrupt_file(path);
            return None;
        };
        Some(image)
    }

    fn remove_corrupt_file(&self, path: &Path) {
        let mut disk = self.disk.lock();
        let len = path.metadata().ok().map(|m| m.len());
        if fs::remove_file(path).is_ok()
            && let Some(len) = len
        {
            disk.bytes = disk.bytes.saturating_sub(len);
            disk.files = disk.files.saturating_sub(1);
        }
    }

    pub fn stats(&self) -> CacheStats {
        let (memory_bytes, memory_items) = {
            let mem = self.mem.lock();
            (mem.used, mem.len())
        };
        let (disk_bytes, disk_files) = {
            let disk = self.disk.lock();
            (disk.bytes, disk.files)
        };
        CacheStats {
            memory_bytes,
            memory_items,
            disk_bytes,
            disk_files,
            memory_hits: self.memory_hits.load(Ordering::Relaxed),
            disk_hits: self.disk_hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
        }
    }

    /// Deletes oldest entries until the cache fits `max_bytes`.
    /// Returns the number of bytes freed.
    pub fn set_disk_budget(&self, max_bytes: u64) -> io::Result<u64> {
        let mut disk = self.disk.lock();
        disk.budget = max_bytes;
        self.prune_locked(&mut disk, max_bytes)
    }

    fn prune_locked(&self, disk: &mut DiskState, max_bytes: u64) -> io::Result<u64> {
        let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let entry = match entry {
                Ok(entry) => entry,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err),
            };
            let meta = match entry.metadata() {
                Ok(meta) => meta,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err),
            };
            if meta.is_file() && entry.path().extension().is_some_and(|ext| ext == CACHE_EXT) {
                let modified = meta.modified().unwrap_or(UNIX_EPOCH);
                files.push((modified, meta.len(), entry.path()));
            }
        }
        let total: u64 = files.iter().map(|(_, len, _)| *len).sum();
        let mut count = files.len();
        disk.bytes = total;
        disk.files = count;
        if total <= max_bytes {
            return Ok(0);
        }
        files.sort_by_key(|(modified, _, _)| *modified);
        let mut freed = 0u64;
        let mut remaining = total;
        for (_, len, path) in files {
            if remaining <= max_bytes {
                break;
            }
            if fs::remove_file(&path).is_ok() {
                freed += len;
                remaining = remaining.saturating_sub(len);
                count = count.saturating_sub(1);
            }
        }
        disk.bytes = remaining;
        disk.files = count;
        Ok(freed)
    }

    pub fn clear(&self) -> io::Result<()> {
        let mut disk = self.disk.lock();
        self.epoch.fetch_add(1, Ordering::AcqRel);
        self.mem.lock().clear();
        for entry in fs::read_dir(&self.root)? {
            let entry = match entry {
                Ok(entry) => entry,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err),
            };
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == CACHE_EXT) {
                let is_file = match entry.file_type() {
                    Ok(ft) => ft.is_file(),
                    Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                    Err(err) => return Err(err),
                };
                if is_file {
                    match fs::remove_file(path) {
                        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                        _ => {}
                    }
                }
            }
        }
        let (bytes, files) = disk_usage(&self.root)?;
        disk.bytes = bytes;
        disk.files = files;
        Ok(())
    }
}

fn decode_cached_bytes(bytes: Vec<u8>, max_edge: u32) -> Option<RgbaImage> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    if !matches!(reader.format(), Some(ImageFormat::Jpeg | ImageFormat::Png)) {
        return None;
    }
    let edge = u64::from(max_edge);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(max_edge);
    limits.max_image_height = Some(max_edge);
    limits.max_alloc = Some(
        edge.saturating_mul(edge)
            .saturating_mul(8)
            .saturating_add(1024 * 1024),
    );
    reader.limits(limits);
    let decoder = reader.into_decoder().ok()?;
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 || width.max(height) > max_edge {
        return None;
    }
    let image = DynamicImage::from_decoder(decoder).ok()?.into_rgba8();
    Some(RgbaImage::new(width, height, image.into_raw()))
}

fn encode_thumbnail(image: &RgbaImage, max_edge: u32) -> image::ImageResult<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    let (pixels, _) = image.pixels.as_chunks::<4>();
    if pixels.iter().any(|pixel| pixel[3] < 255) {
        let limit = png_limit(max_edge);
        PngEncoder::new(&mut bytes).write_image(
            &image.pixels,
            image.width,
            image.height,
            ExtendedColorType::Rgba8,
        )?;
        Ok((bytes.len() <= limit).then_some(bytes))
    } else {
        let limit = jpeg_limit(max_edge);
        let mut rgb = Vec::with_capacity(pixels.len() * 3);
        for pixel in pixels {
            rgb.extend_from_slice(&pixel[..3]);
        }
        for quality in [83, 65, 45] {
            bytes.clear();
            JpegEncoder::new_with_quality(&mut bytes, quality).encode(
                &rgb,
                image.width,
                image.height,
                ExtendedColorType::Rgb8,
            )?;
            if bytes.len() <= limit {
                break;
            }
        }
        Ok((bytes.len() <= limit).then_some(bytes))
    }
}

fn write_disk(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("{}.{seq}.{CACHE_EXT}.tmp", std::process::id()));
    let result = fs::write(&tmp, bytes).and_then(|()| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

fn remove_stale_temp_files(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "gthm")
            && path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .is_some_and(|stem| {
                    stem.len() == 16 && stem.bytes().all(|byte| byte.is_ascii_hexdigit())
                })
        {
            let _ = fs::remove_file(&path);
        } else if path.extension().is_some_and(|ext| ext == "tmp")
            && entry
                .metadata()
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|modified| modified.elapsed().ok())
                .is_some_and(|age| age.as_secs() >= 3600)
        {
            let _ = fs::remove_file(path);
        }
    }
}

fn disk_usage(root: &Path) -> io::Result<(u64, usize)> {
    let mut bytes = 0u64;
    let mut files = 0usize;
    for entry in fs::read_dir(root)? {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err),
        };
        let meta = match entry.metadata() {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err),
        };
        if meta.is_file() && entry.path().extension().is_some_and(|ext| ext == CACHE_EXT) {
            bytes += meta.len();
            files += 1;
        }
    }
    Ok((bytes, files))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("gimage-cache-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn sample(width: u32, height: u32) -> RgbaImage {
        RgbaImage::new(width, height, vec![128u8; (width * height * 4) as usize])
    }

    fn key(px: u32) -> ThumbKey {
        ThumbKey {
            path_hash: 42,
            file_size: 1024,
            mtime_ns: 7,
            max_edge: px,
            version: CACHE_VERSION,
        }
    }

    #[test]
    fn reuses_v2_thumbnail_without_regenerating_source() {
        let dir = temp_dir("legacy-v2");
        fs::create_dir_all(&dir).unwrap();
        // Deliberately no source image exists: the original raster cache
        // must satisfy the request, preserving version-based invalidation.
        let source = Path::new("sample/image.jpg");
        let k = ThumbKey::for_path(source, 1234, 88, 320);
        let old = dir.join(format!("{}.gthc", k.legacy_v2_stem(source).unwrap()));
        let mut image = sample(64, 32);
        for rgb in image.pixels.chunks_exact_mut(4) { rgb[3] = 255; }
        fs::write(&old, encode_thumbnail(&image, 320).unwrap().unwrap()).unwrap();
        let cache = ThumbnailCache::new(dir.clone(), 1 << 20).unwrap();
        let bytes = cache.stats().disk_bytes;
        assert!(cache.get(&k).is_none(), "v0.3.28 would miss the old disk key");
        let hit = cache.get_for_path(&k, source).expect("legacy cache restored");
        assert_eq!((hit.width, hit.height), (64, 32));
        assert!(cache.file_path(&k).exists());
        assert!(!old.exists());
        assert_eq!(cache.stats().disk_bytes, bytes);
        assert_eq!(cache.stats().disk_files, 1);
        assert!(cache.get_for_path(&ThumbKey::for_path(source, 1234, 89, 320), source).is_none());
        let pdf = Path::new("sample/design.ai");
        assert!(ThumbKey::for_path(pdf, 1234, 88, 320).legacy_v2_stem(pdf).is_none());
        drop(cache);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    #[ignore = "synthetic thumbnail memory LRU A/B"]
    fn lru_eviction_benchmark() {
        use std::{hint::black_box, time::Instant};
        // v0.3.27 used a full map scan to choose the oldest entry.
        let slots = 2048;
        let iterations = 40_000;
        let image = Arc::new(RgbaImage::new(1, 1, vec![128; 4]));
        let mk = |id| ThumbKey { path_hash: id, ..key(320) };
        for churn in [false, true] {
            let mut old = HashMap::<ThumbKey, (u64, Arc<RgbaImage>)>::new();
            let mut new = MemCache::new(slots * 4);
            for n in 0..slots as u64 {
                old.insert(mk(n), (n, image.clone()));
                new.put(mk(n), image.clone());
            }
            let start = Instant::now();
            for n in slots as u64..(slots + iterations) as u64 {
                let key = mk(if churn { n } else { n % slots as u64 });
                if let Some(entry) = old.get_mut(&key) {
                    entry.0 = n;
                    black_box(entry.1.clone());
                } else {
                    let victim = old.iter().min_by_key(|(_, e)| e.0).map(|(k, _)| k.clone()).unwrap();
                    old.remove(&victim);
                    old.insert(key, (n, image.clone()));
                }
            }
            let old_us = start.elapsed().as_micros();
            let start = Instant::now();
            for n in slots as u64..(slots + iterations) as u64 {
                let key = mk(if churn { n } else { n % slots as u64 });
                if let Some(hit) = new.get(&key) { black_box(hit); }
                else { new.put(key, image.clone()); }
            }
            let new_us = start.elapsed().as_micros();
            assert_eq!(old.len(), new.len());
            eprintln!("{} {iterations} lookups with {slots} residents: old {old_us} us new {new_us} us", if churn {"evictions"} else {"hits"});
        }
    }

    #[test]
    fn clear_only_removes_thumbnail_files() {
        let dir = temp_dir("clear-owned");
        let cache = ThumbnailCache::new(dir.clone(), 1024 * 1024).unwrap();
        let unrelated = dir.join("notes.txt");
        fs::write(&unrelated, b"keep").unwrap();
        let thumbnail = dir.join(format!("sample.{CACHE_EXT}"));
        fs::write(&thumbnail, b"cached").unwrap();
        cache.clear().unwrap();
        assert!(unrelated.exists());
        assert!(!thumbnail.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn disk_round_trip_and_memory_hit() {
        let dir = temp_dir("roundtrip");
        let cache = ThumbnailCache::new(dir.clone(), 8 * 1024 * 1024).unwrap();
        let image = Arc::new(sample(64, 32));
        cache.put(&key(320), image.clone());
        let hit = cache.get(&key(320)).expect("cached thumbnail");
        assert_eq!(hit.pixels, image.pixels);
        assert_eq!(hit.width, 64);
        // A different variant must miss.
        assert!(cache.get(&key(160)).is_none());
        cache.clear().unwrap();
        assert!(cache.get(&key(320)).is_none());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn memory_budget_evicts_lru_and_shrinks_incrementally() {
        let mut mem = MemCache::new(64 * 4 * 2); // room for two 64x1 images
        mem.put(key(160), Arc::new(sample(64, 1)));
        mem.put(key(320), Arc::new(sample(64, 1)));
        // Touch 160 so 320 becomes LRU.
        assert!(mem.get(&key(160)).is_some());
        mem.put(key(640), Arc::new(sample(64, 1)));
        assert_eq!(mem.len(), 2);
        assert!(mem.index.contains_key(&key(160)));
        assert!(!mem.index.contains_key(&key(320)));
        assert!(mem.index.contains_key(&key(640)));

        // Shrinking budget evicts only oldest (160), keeping MRU (640).
        mem.set_budget(64 * 4);
        assert_eq!(mem.len(), 1);
        assert!(mem.index.contains_key(&key(640)));
    }

    #[test]
    fn hash_path_is_deterministic() {
        let p = Path::new("sample/photo.jpg");
        assert_eq!(hash_path(p), hash_path(p));
        assert_ne!(hash_path(p), hash_path(Path::new("sample/other.jpg")));
    }

    #[test]
    fn corrupt_disk_entry_is_removed() {
        let dir = temp_dir("corrupt");
        let cache = ThumbnailCache::new(dir.clone(), 1024 * 1024).unwrap();
        let k = key(160);
        let path = cache.file_path(&k);
        fs::write(&path, b"not an image").unwrap();
        assert!(cache.get(&k).is_none());
        assert!(!path.exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn prune_frees_space() {
        let dir = temp_dir("prune");
        let cache = ThumbnailCache::new(dir.clone(), 1024).unwrap();
        for i in 0..8 {
            let mut k = key(320);
            k.path_hash = i;
            cache.put(&k, Arc::new(sample(32, 32)));
        }
        let before = cache.stats().disk_bytes;
        assert!(before > 0);
        let freed = cache.set_disk_budget(before / 2).unwrap();
        assert!(freed > 0);
        assert!(cache.stats().disk_bytes <= before / 2 + 4 * 32 * 32);
        let _ = fs::remove_dir_all(dir);
    }
}
