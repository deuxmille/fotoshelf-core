//! Pure-Rust FotoShelf copy-only organizer, SHA256 deduplicator, 100% reconciler,
//! offline GPS location views, iPhone Album hardlink views, and standalone folder scanner.

use crate::geo::{resolve_location_label, sanitize_folder_segment};
use crate::metadata::{
    apply_capture_mtime, extract_media_metadata, file_ext_lower, is_live_photo_video_clip,
    is_photo_path, is_supported_media, is_video_path,
};
use crate::PhotoAssetRecord;
use crate::transfer::{estimate_eta_secs, SpeedTracker};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, UNIX_EPOCH};
use walkdir::WalkDir;

pub const BACKUP_CANCELLED_PREFIX: &str = "BACKUP_CANCELLED";

const HASH_CACHE_VERSION: u8 = 1;
const HASH_CACHE_FILENAME: &str = ".fotoshelf_hash_cache.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HashCacheEntry {
    size: u64,
    mtime_secs: u64,
    mtime_nanos: u32,
    sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HashCacheFile {
    version: u8,
    entries: HashMap<String, HashCacheEntry>,
}

fn file_stat_key(path: &Path) -> Option<(u64, u64, u32)> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let size = meta.len();
    let mtime = meta.modified().ok()?;
    let dur = mtime.duration_since(UNIX_EPOCH).ok()?;
    Some((size, dur.as_secs(), dur.subsec_nanos()))
}

struct HashCache {
    path: PathBuf,
    root: PathBuf,
    entries: HashMap<String, HashCacheEntry>,
    dirty: bool,
    seen_keys: HashSet<String>,
}

impl HashCache {
    fn load(dest_root: &Path) -> Self {
        let path = dest_root.join(HASH_CACHE_FILENAME);
        let entries = fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<HashCacheFile>(&raw).ok())
            .filter(|f| f.version == HASH_CACHE_VERSION)
            .map(|f| f.entries)
            .unwrap_or_default();
        Self {
            path,
            root: dest_root.to_path_buf(),
            entries,
            dirty: false,
            seen_keys: HashSet::new(),
        }
    }

    fn key_for(&self, file_path: &Path) -> String {
        let raw = match file_path.strip_prefix(&self.root) {
            Ok(rel) => rel.to_string_lossy().into_owned(),
            Err(_) => file_path.to_string_lossy().into_owned(),
        };
        let norm = raw.replace('\\', "/");
        #[cfg(windows)]
        {
            norm.to_ascii_lowercase()
        }
        #[cfg(not(windows))]
        {
            norm
        }
    }

    fn lookup(&mut self, path: &Path) -> Option<String> {
        let key = self.key_for(path);
        self.seen_keys.insert(key.clone());
        let (size, mtime_secs, mtime_nanos) = file_stat_key(path)?;
        let entry = self.entries.get(&key)?;
        if entry.size == size
            && entry.mtime_secs == mtime_secs
            && entry.mtime_nanos == mtime_nanos
            && entry.sha256.len() == 64
        {
            Some(entry.sha256.clone())
        } else {
            None
        }
    }

    fn insert(&mut self, path: &Path, digest: &str) {
        if digest.len() != 64 {
            return;
        }
        let Some((size, mtime_secs, mtime_nanos)) = file_stat_key(path) else {
            return;
        };
        let key = self.key_for(path);
        self.seen_keys.insert(key.clone());
        let unchanged = self.entries.get(&key).is_some_and(|e| {
            e.size == size
                && e.mtime_secs == mtime_secs
                && e.mtime_nanos == mtime_nanos
                && e.sha256 == digest
        });
        if !unchanged {
            self.entries.insert(
                key,
                HashCacheEntry {
                    size,
                    mtime_secs,
                    mtime_nanos,
                    sha256: digest.to_string(),
                },
            );
            self.dirty = true;
        }
    }

    fn get_or_hash(&mut self, path: &Path) -> Result<String, String> {
        if let Some(cached) = self.lookup(path) {
            return Ok(cached);
        }
        let digest = compute_sha256_file(path)?;
        self.insert(path, &digest);
        Ok(digest)
    }

    fn get_or_hash_cancellable<F>(
        &mut self,
        path: &Path,
        cancel_flag: Option<&AtomicBool>,
        on_chunk: F,
    ) -> Result<(String, bool), String>
    where
        F: FnMut(u64),
    {
        if is_cancelled(cancel_flag) {
            return Err(BACKUP_CANCELLED_PREFIX.to_string());
        }
        if let Some(cached) = self.lookup(path) {
            return Ok((cached, true));
        }
        let digest = compute_sha256_file_cancellable(path, cancel_flag, on_chunk)?;
        self.insert(path, &digest);
        Ok((digest, false))
    }

    fn save_if_dirty(&mut self) {
        if !self.dirty {
            return;
        }
        if self.entries.len() > self.seen_keys.len().saturating_add(256) {
            let seen = &self.seen_keys;
            let root = &self.root;
            self.entries.retain(|k, _| {
                if seen.contains(k) {
                    return true;
                }
                let p = Path::new(k);
                if p.is_absolute() {
                    p.is_file()
                } else {
                    root.join(p).is_file()
                }
            });
        }
        let payload = HashCacheFile {
            version: HASH_CACHE_VERSION,
            entries: std::mem::take(&mut self.entries),
        };
        let serialized = serde_json::to_string(&payload);
        self.entries = payload.entries;
        let Ok(json) = serialized else {
            return;
        };
        if let Some(parent) = self.path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let tmp = self.path.with_file_name(format!("{HASH_CACHE_FILENAME}.tmp"));
        if fs::write(&tmp, json.as_bytes()).is_ok() {
            if fs::rename(&tmp, &self.path).is_err() {
                let _ = fs::write(&self.path, json.as_bytes());
                let _ = fs::remove_file(&tmp);
            }
        }
        self.dirty = false;
    }
}

pub fn record_known_file_hashes(dest_root: &Path, items: &[(PathBuf, String)]) {
    if items.is_empty() {
        return;
    }
    let mut cache = HashCache::load(dest_root);
    for (path, digest) in items {
        cache.insert(path, digest);
    }
    cache.save_if_dirty();
}

fn is_cancelled(flag: Option<&AtomicBool>) -> bool {
    flag.is_some_and(|f| f.load(Ordering::Relaxed))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrganizeOptions {
    #[serde(default = "default_true")]
    pub prefer_zh: bool,
    /// `"ym"` -> Photos/YYYY/YYYY-MM + Videos/YYYY; `"ymd"` -> Photos/YYYY/YYYY-MM/YYYY-MM-DD + Videos/YYYY/YYYY-MM
    #[serde(default = "default_date_layout")]
    pub date_layout: String,
    /// `"date_device"` -> 20261202_Apple_iPhone_12_1.heic; `"keep_original"` -> IMG_8502.HEIC
    #[serde(default = "default_naming_mode")]
    pub naming_mode: String,
    #[serde(default = "default_true")]
    pub skip_live_clips: bool,
    #[serde(default)]
    pub dry_run: bool,
    /// Offline GPS reverse-geocoded hardlink view: 按地域/中国-上海/ (0 extra disk space on NTFS/APFS)
    #[serde(default)]
    pub group_by_location: bool,
    /// iPhone Photos.sqlite user album hardlink view: 按相簿/相簿名/ (0 extra disk space)
    #[serde(default)]
    pub group_by_album: bool,
    /// When true (FotoShelf's own `未整理/` staging cache), link canonical files instead of copying
    /// so same-volume NTFS backups consume 1x disk space instead of 2x. Must stay `false` for user-chosen external folders.
    #[serde(default)]
    pub hardlink_from_source: bool,
}

fn default_true() -> bool {
    true
}
fn default_date_layout() -> String {
    "ym".to_string()
}
fn default_naming_mode() -> String {
    "date_device".to_string()
}

impl Default for OrganizeOptions {
    fn default() -> Self {
        Self {
            prefer_zh: true,
            date_layout: default_date_layout(),
            naming_mode: default_naming_mode(),
            skip_live_clips: true,
            dry_run: false,
            group_by_location: false,
            group_by_album: false,
            hardlink_from_source: false,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct AssetHint {
    pub gps: Option<(f64, f64)>,
    pub albums: Vec<String>,
}

pub fn build_asset_hints(assets: &[PhotoAssetRecord]) -> HashMap<String, AssetHint> {
    let mut map: HashMap<String, AssetHint> = HashMap::new();
    for a in assets {
        let hint = AssetHint {
            gps: a.gps,
            albums: a.albums.clone(),
        };
        if !a.filename.is_empty() {
            map.insert(a.filename.to_ascii_lowercase(), hint.clone());
        }
        if let Some(ref orig) = a.original_filename {
            if !orig.is_empty() {
                map.entry(orig.to_ascii_lowercase()).or_insert(hint);
            }
        }
    }
    map
}

/// Resolves asset hints by exact lowercase filename, falling back to stripping
/// collision suffixes such as `_1` added during AFC/iCloud pulls (`IMG_8504_1.HEIC`).
pub fn lookup_asset_hint<'a>(
    paths: &[PathBuf],
    asset_hints: &'a HashMap<String, AssetHint>,
) -> Option<&'a AssetHint> {
    if asset_hints.is_empty() {
        return None;
    }
    for p in paths {
        let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if let Some(hint) = asset_hints.get(&lower) {
            return Some(hint);
        }
        let path_lower = Path::new(&lower);
        let Some(stem) = path_lower.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if let Some((base, suffix)) = stem.rsplit_once('_') {
            if !base.is_empty() && !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()) {
                let candidate = match path_lower.extension().and_then(|e| e.to_str()) {
                    Some(ext) if !ext.is_empty() => format!("{base}.{ext}"),
                    _ => base.to_string(),
                };
                if let Some(hint) = asset_hints.get(&candidate) {
                    return Some(hint);
                }
            }
        }
    }
    None
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderScanPreview {
    pub source_dir: String,
    pub total_media: usize,
    pub photos_count: usize,
    pub videos_count: usize,
    pub live_clips_skipped: usize,
    pub total_bytes: u64,
    pub gps_sampled_checked: usize,
    pub gps_sampled_hits: usize,
    pub sample_files: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrganizeResult {
    pub dry_run: bool,
    pub total_scanned: usize,
    pub new_photos: usize,
    pub new_videos: usize,
    pub skipped_duplicates: usize,
    pub skipped_live_clips: usize,
    pub errors: usize,
    pub photo_dir: String,
    pub video_dir: String,
    #[serde(default)]
    pub location_links: usize,
    #[serde(default)]
    pub album_links: usize,
    #[serde(default)]
    pub locations_found: Vec<String>,
    #[serde(default)]
    pub albums_found: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReconcileResult {
    pub total_active: usize,
    pub matched_count: usize,
    pub missing_count: usize,
    pub missing_filenames: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifiedCleanupResult {
    pub verified_deleted: usize,
    pub freed_bytes: u64,
    pub unverified_kept: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReorganizeArchiveResult {
    pub scanned: usize,
    pub moved: usize,
    pub already_in_place: usize,
    pub empty_dirs_removed: usize,
    pub errors: usize,
}

pub const GEO_STATE_FILENAME: &str = ".fotoshelf_geo_state.json";
const LEGACY_GEO_STATE_FILENAME: &str = ".shotshelf_geo_state.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeoViewState {
    pub geo_pack_version: String,
    pub lang: String,
    pub updated_at: String,
    pub linked_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveGeoViewStatus {
    pub location_dir_exists: bool,
    pub archive_geo_version: Option<String>,
    pub archive_lang: Option<String>,
    pub active_pack: crate::geopack::GeoPackInfo,
    pub needs_refresh: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RebuildLocationViewResult {
    pub scanned_canonical: usize,
    pub linked_files: usize,
    pub locations_count: usize,
    pub old_links_cleaned: usize,
    pub preserved_orphans: usize,
    pub skipped_no_gps: usize,
    pub geo_pack_version: String,
}

/// Computes the canonical destination folder for a photo or video under `date_layout` (`"ym"` or `"ymd"`).
pub fn compute_target_date_dir(
    photo_dir: &Path,
    video_dir: &Path,
    is_photo: bool,
    year: &str,
    month: &str,
    day: &str,
    date_layout: &str,
) -> PathBuf {
    if is_photo {
        if date_layout == "ymd" {
            photo_dir
                .join(year)
                .join(format!("{year}-{month}"))
                .join(format!("{year}-{month}-{day}"))
        } else {
            photo_dir.join(year).join(format!("{year}-{month}"))
        }
    } else if date_layout == "ymd" {
        video_dir.join(year).join(format!("{year}-{month}"))
    } else {
        video_dir.join(year)
    }
}

fn compute_sha256_file_cancellable<F>(
    path: &Path,
    cancel_flag: Option<&AtomicBool>,
    mut on_chunk: F,
) -> Result<String, String>
where
    F: FnMut(u64),
{
    if is_cancelled(cancel_flag) {
        return Err(BACKUP_CANCELLED_PREFIX.to_string());
    }
    let mut file = File::open(path).map_err(|e| format!("无法读取 {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        if is_cancelled(cancel_flag) {
            return Err(BACKUP_CANCELLED_PREFIX.to_string());
        }
        let n = file.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        on_chunk(n as u64);
    }
    Ok(hex::encode(hasher.finalize()))
}

pub fn compute_sha256_file_with_progress<F>(
    path: &Path,
    on_chunk: F,
) -> Result<String, String>
where
    F: FnMut(u64),
{
    compute_sha256_file_cancellable(path, None, on_chunk)
}

pub fn compute_sha256_file(path: &Path) -> Result<String, String> {
    compute_sha256_file_with_progress(path, |_| {})
}

fn copy_file_with_progress<F>(
    src: &Path,
    dst: &Path,
    cancel_flag: Option<&AtomicBool>,
    mut on_chunk: F,
) -> std::io::Result<u64>
where
    F: FnMut(u64),
{
    if is_cancelled(cancel_flag) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Interrupted,
            BACKUP_CANCELLED_PREFIX,
        ));
    }
    let expected_len = fs::metadata(src)?.len();
    let mut reader = File::open(src)?;
    let tmp_name = format!(
        ".{}.fotoshelf.tmp",
        dst.file_name().and_then(|n| n.to_str()).unwrap_or("copy")
    );
    let tmp_path = dst.with_file_name(tmp_name);
    let _ = fs::remove_file(&tmp_path);

    let copy_attempt = (|| -> std::io::Result<u64> {
        let mut writer = File::create(&tmp_path)?;
        let mut buf = vec![0u8; 1024 * 1024];
        let mut total = 0u64;
        loop {
            if is_cancelled(cancel_flag) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    BACKUP_CANCELLED_PREFIX,
                ));
            }
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            writer.write_all(&buf[..n])?;
            total += n as u64;
            on_chunk(n as u64);
        }
        writer.flush()?;
        drop(writer);
        if total != expected_len {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                format!("incomplete copy: copied {total} of {expected_len} bytes"),
            ));
        }
        fs::rename(&tmp_path, dst)?;
        Ok(total)
    })();

    if copy_attempt.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    copy_attempt
}

#[derive(Debug, Clone)]
pub struct OrganizeProgress<'a> {
    pub current_index: usize,
    pub total_items: usize,
    pub filename: &'a str,
    pub phase: &'a str, // "hash" | "compare" | "copy"
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub speed_bps: Option<f64>,
    pub eta_secs: Option<u64>,
    pub file_bytes_done: u64,
    pub file_bytes_total: u64,
}

/// Detect whether target root uses Chinese (`照片`/`视频`) or English (`Photos`/`Videos`).
pub fn resolve_photo_video_dirs(dest_root: &Path, prefer_zh: bool) -> (PathBuf, PathBuf) {
    let zh_photo = dest_root.join("照片");
    let zh_video = dest_root.join("视频");
    let en_photo = dest_root.join("Photos");
    let en_video = dest_root.join("Videos");

    if zh_photo.exists() || zh_video.exists() {
        (zh_photo, zh_video)
    } else if en_photo.exists() || en_video.exists() {
        (en_photo, en_video)
    } else if prefer_zh {
        (zh_photo, zh_video)
    } else {
        (en_photo, en_video)
    }
}

/// Fast preview scanner for any arbitrary local folder (Android / Camera SD / old backups / staging).
pub fn scan_local_folder(source_dir: &Path, skip_live_clips: bool) -> Result<FolderScanPreview, String> {
    let resolved_dir_buf: PathBuf;
    let source_dir = if source_dir.is_file() {
        resolved_dir_buf = source_dir
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| format!("无法解析文件所在文件夹：{}", source_dir.display()))?
            .to_path_buf();
        resolved_dir_buf.as_path()
    } else {
        source_dir
    };

    if !source_dir.exists() || !source_dir.is_dir() {
        return Err(format!("所选目录不存在或不是有效文件夹：{}", source_dir.display()));
    }

    let mut photos_count = 0usize;
    let mut videos_count = 0usize;
    let mut live_clips_skipped = 0usize;
    let mut total_bytes = 0u64;
    let mut gps_sampled_checked = 0usize;
    let mut gps_sampled_hits = 0usize;
    let mut sample_files: Vec<String> = Vec::new();

    for entry in WalkDir::new(source_dir)
        .into_iter()
        .filter_entry(|e| {
            e.depth() == 0 || !e.file_name().to_str().unwrap_or("").starts_with('.')
        })
        .flatten()
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let p = entry.path();
        if skip_live_clips && is_live_photo_video_clip(p) {
            live_clips_skipped += 1;
            continue;
        }
        if !is_supported_media(p) {
            continue;
        }
        if is_photo_path(p) {
            photos_count += 1;
        } else if is_video_path(p) {
            videos_count += 1;
        }
        if let Ok(m) = entry.metadata() {
            total_bytes += m.len();
        }
        if sample_files.len() < 4 {
            if let Some(n) = p.file_name().and_then(|s| s.to_str()) {
                sample_files.push(n.to_string());
            }
        }
        if gps_sampled_checked < 30 {
            gps_sampled_checked += 1;
            if extract_media_metadata(p, None).gps.is_some() {
                gps_sampled_hits += 1;
            }
        }
    }

    Ok(FolderScanPreview {
        source_dir: source_dir.to_string_lossy().to_string(),
        total_media: photos_count + videos_count,
        photos_count,
        videos_count,
        live_clips_skipped,
        total_bytes,
        gps_sampled_checked,
        gps_sampled_hits,
        sample_files,
    })
}

/// Zero-extra-space hardlink helper (falls back to copy only on cross-volume or FAT32/exFAT).
/// Deduplicates against existing files in `target_dir` by exact SHA256.
fn place_view_link_with_cache(
    canonical_src: &Path,
    canonical_digest: &str,
    target_dir: &Path,
    base_filename: &str,
    dry_run: bool,
    mut hash_cache: Option<&mut HashCache>,
) -> bool {
    if dry_run {
        return true;
    }
    if fs::create_dir_all(target_dir).is_err() {
        return false;
    }

    let stem = Path::new(base_filename)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("media");
    let ext = Path::new(base_filename)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("bin");

    let mut dst = target_dir.join(base_filename);
    let mut n = 1usize;
    while dst.exists() {
        let matches = match hash_cache.as_deref_mut() {
            Some(cache) => cache
                .get_or_hash(&dst)
                .map(|h| h == canonical_digest)
                .unwrap_or(false),
            None => compute_sha256_file(&dst)
                .map(|h| h == canonical_digest)
                .unwrap_or(false),
        };
        if matches {
            return false;
        }
        dst = target_dir.join(format!("{stem}_{n}.{ext}"));
        n += 1;
    }

    if fs::hard_link(canonical_src, &dst).is_ok() {
        if let Some(cache) = hash_cache {
            cache.insert(&dst, canonical_digest);
        }
        return true;
    }
    if fs::copy(canonical_src, &dst).is_ok() {
        if let Some(cache) = hash_cache {
            cache.insert(&dst, canonical_digest);
        }
        return true;
    }
    false
}

fn place_view_link(
    canonical_src: &Path,
    canonical_digest: &str,
    target_dir: &Path,
    base_filename: &str,
    dry_run: bool,
) -> bool {
    place_view_link_with_cache(
        canonical_src,
        canonical_digest,
        target_dir,
        base_filename,
        dry_run,
        None,
    )
}

/// Backwards-compatible wrapper with FotoShelf classic defaults.
pub fn organize_staging<F>(
    staging_dir: &Path,
    dest_root: &Path,
    prefer_zh: bool,
    skip_live_clips: bool,
    dry_run: bool,
    on_progress: F,
) -> Result<OrganizeResult, String>
where
    F: FnMut(usize, usize, &str),
{
    let opts = OrganizeOptions {
        prefer_zh,
        skip_live_clips,
        dry_run,
        ..OrganizeOptions::default()
    };
    organize_with_options(staging_dir, dest_root, &opts, &HashMap::new(), on_progress)
}

/// Full FotoShelf organizer supporting customizable date layouts, naming rules,
/// exact archive deduplication, and zero-space hardlink views by Location / People / Album.
pub fn organize_with_options<F>(
    staging_dir: &Path,
    dest_root: &Path,
    opts: &OrganizeOptions,
    asset_hints: &HashMap<String, AssetHint>,
    mut on_progress: F,
) -> Result<OrganizeResult, String>
where
    F: FnMut(usize, usize, &str),
{
    let mut last_idx = 0usize;
    organize_with_detailed_progress(staging_dir, dest_root, opts, asset_hints, |p| {
        if p.phase == "hash" && p.current_index != last_idx {
            last_idx = p.current_index;
            on_progress(p.current_index, p.total_items, p.filename);
        }
    })
}

/// Full FotoShelf organizer emitting throttled byte-level speed and ETA telemetry
/// across both checksum verification and copy phases.
pub fn organize_with_detailed_progress<F>(
    staging_dir: &Path,
    dest_root: &Path,
    opts: &OrganizeOptions,
    asset_hints: &HashMap<String, AssetHint>,
    on_progress: F,
) -> Result<OrganizeResult, String>
where
    F: FnMut(OrganizeProgress<'_>),
{
    organize_with_detailed_progress_cancellable(
        staging_dir,
        dest_root,
        opts,
        asset_hints,
        None,
        on_progress,
    )
}

pub fn organize_with_detailed_progress_cancellable<F>(
    staging_dir: &Path,
    dest_root: &Path,
    opts: &OrganizeOptions,
    asset_hints: &HashMap<String, AssetHint>,
    cancel_flag: Option<&AtomicBool>,
    mut on_progress: F,
) -> Result<OrganizeResult, String>
where
    F: FnMut(OrganizeProgress<'_>),
{
    if is_cancelled(cancel_flag) {
        return Err(format!("{BACKUP_CANCELLED_PREFIX}|0"));
    }

    let (photo_dir, video_dir) = resolve_photo_video_dirs(dest_root, opts.prefer_zh);
    let loc_root = dest_root.join(if opts.prefer_zh { "按地域" } else { "By_Location" });
    let loc_existed_with_media = loc_root.exists() && dir_has_media_files(&loc_root);
    let existing_geo_state = read_geo_state_file(&loc_root);
    let legacy_people_zh = dest_root.join("按人物");
    let legacy_people_en = dest_root.join("By_People");
    let album_root = dest_root.join(if opts.prefer_zh { "按相簿" } else { "By_Album" });

    let mut media_items: Vec<(PathBuf, u64)> = Vec::new();
    let mut skipped_live_clips = 0usize;

    if staging_dir.exists() {
        for entry in WalkDir::new(staging_dir)
            .into_iter()
            .filter_entry(|e| {
                e.depth() == 0 || !e.file_name().to_str().unwrap_or("").starts_with('.')
            })
            .flatten()
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let sz = entry.metadata().map(|m| m.len()).unwrap_or(0);
            let p = entry.into_path();
            if p.starts_with(&photo_dir)
                || p.starts_with(&video_dir)
                || p.starts_with(&loc_root)
                || p.starts_with(&legacy_people_zh)
                || p.starts_with(&legacy_people_en)
                || p.starts_with(&album_root)
            {
                continue;
            }
            if opts.skip_live_clips && is_live_photo_video_clip(&p) {
                skipped_live_clips += 1;
                continue;
            }
            if is_supported_media(&p) {
                media_items.push((p, sz));
            }
        }
    }

    let total_scanned = media_items.len();
    let total_hash_bytes: u64 = media_items.iter().map(|(_, sz)| *sz).sum();
    let mut hash_cache = HashCache::load(dest_root);
    let mut groups: HashMap<String, Vec<PathBuf>> = HashMap::new();
    let mut errors = 0usize;

    let mut hash_bytes_done = 0u64;
    let mut hash_tracker = SpeedTracker::new();
    let mut last_emit = Instant::now() - Duration::from_secs(1);

    for (idx, (p, file_size)) in media_items.iter().enumerate() {
        if is_cancelled(cancel_flag) {
            if !opts.dry_run {
                hash_cache.save_if_dirty();
            }
            return Err(format!("{BACKUP_CANCELLED_PREFIX}|0"));
        }
        let label = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let now = Instant::now();
        if now.duration_since(last_emit) >= Duration::from_millis(250) || idx == 0 {
            let speed_bps = hash_tracker.sample_at(now, hash_bytes_done);
            let eta_secs = estimate_eta_secs(hash_bytes_done, total_hash_bytes, speed_bps);
            on_progress(OrganizeProgress {
                current_index: idx + 1,
                total_items: total_scanned.max(1),
                filename: label,
                phase: "hash",
                bytes_done: hash_bytes_done,
                bytes_total: total_hash_bytes,
                speed_bps,
                eta_secs,
                file_bytes_done: 0,
                file_bytes_total: *file_size,
            });
            last_emit = now;
        }

        let mut file_done = 0u64;
        let res = hash_cache.get_or_hash_cancellable(p, cancel_flag, |chunk| {
            file_done = file_done.saturating_add(chunk);
            let tick = Instant::now();
            if tick.duration_since(last_emit) >= Duration::from_millis(250) {
                let cur_total = hash_bytes_done.saturating_add(file_done);
                let speed_bps = hash_tracker.sample_at(tick, cur_total);
                let eta_secs = estimate_eta_secs(cur_total, total_hash_bytes, speed_bps);
                on_progress(OrganizeProgress {
                    current_index: idx + 1,
                    total_items: total_scanned.max(1),
                    filename: label,
                    phase: "hash",
                    bytes_done: cur_total,
                    bytes_total: total_hash_bytes,
                    speed_bps,
                    eta_secs,
                    file_bytes_done: file_done,
                    file_bytes_total: *file_size,
                });
                last_emit = tick;
            }
        });
        hash_bytes_done = hash_bytes_done.saturating_add(*file_size);
        match res {
            Ok((digest, _hit)) => groups.entry(digest).or_default().push(p.clone()),
            Err(ref e) if e == BACKUP_CANCELLED_PREFIX => {
                if !opts.dry_run {
                    hash_cache.save_if_dirty();
                }
                return Err(format!("{BACKUP_CANCELLED_PREFIX}|0"));
            }
            Err(_) => errors += 1,
        }
    }

    // Build lazy size-indexed lookup of ALREADY-ARCHIVED files in photo_dir & video_dir
    // so running backup/organize a 2nd time NEVER creates duplicate copies AND still lets us
    // create newly enabled Location/People/Album hardlink views against existing canonical files!
    let mut existing_by_size: HashMap<u64, Vec<PathBuf>> = HashMap::new();
    for root in [&photo_dir, &video_dir] {
        if !root.exists() {
            continue;
        }
        for entry in WalkDir::new(root)
            .into_iter()
            .filter_entry(|e| {
                e.depth() == 0 || !e.file_name().to_str().unwrap_or("").starts_with('.')
            })
            .flatten()
        {
            if entry.file_type().is_file() && is_supported_media(entry.path()) {
                if let Ok(m) = entry.metadata() {
                    existing_by_size
                        .entry(m.len())
                        .or_default()
                        .push(entry.into_path());
                }
            }
        }
    }
    let mut cached_existing_hashes: HashMap<u64, HashMap<String, PathBuf>> = HashMap::new();

    let mut compare_bytes_total = 0u64;
    let mut compare_items_total = 0usize;
    let mut compare_sizes_seen: HashSet<u64> = HashSet::new();
    for paths in groups.values() {
        if let Some(p0) = paths.first() {
            let sz = fs::metadata(p0).map(|m| m.len()).unwrap_or(0);
            if compare_sizes_seen.insert(sz) {
                if let Some(cands) = existing_by_size.get(&sz) {
                    compare_items_total = compare_items_total.saturating_add(cands.len());
                    compare_bytes_total =
                        compare_bytes_total.saturating_add(sz.saturating_mul(cands.len() as u64));
                }
            }
        }
    }

    let mut compare_bytes_done = 0u64;
    let mut compare_idx = 0usize;
    let mut compare_tracker = SpeedTracker::new();
    last_emit = Instant::now() - Duration::from_secs(1);

    let mut new_photos = 0usize;
    let mut new_videos = 0usize;
    let mut skipped_duplicates = 0usize;
    let mut planned_dests: HashSet<String> = HashSet::new();
    let mut location_links = 0usize;
    let mut album_links = 0usize;
    let mut locations_found: BTreeSet<String> = BTreeSet::new();
    let mut new_locations: BTreeSet<String> = BTreeSet::new();
    let mut albums_found: BTreeSet<String> = BTreeSet::new();
    let mut new_albums: BTreeSet<String> = BTreeSet::new();

    struct ResolvedGroup {
        digest: String,
        paths: Vec<PathBuf>,
        primary_size: u64,
        existing_canonical: Option<PathBuf>,
    }

    let mut resolved_groups: Vec<ResolvedGroup> = Vec::with_capacity(groups.len());
    let mut copy_bytes_total = 0u64;
    let mut copy_items_total = 0usize;

    for (digest, mut paths) in groups {
        if is_cancelled(cancel_flag) {
            if !opts.dry_run {
                hash_cache.save_if_dirty();
            }
            return Err(format!("{BACKUP_CANCELLED_PREFIX}|0"));
        }
        paths.sort_by(|a, b| {
            let sa = a.to_string_lossy();
            let sb = b.to_string_lossy();
            sa.len().cmp(&sb.len()).then_with(|| sa.cmp(&sb))
        });
        skipped_duplicates += paths.len().saturating_sub(1);
        let primary = &paths[0];
        let primary_size = fs::metadata(primary).map(|m| m.len()).unwrap_or(0);
        let existing_canonical: Option<PathBuf> =
            if let Some(candidates) = existing_by_size.get(&primary_size) {
                if !cached_existing_hashes.contains_key(&primary_size) {
                    let mut hash_map = HashMap::new();
                    for ep in candidates {
                        if is_cancelled(cancel_flag) {
                            if !opts.dry_run {
                                hash_cache.save_if_dirty();
                            }
                            return Err(format!("{BACKUP_CANCELLED_PREFIX}|0"));
                        }
                        compare_idx += 1;
                        let ep_label = ep.file_name().and_then(|n| n.to_str()).unwrap_or("");
                        if let Some(cached) = hash_cache.lookup(ep) {
                            hash_map.insert(cached, ep.clone());
                            compare_bytes_done = compare_bytes_done.saturating_add(primary_size);
                            continue;
                        }
                        let now = Instant::now();
                        if now.duration_since(last_emit) >= Duration::from_millis(250)
                            || compare_idx == 1
                        {
                            let speed_bps = compare_tracker.sample_at(now, compare_bytes_done);
                            let eta_secs = estimate_eta_secs(
                                compare_bytes_done,
                                compare_bytes_total,
                                speed_bps,
                            );
                            on_progress(OrganizeProgress {
                                current_index: compare_idx,
                                total_items: compare_items_total.max(1),
                                filename: ep_label,
                                phase: "compare",
                                bytes_done: compare_bytes_done,
                                bytes_total: compare_bytes_total,
                                speed_bps,
                                eta_secs,
                                file_bytes_done: 0,
                                file_bytes_total: primary_size,
                            });
                            last_emit = now;
                        }
                        let mut ep_done = 0u64;
                        match hash_cache.get_or_hash_cancellable(ep, cancel_flag, |chunk| {
                            ep_done = ep_done.saturating_add(chunk);
                            let tick = Instant::now();
                            if tick.duration_since(last_emit) >= Duration::from_millis(250) {
                                let cur_total = compare_bytes_done.saturating_add(ep_done);
                                let speed_bps = compare_tracker.sample_at(tick, cur_total);
                                let eta_secs = estimate_eta_secs(
                                    cur_total,
                                    compare_bytes_total,
                                    speed_bps,
                                );
                                on_progress(OrganizeProgress {
                                    current_index: compare_idx,
                                    total_items: compare_items_total.max(1),
                                    filename: ep_label,
                                    phase: "compare",
                                    bytes_done: cur_total,
                                    bytes_total: compare_bytes_total,
                                    speed_bps,
                                    eta_secs,
                                    file_bytes_done: ep_done,
                                    file_bytes_total: primary_size,
                                });
                                last_emit = tick;
                            }
                        }) {
                            Ok((h, _)) => {
                                hash_map.insert(h, ep.clone());
                            }
                            Err(ref e) if e == BACKUP_CANCELLED_PREFIX => {
                                if !opts.dry_run {
                                    hash_cache.save_if_dirty();
                                }
                                return Err(format!("{BACKUP_CANCELLED_PREFIX}|0"));
                            }
                            Err(_) => {}
                        }
                        compare_bytes_done = compare_bytes_done.saturating_add(primary_size);
                    }
                    cached_existing_hashes.insert(primary_size, hash_map);
                }
                cached_existing_hashes
                    .get(&primary_size)
                    .and_then(|m| m.get(&digest))
                    .cloned()
            } else {
                None
            };
        if existing_canonical.is_none() && !opts.dry_run {
            copy_bytes_total = copy_bytes_total.saturating_add(primary_size);
            copy_items_total += 1;
        }
        resolved_groups.push(ResolvedGroup {
            digest,
            paths,
            primary_size,
            existing_canonical,
        });
    }

    let mut copy_bytes_done = 0u64;
    let mut copy_idx = 0usize;
    let mut copy_tracker = SpeedTracker::new();
    last_emit = Instant::now() - Duration::from_secs(1);

    for item in resolved_groups {
        if is_cancelled(cancel_flag) {
            if !opts.dry_run {
                hash_cache.save_if_dirty();
            }
            return Err(format!("{BACKUP_CANCELLED_PREFIX}|{}", new_photos + new_videos));
        }
        let digest = item.digest;
        let paths = item.paths;
        let primary = &paths[0];
        let primary_size = item.primary_size;
        let meta = extract_media_metadata(primary, None);
        let hint = lookup_asset_hint(&paths, asset_hints);

        let canonical_file: PathBuf = if let Some(existing_path) = item.existing_canonical {
            skipped_duplicates += 1;
            existing_path
        } else {
            copy_idx += 1;
            let ext = file_ext_lower(primary);
            let year = meta.capture_time.format("%Y").to_string();
            let month = meta.capture_time.format("%m").to_string();
            let day = meta.capture_time.format("%d").to_string();
            let ymd = meta.capture_time.format("%Y%m%d").to_string();
            let is_photo = is_photo_path(primary);

            let target_dir = compute_target_date_dir(
                &photo_dir,
                &video_dir,
                is_photo,
                &year,
                &month,
                &day,
                &opts.date_layout,
            );

            let mut dest_path = if opts.naming_mode == "keep_original" {
                let orig_name = primary
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("media.bin");
                let stem = Path::new(orig_name)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("media");
                let mut cand = target_dir.join(orig_name);
                let mut c = 1usize;
                while cand.exists()
                    || planned_dests.contains(&cand.to_string_lossy().to_ascii_lowercase())
                {
                    cand = target_dir.join(format!("{stem}_{c}.{ext}"));
                    c += 1;
                }
                cand
            } else {
                let mut counter = 1usize;
                let mut cand = target_dir.join(format!("{ymd}_{}_{counter}.{ext}", meta.device));
                while cand.exists()
                    || planned_dests.contains(&cand.to_string_lossy().to_ascii_lowercase())
                {
                    counter += 1;
                    cand = target_dir.join(format!("{ymd}_{}_{counter}.{ext}", meta.device));
                }
                cand
            };

            planned_dests.insert(dest_path.to_string_lossy().to_ascii_lowercase());

            if !opts.dry_run {
                if fs::create_dir_all(&target_dir).is_err() {
                    errors += 1;
                    continue;
                }
                let label = primary.file_name().and_then(|n| n.to_str()).unwrap_or("");
                let now = Instant::now();
                if now.duration_since(last_emit) >= Duration::from_millis(250)
                    || primary_size >= 8 * 1024 * 1024
                {
                    let speed_bps = copy_tracker.sample_at(now, copy_bytes_done);
                    let eta_secs = estimate_eta_secs(copy_bytes_done, copy_bytes_total, speed_bps);
                    on_progress(OrganizeProgress {
                        current_index: copy_idx,
                        total_items: copy_items_total.max(1),
                        filename: label,
                        phase: "copy",
                        bytes_done: copy_bytes_done,
                        bytes_total: copy_bytes_total,
                        speed_bps,
                        eta_secs,
                        file_bytes_done: 0,
                        file_bytes_total: primary_size,
                    });
                    last_emit = now;
                }

                let linked_direct =
                    opts.hardlink_from_source && fs::hard_link(primary, &dest_path).is_ok();
                if !linked_direct {
                    let mut file_copied = 0u64;
                    let copy_res =
                        copy_file_with_progress(primary, &dest_path, cancel_flag, |chunk| {
                            file_copied = file_copied.saturating_add(chunk);
                            let tick = Instant::now();
                            if tick.duration_since(last_emit) >= Duration::from_millis(250)
                                || (primary_size > 0 && file_copied >= primary_size)
                            {
                                let cur_total = copy_bytes_done.saturating_add(file_copied);
                                let speed_bps = copy_tracker.sample_at(tick, cur_total);
                                let eta_secs =
                                    estimate_eta_secs(cur_total, copy_bytes_total, speed_bps);
                                on_progress(OrganizeProgress {
                                    current_index: copy_idx,
                                    total_items: copy_items_total.max(1),
                                    filename: label,
                                    phase: "copy",
                                    bytes_done: cur_total,
                                    bytes_total: copy_bytes_total,
                                    speed_bps,
                                    eta_secs,
                                    file_bytes_done: file_copied,
                                    file_bytes_total: primary_size,
                                });
                                last_emit = tick;
                            }
                        });

                    if let Err(err) = copy_res {
                        if err.kind() == std::io::ErrorKind::Interrupted
                            && err.to_string().contains(BACKUP_CANCELLED_PREFIX)
                        {
                            if !opts.dry_run {
                                hash_cache.save_if_dirty();
                            }
                            return Err(format!(
                                "{BACKUP_CANCELLED_PREFIX}|{}",
                                new_photos + new_videos
                            ));
                        }
                        errors += 1;
                        continue;
                    }
                    let _ = apply_capture_mtime(&dest_path, Some(meta.capture_time));
                }
                copy_bytes_done = copy_bytes_done.saturating_add(primary_size);
                hash_cache.insert(&dest_path, &digest);
            } else {
                dest_path = primary.clone();
            }

            if is_photo {
                new_photos += 1;
            } else {
                new_videos += 1;
            }
            dest_path
        };

        let link_name = canonical_file
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("media.bin");

        // Optional View 1: By Location (100% Offline Reverse Geocoding via Hardlink)
        if opts.group_by_location {
            let coords = meta.gps.or_else(|| hint.and_then(|h| h.gps));
            if let Some((lat, lon)) = coords {
                if let Some(loc_label) = resolve_location_label(lat, lon, opts.prefer_zh) {
                    locations_found.insert(loc_label.clone());
                    let ldir = loc_root.join(&loc_label);
                    if place_view_link_with_cache(
                        &canonical_file,
                        &digest,
                        &ldir,
                        link_name,
                        opts.dry_run,
                        Some(&mut hash_cache),
                    ) {
                        location_links += 1;
                        new_locations.insert(loc_label.clone());
                    }
                }
            }
        }

        // Optional View 2: By iPhone Custom Album (via Hardlink)
        if opts.group_by_album {
            if let Some(h) = hint {
                for album in &h.albums {
                    let clean = sanitize_folder_segment(album);
                    if clean.is_empty() {
                        continue;
                    }
                    albums_found.insert(clean.clone());
                    let adir = album_root.join(&clean);
                    if place_view_link_with_cache(
                        &canonical_file,
                        &digest,
                        &adir,
                        link_name,
                        opts.dry_run,
                        Some(&mut hash_cache),
                    ) {
                        album_links += 1;
                        new_albums.insert(clean.clone());
                    }
                }
            }
        }
    }

    if !opts.dry_run {
        hash_cache.save_if_dirty();
    }

    if opts.group_by_location && !opts.dry_run && loc_root.exists() {
        let pack_info = crate::geopack::active_pack_info();
        let active_lang = if opts.prefer_zh { "zh" } else { "en" };
        let state_already_current = existing_geo_state
            .as_ref()
            .map(|s| s.geo_pack_version == pack_info.version && s.lang == active_lang)
            .unwrap_or(false);
        if !loc_existed_with_media || state_already_current {
            let total_links = existing_geo_state
                .as_ref()
                .map(|s| s.linked_count + location_links)
                .unwrap_or(location_links);
            let _ = write_geo_state_file(&loc_root, opts.prefer_zh, total_links);
        }
    }

    Ok(OrganizeResult {
        dry_run: opts.dry_run,
        total_scanned,
        new_photos,
        new_videos,
        skipped_duplicates,
        skipped_live_clips,
        errors,
        photo_dir: photo_dir.to_string_lossy().to_string(),
        video_dir: video_dir.to_string_lossy().to_string(),
        location_links,
        album_links,
        locations_found: if location_links > 0 {
            new_locations.into_iter().collect()
        } else {
            locations_found.into_iter().collect()
        },
        albums_found: if album_links > 0 {
            new_albums.into_iter().collect()
        } else {
            albums_found.into_iter().collect()
        },
    })
}

fn dir_has_media_files(root: &Path) -> bool {
    if !root.exists() || !root.is_dir() {
        return false;
    }
    WalkDir::new(root)
        .into_iter()
        .filter_entry(|e| e.depth() == 0 || !e.file_name().to_str().unwrap_or("").starts_with('.'))
        .flatten()
        .any(|e| e.file_type().is_file() && is_supported_media(e.path()))
}

fn read_geo_state_file(loc_root: &Path) -> Option<GeoViewState> {
    for fname in [GEO_STATE_FILENAME, LEGACY_GEO_STATE_FILENAME] {
        if let Ok(raw) = fs::read_to_string(loc_root.join(fname)) {
            if let Ok(parsed) = serde_json::from_str(&raw) {
                return Some(parsed);
            }
        }
    }
    None
}

fn write_geo_state_file(
    loc_root: &Path,
    prefer_zh: bool,
    linked_count: usize,
) -> Result<(), String> {
    let pack = crate::geopack::active_pack_info();
    let state = GeoViewState {
        geo_pack_version: pack.version,
        lang: if prefer_zh { "zh" } else { "en" }.to_string(),
        updated_at: chrono::Utc::now().to_rfc3339(),
        linked_count,
    };
    let json = serde_json::to_string_pretty(&state).map_err(|e| e.to_string())?;
    fs::write(loc_root.join(GEO_STATE_FILENAME), json).map_err(|e| e.to_string())
}

pub fn inspect_location_view_status(dest_root: &Path, prefer_zh: bool) -> ArchiveGeoViewStatus {
    let active_pack = crate::geopack::active_pack_info();
    let active_lang = if prefer_zh { "zh" } else { "en" };
    let loc_root = dest_root.join(if prefer_zh { "按地域" } else { "By_Location" });
    let location_dir_exists = dir_has_media_files(&loc_root);
    let state = if location_dir_exists {
        read_geo_state_file(&loc_root)
    } else {
        None
    };
    let archive_geo_version = state.as_ref().map(|s| s.geo_pack_version.clone());
    let archive_lang = state.as_ref().map(|s| s.lang.clone());
    let needs_refresh = location_dir_exists
        && (archive_geo_version.as_deref() != Some(active_pack.version.as_str())
            || archive_lang.as_deref() != Some(active_lang));

    ArchiveGeoViewStatus {
        location_dir_exists,
        archive_geo_version,
        archive_lang,
        active_pack,
        needs_refresh,
    }
}

/// Safely rebuilds `按地域` / `By_Location` hardlinks from canonical originals using the active GeoPack:
/// 1. Builds all fresh hardlinks into a hidden staging directory first.
/// 2. Audits existing `按地域` files byte-for-byte via SHA-256: any unarchived user-dropped orphan
///    not present in `照片`/`视频` is verified-copied into `未归档保留/` before swapping.
/// 3. Atomically swaps directories with automatic rollback on rename error, and deletes only
///    explicitly verified redundant links or verified-preserved orphan sources.
pub fn rebuild_location_view(
    dest_root: &Path,
    prefer_zh: bool,
) -> Result<RebuildLocationViewResult, String> {
    if !dest_root.exists() || !dest_root.is_dir() {
        return Err("整理目标目录不存在，无需刷新地域视图".to_string());
    }

    let loc_root = dest_root.join(if prefer_zh { "按地域" } else { "By_Location" });
    let mut canonical_files: Vec<(PathBuf, u64)> = Vec::new();
    let mut seen_canon_paths: HashSet<PathBuf> = HashSet::new();
    for dir_name in ["照片", "Photos", "视频", "Videos"] {
        let root = dest_root.join(dir_name);
        if !root.exists() {
            continue;
        }
        for entry in WalkDir::new(&root)
            .into_iter()
            .filter_entry(|e| {
                e.depth() == 0 || !e.file_name().to_str().unwrap_or("").starts_with('.')
            })
            .flatten()
        {
            if entry.file_type().is_file() && is_supported_media(entry.path()) {
                let p = entry.into_path();
                if seen_canon_paths.insert(p.clone()) {
                    let size = fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
                    canonical_files.push((p, size));
                }
            }
        }
    }
    canonical_files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut canonical_by_size: HashMap<u64, Vec<usize>> = HashMap::new();
    for (idx, (_, sz)) in canonical_files.iter().enumerate() {
        canonical_by_size.entry(*sz).or_default().push(idx);
    }

    let tmp_loc_root = dest_root.join(".fotoshelf_loc_rebuild_tmp");
    if tmp_loc_root.exists() {
        let _ = fs::remove_dir_all(&tmp_loc_root);
    }
    fs::create_dir_all(&tmp_loc_root).map_err(|e| format!("创建临时地域目录失败: {e}"))?;

    let mut hash_cache: HashMap<usize, String> = HashMap::new();
    let mut linked_files = 0usize;
    let mut skipped_no_gps = 0usize;
    let mut locations_seen: BTreeSet<String> = BTreeSet::new();

    for (idx, (canon_path, _)) in canonical_files.iter().enumerate() {
        let meta = extract_media_metadata(canon_path, None);
        let Some((lat, lon)) = meta.gps else {
            skipped_no_gps += 1;
            continue;
        };
        let Some(loc_label) = resolve_location_label(lat, lon, prefer_zh) else {
            skipped_no_gps += 1;
            continue;
        };
        let digest = match compute_sha256_file(canon_path) {
            Ok(h) => h,
            Err(_) => {
                let _ = fs::remove_dir_all(&tmp_loc_root);
                return Err(format!("读取原片校验失败: {}", canon_path.display()));
            }
        };
        hash_cache.insert(idx, digest.clone());

        let link_name = canon_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("media.bin");
        let ldir = tmp_loc_root.join(&loc_label);
        if place_view_link(canon_path, &digest, &ldir, link_name, false) {
            linked_files += 1;
        }
        locations_seen.insert(loc_label);
    }

    let mut verified_safe_to_remove: Vec<PathBuf> = Vec::new();
    let mut preserved_orphan_sources: Vec<PathBuf> = Vec::new();
    let mut state_files_to_remove: Vec<PathBuf> = Vec::new();
    let orphan_dir = tmp_loc_root.join(if prefer_zh {
        "未归档保留"
    } else {
        "Preserved_Orphans"
    });

    if loc_root.exists() {
        for entry in WalkDir::new(&loc_root).into_iter().flatten() {
            if !entry.file_type().is_file() {
                continue;
            }
            let rel = match entry.path().strip_prefix(&loc_root) {
                Ok(r) => r.to_path_buf(),
                Err(_) => continue,
            };
            if rel.as_os_str() == GEO_STATE_FILENAME || rel.as_os_str() == LEGACY_GEO_STATE_FILENAME {
                state_files_to_remove.push(rel);
                continue;
            }
            let old_path = entry.path();
            let old_size = fs::metadata(old_path).map(|m| m.len()).unwrap_or(0);
            let mut matched_canon = false;
            if let Some(cands) = canonical_by_size.get(&old_size) {
                if let Ok(old_digest) = compute_sha256_file(old_path) {
                    for &cidx in cands {
                        let chash = if let Some(h) = hash_cache.get(&cidx) {
                            h.clone()
                        } else if let Ok(h) = compute_sha256_file(&canonical_files[cidx].0) {
                            hash_cache.insert(cidx, h.clone());
                            h
                        } else {
                            continue;
                        };
                        if chash == old_digest {
                            matched_canon = true;
                            break;
                        }
                    }
                }
            }

            if matched_canon {
                verified_safe_to_remove.push(rel);
            } else {
                // Preserve user-dropped orphan file byte-for-byte before touching old directory
                if let Err(e) = fs::create_dir_all(&orphan_dir) {
                    let _ = fs::remove_dir_all(&tmp_loc_root);
                    return Err(format!("创建孤本保留目录失败: {e}"));
                }
                let fname = old_path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("orphan.bin");
                let stem = Path::new(fname)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("orphan");
                let ext = Path::new(fname).extension().and_then(|s| s.to_str());
                let mut dst = orphan_dir.join(fname);
                let mut n = 1usize;
                while dst.exists() {
                    let next_name = match ext {
                        Some(ex) => format!("{stem}_{n}.{ex}"),
                        None => format!("{stem}_{n}"),
                    };
                    dst = orphan_dir.join(next_name);
                    n += 1;
                }
                if let Err(e) = fs::copy(old_path, &dst) {
                    let _ = fs::remove_dir_all(&tmp_loc_root);
                    return Err(format!("备份孤本文件失败 ({fname}): {e}"));
                }
                let copied_sz = fs::metadata(&dst).map(|m| m.len()).unwrap_or(u64::MAX);
                if copied_sz != old_size {
                    let _ = fs::remove_dir_all(&tmp_loc_root);
                    return Err(format!("备份孤本校验长度不一致 ({fname})"));
                }
                preserved_orphan_sources.push(rel);
            }
        }
    }

    let preserved_orphans = preserved_orphan_sources.len();
    let old_links_cleaned = verified_safe_to_remove.len();
    let pack_version = crate::geopack::active_pack_info().version;

    if linked_files == 0 && preserved_orphans == 0 && !loc_root.exists() {
        let _ = fs::remove_dir_all(&tmp_loc_root);
        return Ok(RebuildLocationViewResult {
            scanned_canonical: canonical_files.len(),
            linked_files: 0,
            locations_count: 0,
            old_links_cleaned: 0,
            preserved_orphans: 0,
            skipped_no_gps,
            geo_pack_version: pack_version,
        });
    }

    if let Err(e) = write_geo_state_file(&tmp_loc_root, prefer_zh, linked_files) {
        let _ = fs::remove_dir_all(&tmp_loc_root);
        return Err(format!("写入地域视图版本标记失败: {e}"));
    }

    if loc_root.exists() {
        let old_tmp_root = dest_root.join(format!(".fotoshelf_loc_old_{}", std::process::id()));
        if old_tmp_root.exists() {
            let _ = fs::remove_dir_all(&tmp_loc_root);
            return Err("检测到未清理的历史临时目录，为保护数据已中止操作".to_string());
        }
        if let Err(e) = fs::rename(&loc_root, &old_tmp_root) {
            let _ = fs::remove_dir_all(&tmp_loc_root);
            return Err(format!(
                "切换旧地域目录失败（可能正在资源管理器或看图软件中占用）: {e}"
            ));
        }
        if let Err(e) = fs::rename(&tmp_loc_root, &loc_root) {
            let _ = fs::rename(&old_tmp_root, &loc_root);
            let _ = fs::remove_dir_all(&tmp_loc_root);
            return Err(format!("激活新地域目录失败（已自动回滚）: {e}"));
        }

        // Remove ONLY explicitly audited/preserved files from old_tmp_root, then prune empty dirs
        for rel in verified_safe_to_remove
            .iter()
            .chain(preserved_orphan_sources.iter())
            .chain(state_files_to_remove.iter())
        {
            let _ = fs::remove_file(old_tmp_root.join(rel));
        }
        let mut dirs: Vec<PathBuf> = WalkDir::new(&old_tmp_root)
            .into_iter()
            .flatten()
            .filter(|e| e.file_type().is_dir())
            .map(|e| e.into_path())
            .collect();
        dirs.sort_by(|a, b| {
            b.as_os_str()
                .len()
                .cmp(&a.as_os_str().len())
                .then_with(|| b.cmp(a))
        });
        for d in dirs {
            if fs::read_dir(&d)
                .map(|mut it| it.next().is_none())
                .unwrap_or(false)
            {
                let _ = fs::remove_dir(&d);
            }
        }
    } else {
        fs::rename(&tmp_loc_root, &loc_root).map_err(|e| {
            let _ = fs::remove_dir_all(&tmp_loc_root);
            format!("创建地域目录失败: {e}")
        })?;
    }

    Ok(RebuildLocationViewResult {
        scanned_canonical: canonical_files.len(),
        linked_files,
        locations_count: locations_seen.len(),
        old_links_cleaned,
        preserved_orphans,
        skipped_no_gps,
        geo_pack_version: pack_version,
    })
}

/// Reconcile every active iPhone asset against files downloaded into `search_roots`
/// using consumed per-file multiset matching by exact lowercase `filename.ext` AND exact
/// byte size (`asset.size_bytes`), so neither bare-stem overlaps nor same-name collisions
/// across years/devices nor truncated files can falsely count as backed up.
pub fn reconcile_assets(assets: &[PhotoAssetRecord], search_roots: &[&Path]) -> ReconcileResult {
    let mut present_files: std::collections::HashMap<String, Vec<u64>> =
        std::collections::HashMap::new();

    for root in search_roots {
        if !root.exists() {
            continue;
        }
        for entry in WalkDir::new(root).into_iter().flatten() {
            if !entry.file_type().is_file() {
                continue;
            }
            if let Some(name) = entry.file_name().to_str() {
                let lower = name.to_ascii_lowercase();
                if lower.ends_with(".tmp") || lower.ends_with(".part") {
                    continue;
                }
                let file_len = entry.metadata().map(|m| m.len()).unwrap_or(0);
                present_files.entry(lower).or_default().push(file_len);
            }
        }
    }

    let mut missing = Vec::new();
    for asset in assets {
        let mut matched = false;
        let candidates = [
            Some(asset.filename.as_str()),
            asset.original_filename.as_deref(),
        ];
        for cand in candidates.into_iter().flatten() {
            let lower = cand.to_ascii_lowercase();
            if let Some(sizes) = present_files.get_mut(&lower) {
                let pos = if asset.size_bytes > 0 {
                    sizes.iter().position(|&sz| sz == asset.size_bytes)
                } else {
                    sizes.iter().position(|&sz| sz > 0)
                };
                if let Some(idx) = pos {
                    sizes.swap_remove(idx);
                    matched = true;
                    break;
                }
            }
        }
        if !matched {
            missing.push(asset.filename.clone());
        }
    }

    ReconcileResult {
        total_active: assets.len(),
        matched_count: assets.len() - missing.len(),
        missing_count: missing.len(),
        missing_filenames: missing,
    }
}

/// Opt-in non-destructive reorganizer for already-archived files inside `照片/` & `视频/`.
/// Moves canonical files via same-volume `fs::rename` (preserving NTFS hardlinks in `按地域/` / `按相簿/`)
/// to match the active `date_layout` and `naming_mode`, never overwrites files, and prunes only empty subfolders.
pub fn reorganize_existing_archive(
    dest_root: &Path,
    opts: &OrganizeOptions,
) -> Result<ReorganizeArchiveResult, String> {
    if !dest_root.exists() {
        return Ok(ReorganizeArchiveResult {
            scanned: 0,
            moved: 0,
            already_in_place: 0,
            empty_dirs_removed: 0,
            errors: 0,
        });
    }

    let (photo_dir, video_dir) = resolve_photo_video_dirs(dest_root, opts.prefer_zh);
    let mut items: Vec<(PathBuf, bool)> = Vec::new();
    for (root, is_photo) in [(&photo_dir, true), (&video_dir, false)] {
        if !root.exists() {
            continue;
        }
        for entry in WalkDir::new(root)
            .into_iter()
            .filter_entry(|e| {
                e.depth() == 0 || !e.file_name().to_str().unwrap_or("").starts_with('.')
            })
            .flatten()
        {
            if entry.file_type().is_file() && is_supported_media(entry.path()) {
                items.push((entry.into_path(), is_photo));
            }
        }
    }
    items.sort_by(|a, b| a.0.cmp(&b.0));

    let scanned = items.len();
    let mut moved = 0usize;
    let mut already_in_place = 0usize;
    let mut errors = 0usize;

    for (src, is_photo) in items {
        let meta = extract_media_metadata(&src, None);
        let year = meta.capture_time.format("%Y").to_string();
        let month = meta.capture_time.format("%m").to_string();
        let day = meta.capture_time.format("%d").to_string();
        let ymd = meta.capture_time.format("%Y%m%d").to_string();
        let ext = file_ext_lower(&src);

        let target_dir = compute_target_date_dir(
            &photo_dir,
            &video_dir,
            is_photo,
            &year,
            &month,
            &day,
            &opts.date_layout,
        );

        let cur_name = src
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("media.bin");
        let expected_prefix = format!("{ymd}_{}_", meta.device);
        let keep_cur_name = opts.naming_mode == "keep_original"
            || cur_name
                .to_ascii_lowercase()
                .starts_with(&expected_prefix.to_ascii_lowercase());

        let already_in_dir = src
            .parent()
            .map(|p| {
                p.to_string_lossy()
                    .eq_ignore_ascii_case(&target_dir.to_string_lossy())
            })
            .unwrap_or(false);

        if already_in_dir && keep_cur_name {
            already_in_place += 1;
            continue;
        }

        let dest_path = if keep_cur_name {
            let stem = Path::new(cur_name)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("media");
            let mut cand = target_dir.join(cur_name);
            let mut c = 1usize;
            while cand.exists() {
                cand = target_dir.join(format!("{stem}_{c}.{ext}"));
                c += 1;
            }
            cand
        } else {
            let mut counter = 1usize;
            let mut cand = target_dir.join(format!("{ymd}_{}_{counter}.{ext}", meta.device));
            while cand.exists() {
                counter += 1;
                cand = target_dir.join(format!("{ymd}_{}_{counter}.{ext}", meta.device));
            }
            cand
        };

        if opts.dry_run {
            moved += 1;
            continue;
        }

        if fs::create_dir_all(&target_dir).is_err() {
            errors += 1;
            continue;
        }
        if fs::rename(&src, &dest_path).is_ok() {
            moved += 1;
        } else {
            errors += 1;
        }
    }

    let mut empty_dirs_removed = 0usize;
    if !opts.dry_run {
        let mut subdirs: Vec<PathBuf> = Vec::new();
        for root in [&photo_dir, &video_dir] {
            if !root.exists() {
                continue;
            }
            for entry in WalkDir::new(root).min_depth(1).into_iter().flatten() {
                if entry.file_type().is_dir() {
                    subdirs.push(entry.into_path());
                }
            }
        }
        subdirs.sort_by(|a, b| {
            b.as_os_str()
                .len()
                .cmp(&a.as_os_str().len())
                .then_with(|| b.cmp(a))
        });
        for dir in subdirs {
            let is_empty = fs::read_dir(&dir)
                .map(|mut it| it.next().is_none())
                .unwrap_or(false);
            if is_empty && fs::remove_dir(&dir).is_ok() {
                empty_dirs_removed += 1;
            }
        }
    }

    Ok(ReorganizeArchiveResult {
        scanned,
        moved,
        already_in_place,
        empty_dirs_removed,
        errors,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn copy_only_dedup_and_skips_live_clips() {
        let tmp = TempDir::new().unwrap();
        let staging = tmp.path().join("staging");
        let dest = tmp.path().join("lib");
        fs::create_dir_all(&staging).unwrap();
        fs::create_dir_all(&dest).unwrap();

        let bytes = b"\xff\xd8\xff\xe0dummy_jpeg_content";
        fs::write(staging.join("a.jpg"), bytes).unwrap();
        fs::write(staging.join("b_dup.jpg"), bytes).unwrap();
        fs::write(staging.join("IMG_1001_HEVC.MOV"), b"liveclip").unwrap();

        let res = organize_staging(&staging, &dest, true, true, false, |_, _, _| {}).unwrap();
        assert_eq!(res.new_photos, 1);
        assert_eq!(res.new_videos, 0);
        assert_eq!(res.skipped_duplicates, 1);
        assert_eq!(res.skipped_live_clips, 1);
        assert!(staging.join("a.jpg").is_file());
        assert!(staging.join("b_dup.jpg").is_file());
    }

    #[test]
    fn second_backup_run_creates_zero_duplicates() {
        let tmp = TempDir::new().unwrap();
        let staging = tmp.path().join("staging");
        let dest = tmp.path().join("lib");
        fs::create_dir_all(&staging).unwrap();
        fs::create_dir_all(&dest).unwrap();

        fs::write(staging.join("photo1.jpg"), b"\xff\xd8\xff\xe0unique_photo_1").unwrap();
        fs::write(staging.join("video1.mp4"), b"unique_video_bytes_1").unwrap();

        let first = organize_staging(&staging, &dest, true, true, false, |_, _, _| {}).unwrap();
        assert_eq!(first.new_photos, 1);
        assert_eq!(first.new_videos, 1);
        assert_eq!(first.skipped_duplicates, 0);

        let second = organize_staging(&staging, &dest, true, true, false, |_, _, _| {}).unwrap();
        assert_eq!(second.new_photos, 0);
        assert_eq!(second.new_videos, 0);
        assert_eq!(second.skipped_duplicates, 2);
    }

    #[test]
    fn location_and_album_hardlinks_and_custom_rules_work_idempotently() {
        let tmp = TempDir::new().unwrap();
        let staging = tmp.path().join("android_export");
        let dest = tmp.path().join("archive");
        fs::create_dir_all(&staging).unwrap();
        fs::create_dir_all(&dest).unwrap();

        fs::write(staging.join("IMG_9999.JPG"), b"\xff\xd8\xff\xe0family_trip_shanghai").unwrap();

        let mut hints = HashMap::new();
        hints.insert(
            "img_9999.jpg".to_string(),
            AssetHint {
                gps: Some((31.2304, 121.4737)), // Shanghai
                albums: vec!["亲子游".to_string()],
            },
        );

        let opts = OrganizeOptions {
            prefer_zh: true,
            date_layout: "ymd".to_string(),
            naming_mode: "keep_original".to_string(),
            skip_live_clips: true,
            dry_run: false,
            group_by_location: true,
            group_by_album: true,
            ..OrganizeOptions::default()
        };

        let first = organize_with_options(&staging, &dest, &opts, &hints, |_, _, _| {}).unwrap();
        assert_eq!(first.new_photos, 1);
        assert_eq!(first.location_links, 1);
        assert_eq!(first.album_links, 1);
        assert_eq!(first.locations_found, vec!["中国-上海"]);
        assert_eq!(first.albums_found, vec!["亲子游"]);
        assert!(dest.join("按地域").join("中国-上海").join("IMG_9999.JPG").is_file());
        assert!(dest.join("按相簿").join("亲子游").join("IMG_9999.JPG").is_file());

        // Second run must create 0 duplicate files AND 0 duplicate hardlinks!
        let second = organize_with_options(&staging, &dest, &opts, &hints, |_, _, _| {}).unwrap();
        assert_eq!(second.new_photos, 0);
        assert_eq!(second.skipped_duplicates, 1);
        assert_eq!(second.location_links, 0);
        assert_eq!(second.album_links, 0);
        assert_eq!(second.locations_found, vec!["中国-上海"]);
        assert_eq!(second.albums_found, vec!["亲子游"]);
    }

    #[test]
    fn scan_local_folder_counts_media_and_live_clips() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("p1.jpg"), b"abc").unwrap();
        fs::write(tmp.path().join("v1.mp4"), b"defgh").unwrap();
        fs::write(tmp.path().join("p1_HEVC.MOV"), b"live").unwrap();
        fs::write(tmp.path().join("notes.txt"), b"ignore").unwrap();

        let prev = scan_local_folder(tmp.path(), true).unwrap();
        assert_eq!(prev.total_media, 2);
        assert_eq!(prev.photos_count, 1);
        assert_eq!(prev.videos_count, 1);
        assert_eq!(prev.live_clips_skipped, 1);
        assert_eq!(prev.total_bytes, 8);
    }

    #[test]
    fn scan_local_folder_resolves_dropped_file_to_parent_dir_and_rejects_missing() {
        let tmp = TempDir::new().unwrap();
        let file_a = tmp.path().join("dropped_photo.jpg");
        let file_b = tmp.path().join("sibling_video.mp4");
        fs::write(&file_a, b"jpg_bytes").unwrap();
        fs::write(&file_b, b"mp4_bytes").unwrap();

        let prev = scan_local_folder(&file_a, true).unwrap();
        assert_eq!(PathBuf::from(&prev.source_dir), tmp.path());
        assert_eq!(prev.total_media, 2);
        assert_eq!(prev.photos_count, 1);
        assert_eq!(prev.videos_count, 1);

        let missing = tmp.path().join("does_not_exist_dir");
        assert!(scan_local_folder(&missing, true).is_err());
    }

    #[test]
    fn reorganize_existing_archive_switches_ymd_to_ym_preserves_hardlinks_and_prunes_empty_dirs() {
        let tmp = TempDir::new().unwrap();
        let staging = tmp.path().join("staging");
        let dest = tmp.path().join("Library");
        fs::create_dir_all(&staging).unwrap();
        fs::create_dir_all(&dest).unwrap();

        let p_bytes = b"\xff\xd8\xff\xe0photo_payload_for_reorg";
        let v_bytes = b"\x00\x00\x00\x18ftypmp42video_payload";
        fs::write(staging.join("IMG_2001.JPG"), p_bytes).unwrap();
        fs::write(staging.join("VID_2002.MP4"), v_bytes).unwrap();

        let mut hints = HashMap::new();
        hints.insert(
            "img_2001.jpg".to_string(),
            AssetHint {
                gps: None,
                albums: vec!["Travel".to_string()],
            },
        );

        let ymd_opts = OrganizeOptions {
            prefer_zh: true,
            date_layout: "ymd".to_string(),
            naming_mode: "keep_original".to_string(),
            skip_live_clips: true,
            dry_run: false,
            group_by_location: false,
            group_by_album: true,
            ..OrganizeOptions::default()
        };
        let init = organize_with_options(&staging, &dest, &ymd_opts, &hints, |_, _, _| {}).unwrap();
        assert_eq!(init.new_photos, 1);
        assert_eq!(init.new_videos, 1);
        assert_eq!(init.album_links, 1);

        let hardlink_view = dest.join("按相簿").join("Travel").join("IMG_2001.JPG");
        assert!(hardlink_view.is_file());

        // Capture old leaf day directory under 照片
        let old_photo_day_dirs: Vec<PathBuf> = WalkDir::new(dest.join("照片"))
            .min_depth(3)
            .max_depth(3)
            .into_iter()
            .flatten()
            .filter(|e| e.file_type().is_dir())
            .map(|e| e.into_path())
            .collect();
        assert_eq!(old_photo_day_dirs.len(), 1);

        // Now reorganize existing archive to "ym"
        let ym_opts = OrganizeOptions {
            date_layout: "ym".to_string(),
            ..ymd_opts
        };
        let reorg = reorganize_existing_archive(&dest, &ym_opts).unwrap();
        assert_eq!(reorg.scanned, 2);
        assert_eq!(reorg.moved, 2);
        assert_eq!(reorg.already_in_place, 0);
        assert!(reorg.empty_dirs_removed >= 2);
        assert_eq!(reorg.errors, 0);

        // Old YYYY-MM-DD directory is pruned, hardlink view stays completely intact
        assert!(!old_photo_day_dirs[0].exists());
        assert_eq!(fs::read(&hardlink_view).unwrap(), p_bytes);

        // Re-running is idempotent: everything is now already in place
        let reorg2 = reorganize_existing_archive(&dest, &ym_opts).unwrap();
        assert_eq!(reorg2.scanned, 2);
        assert_eq!(reorg2.moved, 0);
        assert_eq!(reorg2.already_in_place, 2);
        assert_eq!(reorg2.errors, 0);
    }

    #[test]
    fn reorganize_existing_archive_handles_collisions_without_overwriting() {
        let tmp = TempDir::new().unwrap();
        let dest = tmp.path().join("Library");
        let photo_ym = dest.join("照片").join("2026").join("2026-12");
        let photo_ymd = photo_ym.join("2026-12-02");
        fs::create_dir_all(&photo_ymd).unwrap();

        let f1 = photo_ym.join("IMG_DUP.JPG");
        let f2 = photo_ymd.join("IMG_DUP.JPG");
        fs::write(&f1, b"first_photo_bytes").unwrap();
        fs::write(&f2, b"second_photo_bytes").unwrap();

        let opts = OrganizeOptions {
            prefer_zh: true,
            date_layout: "ym".to_string(),
            naming_mode: "keep_original".to_string(),
            skip_live_clips: true,
            dry_run: false,
            group_by_location: false,
            group_by_album: false,
            ..OrganizeOptions::default()
        };
        let res = reorganize_existing_archive(&dest, &opts).unwrap();
        assert_eq!(res.scanned, 2);
        assert_eq!(res.errors, 0);

        let mut payloads: Vec<Vec<u8>> = WalkDir::new(dest.join("照片"))
            .into_iter()
            .flatten()
            .filter(|e| e.file_type().is_file())
            .map(|e| fs::read(e.path()).unwrap())
            .collect();
        payloads.sort();
        assert_eq!(
            payloads,
            vec![b"first_photo_bytes".to_vec(), b"second_photo_bytes".to_vec()]
        );
    }

    fn build_yantai_jpeg_with_gps() -> Vec<u8> {
        let mut jpg = vec![0xFF, 0xD8, 0xFF, 0xE1, 0x00, 0x00];
        jpg.extend_from_slice(b"Exif\0\0MM\x00\x2A\x00\x00\x00\x08");
        jpg.extend_from_slice(&1u16.to_be_bytes());
        jpg.extend_from_slice(&0x8825u16.to_be_bytes());
        jpg.extend_from_slice(&4u16.to_be_bytes());
        jpg.extend_from_slice(&1u32.to_be_bytes());
        jpg.extend_from_slice(&26u32.to_be_bytes());
        jpg.extend_from_slice(&0u32.to_be_bytes());

        jpg.extend_from_slice(&4u16.to_be_bytes());
        jpg.extend_from_slice(&0x0001u16.to_be_bytes());
        jpg.extend_from_slice(&2u16.to_be_bytes());
        jpg.extend_from_slice(&2u32.to_be_bytes());
        jpg.extend_from_slice(b"N\0\0\0");
        jpg.extend_from_slice(&0x0002u16.to_be_bytes());
        jpg.extend_from_slice(&5u16.to_be_bytes());
        jpg.extend_from_slice(&3u32.to_be_bytes());
        jpg.extend_from_slice(&80u32.to_be_bytes());
        jpg.extend_from_slice(&0x0003u16.to_be_bytes());
        jpg.extend_from_slice(&2u16.to_be_bytes());
        jpg.extend_from_slice(&2u32.to_be_bytes());
        jpg.extend_from_slice(b"E\0\0\0");
        jpg.extend_from_slice(&0x0004u16.to_be_bytes());
        jpg.extend_from_slice(&5u16.to_be_bytes());
        jpg.extend_from_slice(&3u32.to_be_bytes());
        jpg.extend_from_slice(&104u32.to_be_bytes());
        jpg.extend_from_slice(&0u32.to_be_bytes());

        // Yantai Zhifu: 37 deg 31 min 56 sec N, 121 deg 22 min 04 sec E
        for &(num, den) in &[(37u32, 1u32), (31, 1), (56, 1), (121, 1), (22, 1), (4, 1)] {
            jpg.extend_from_slice(&num.to_be_bytes());
            jpg.extend_from_slice(&den.to_be_bytes());
        }
        let app1_len = (jpg.len() - 4) as u16;
        jpg[4..6].copy_from_slice(&app1_len.to_be_bytes());
        jpg.extend_from_slice(&[0xFF, 0xD9]);
        jpg
    }

    #[test]
    fn rebuild_location_view_fixes_legacy_folders_updates_state_and_preserves_orphans() {
        let tmp = TempDir::new().unwrap();
        let dest = tmp.path().join("Library");
        let canon_dir = dest.join("照片").join("2026").join("2026-07");
        fs::create_dir_all(&canon_dir).unwrap();

        let yantai_bytes = build_yantai_jpeg_with_gps();
        let canon_photo = canon_dir.join("IMG_YANTAI.JPG");
        fs::write(&canon_photo, &yantai_bytes).unwrap();

        // Simulate legacy misclassified hardlink + user-dropped orphan without canonical copy
        let legacy_bad_dir = dest.join("按地域").join("中国-西安");
        fs::create_dir_all(&legacy_bad_dir).unwrap();
        fs::hard_link(&canon_photo, legacy_bad_dir.join("IMG_YANTAI.JPG")).unwrap();
        let orphan_bytes = b"orphan_user_memory_bytes";
        fs::write(legacy_bad_dir.join("orphan_only.jpg"), orphan_bytes).unwrap();

        let before = inspect_location_view_status(&dest, true);
        assert!(before.location_dir_exists);
        assert!(before.archive_geo_version.is_none());
        assert!(before.needs_refresh);

        let res = rebuild_location_view(&dest, true).unwrap();
        assert_eq!(res.scanned_canonical, 1);
        assert_eq!(res.linked_files, 1);
        assert_eq!(res.locations_count, 1);
        assert_eq!(res.old_links_cleaned, 1);
        assert_eq!(res.preserved_orphans, 1);

        // Old bad folder is gone; new accurate 中国-烟台 and orphan retention are present; canonical intact
        assert!(!dest.join("按地域").join("中国-西安").exists());
        assert_eq!(
            fs::read(dest.join("按地域").join("中国-烟台").join("IMG_YANTAI.JPG")).unwrap(),
            yantai_bytes
        );
        assert_eq!(
            fs::read(dest.join("按地域").join("未归档保留").join("orphan_only.jpg")).unwrap(),
            orphan_bytes
        );
        assert_eq!(fs::read(&canon_photo).unwrap(), yantai_bytes);

        let after = inspect_location_view_status(&dest, true);
        assert!(!after.needs_refresh);
        assert_eq!(after.archive_geo_version.as_deref(), Some(res.geo_pack_version.as_str()));
        assert_eq!(after.archive_lang.as_deref(), Some("zh"));
    }

    #[test]
    fn reconcile_assets_requires_exact_extension_and_does_not_mask_missing_mov_with_heic() {
        let tmp = TempDir::new().unwrap();
        let staging = tmp.path().join("staging");
        fs::create_dir_all(&staging).unwrap();
        fs::write(staging.join("IMG_1234.HEIC"), b"photo").unwrap();
        fs::write(staging.join(".IMG_9999.MOV.fotoshelf.tmp"), b"partial").unwrap();

        let mk = |z_pk: i64, name: &str, kind: &str| PhotoAssetRecord {
            z_pk,
            directory: "100APPLE".to_string(),
            filename: name.to_string(),
            original_filename: None,
            afc_path: format!("/DCIM/100APPLE/{name}"),
            kind: kind.to_string(),
            capture_unix_ts: None,
            is_local: true,
            size_bytes: 5,
            albums: Vec::new(),
            gps: None,
        };
        let assets = vec![mk(1, "IMG_1234.HEIC", "photo"), mk(2, "IMG_1234.MOV", "video")];
        let rec = reconcile_assets(&assets, &[staging.as_path()]);
        assert_eq!(rec.total_active, 2);
        assert_eq!(rec.matched_count, 1);
        assert_eq!(rec.missing_count, 1);
        assert_eq!(rec.missing_filenames, vec!["IMG_1234.MOV".to_string()]);
    }

    #[test]
    fn reconcile_assets_consumes_one_file_per_asset_and_enforces_size() {
        let tmp = TempDir::new().unwrap();
        let staging = tmp.path().join("staging");
        fs::create_dir_all(&staging).unwrap();
        fs::write(staging.join("IMG_0001.JPG"), b"12345").unwrap();
        fs::write(staging.join("IMG_0002.JPG"), b"12345").unwrap();

        let mk = |z_pk: i64, name: &str, size_bytes: u64| PhotoAssetRecord {
            z_pk,
            directory: "100APPLE".to_string(),
            filename: name.to_string(),
            original_filename: None,
            afc_path: format!("/DCIM/100APPLE/{name}"),
            kind: "photo".to_string(),
            capture_unix_ts: None,
            is_local: true,
            size_bytes,
            albums: Vec::new(),
            gps: None,
        };

        let collision_assets = vec![mk(1, "IMG_0001.JPG", 5), mk(2, "IMG_0001.JPG", 5)];
        let collision_rec = reconcile_assets(&collision_assets, &[staging.as_path()]);
        assert_eq!(collision_rec.matched_count, 1);
        assert_eq!(collision_rec.missing_count, 1);

        let truncated_assets = vec![mk(3, "IMG_0002.JPG", 100)];
        let truncated_rec = reconcile_assets(&truncated_assets, &[staging.as_path()]);
        assert_eq!(truncated_rec.matched_count, 0);
        assert_eq!(truncated_rec.missing_count, 1);
    }

    #[test]
    fn hash_cache_accelerates_warm_runs_supports_new_views_and_invalidates_on_change() {
        let tmp = TempDir::new().unwrap();
        let staging = tmp.path().join("staging");
        let dest = tmp.path().join("archive");
        fs::create_dir_all(&staging).unwrap();
        fs::create_dir_all(&dest).unwrap();

        let src_photo = staging.join("IMG_5001.JPG");
        let yantai_bytes = build_yantai_jpeg_with_gps();
        fs::write(&src_photo, &yantai_bytes).unwrap();

        let mut hints = HashMap::new();
        hints.insert(
            "img_5001.jpg".to_string(),
            AssetHint {
                gps: Some((37.5322, 121.3678)),
                albums: vec!["烟台看海".to_string()],
            },
        );

        let base_opts = OrganizeOptions {
            prefer_zh: true,
            date_layout: "ym".to_string(),
            naming_mode: "keep_original".to_string(),
            skip_live_clips: true,
            dry_run: false,
            group_by_location: false,
            group_by_album: false,
            ..OrganizeOptions::default()
        };

        // Run 1: creates canonical archive copy and persists .fotoshelf_hash_cache.json
        let r1 = organize_with_options(&staging, &dest, &base_opts, &hints, |_, _, _| {}).unwrap();
        assert_eq!(r1.new_photos, 1);
        assert!(dest.join(HASH_CACHE_FILENAME).is_file());

        // Run 2 with newly enabled Location & Album views: hits cache for staging & archive,
        // still builds hardlink views accurately with zero duplicate copies.
        let view_opts = OrganizeOptions {
            group_by_location: true,
            group_by_album: true,
            ..base_opts.clone()
        };
        let r2 = organize_with_options(&staging, &dest, &view_opts, &hints, |_, _, _| {}).unwrap();
        assert_eq!(r2.new_photos, 0);
        assert_eq!(r2.skipped_duplicates, 1);
        assert_eq!(r2.location_links, 1);
        assert_eq!(r2.album_links, 1);
        assert!(dest.join("按地域").join("中国-烟台").join("IMG_5001.JPG").is_file());
        assert!(dest.join("按相簿").join("烟台看海").join("IMG_5001.JPG").is_file());

        // Tamper staging file with different bytes/size/mtime -> cache entry must invalidate and copy new file!
        let mut modified = yantai_bytes.clone();
        modified.extend_from_slice(b"_edited_v2");
        fs::write(&src_photo, &modified).unwrap();

        let r3 = organize_with_options(&staging, &dest, &view_opts, &hints, |_, _, _| {}).unwrap();
        assert_eq!(r3.new_photos, 1);
        assert_eq!(r3.skipped_duplicates, 0);
        assert_eq!(r3.location_links, 1);
        assert_eq!(r3.album_links, 1);
    }

    #[test]
    fn cancellable_organize_stops_cleanly_cleans_tmp_and_saves_partial_hash_cache() {
        let tmp = TempDir::new().unwrap();
        let staging = tmp.path().join("staging");
        let dest = tmp.path().join("archive");
        fs::create_dir_all(&staging).unwrap();
        fs::create_dir_all(&dest).unwrap();

        let p1 = staging.join("IMG_1.JPG");
        let p2 = staging.join("IMG_2.JPG");
        fs::write(&p1, b"\xff\xd8\xff\xe0first_photo_payload").unwrap();
        fs::write(&p2, b"\xff\xd8\xff\xe0second_photo_payload").unwrap();

        let opts = OrganizeOptions {
            prefer_zh: true,
            date_layout: "ym".to_string(),
            naming_mode: "keep_original".to_string(),
            skip_live_clips: true,
            dry_run: false,
            group_by_location: false,
            group_by_album: false,
            ..OrganizeOptions::default()
        };

        let cancel = AtomicBool::new(false);
        let res = organize_with_detailed_progress_cancellable(
            &staging,
            &dest,
            &opts,
            &HashMap::new(),
            Some(&cancel),
            |p| {
                if p.phase == "copy" {
                    cancel.store(true, Ordering::SeqCst);
                }
            },
        );

        let err = res.expect_err("expected BACKUP_CANCELLED");
        assert!(err.starts_with(BACKUP_CANCELLED_PREFIX), "got: {err}");
        assert!(dest.join(HASH_CACHE_FILENAME).is_file());
        let leftover_tmp = WalkDir::new(&dest)
            .into_iter()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().ends_with(".fotoshelf.tmp"));
        assert!(!leftover_tmp);

        // Verify record_known_file_hashes persists externally computed digests into HashCache
        let extra = staging.join("IMG_EXTRA.JPG");
        fs::write(&extra, b"\xff\xd8\xff\xe0extra_payload").unwrap();
        let digest = compute_sha256_file(&extra).unwrap();
        record_known_file_hashes(&dest, &[(extra.clone(), digest.clone())]);
        let mut cache = HashCache::load(&dest);
        assert_eq!(cache.lookup(&extra), Some(digest));
    }

    #[test]
    fn hardlink_from_source_shares_physical_file_and_reports_only_new_locations() {
        let tmp = TempDir::new().unwrap();
        let staging = tmp.path().join("未整理");
        let dest = tmp.path().join("FotoShelf");
        fs::create_dir_all(&staging).unwrap();
        fs::create_dir_all(&dest).unwrap();

        let f1 = staging.join("IMG_WZ.JPG");
        let payload1 = b"\xff\xd8\xff\xe0wuzhong_bytes_1";
        fs::write(&f1, payload1).unwrap();

        let mut hints = HashMap::new();
        hints.insert(
            "img_wz.jpg".to_string(),
            AssetHint {
                gps: Some((37.986, 106.208)), // China-Wuzhong
                albums: vec![],
            },
        );

        let opts = OrganizeOptions {
            prefer_zh: true,
            date_layout: "ym".to_string(),
            naming_mode: "keep_original".to_string(),
            skip_live_clips: true,
            dry_run: false,
            group_by_location: true,
            group_by_album: false,
            hardlink_from_source: true,
        };

        let r1 = organize_with_options(&staging, &dest, &opts, &hints, |_, _, _| {}).unwrap();
        assert_eq!(r1.new_photos, 1);
        assert_eq!(r1.location_links, 1);
        assert_eq!(r1.locations_found.len(), 1);

        let archived_f1 = WalkDir::new(&r1.photo_dir)
            .into_iter()
            .flatten()
            .find(|e| e.file_type().is_file() && e.file_name() == "IMG_WZ.JPG")
            .expect("archived IMG_WZ.JPG");
        assert_eq!(fs::read(archived_f1.path()).unwrap(), payload1);

        // Add second new photo in Shanghai -> incremental locations_found must list ONLY Shanghai, not stale Wuzhong!
        let f2 = staging.join("IMG_SH.JPG");
        fs::write(&f2, b"\xff\xd8\xff\xe0shanghai_bytes_2").unwrap();
        hints.insert(
            "img_sh.jpg".to_string(),
            AssetHint {
                gps: Some((31.2304, 121.4737)), // China-Shanghai
                albums: vec![],
            },
        );

        let r2 = organize_with_options(&staging, &dest, &opts, &hints, |_, _, _| {}).unwrap();
        assert_eq!(r2.new_photos, 1);
        assert_eq!(r2.skipped_duplicates, 1);
        assert_eq!(r2.location_links, 1);
        assert_eq!(r2.locations_found, vec!["中国-上海"]);
    }
}
