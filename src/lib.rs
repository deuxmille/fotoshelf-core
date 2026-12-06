//! Pure-Rust, zero-network, copy-only photo & video organizer core for FotoShelf.
//!
//! Includes byte-level SHA-256 deduplication, EXIF/QuickTime UTC capture timestamps,
//! an embedded 29,078-city offline reverse-geocoding database (`data/geopack.shgp`),
//! and NTFS/APFS zero-extra-space hardlink views by location and album.

use serde::{Deserialize, Serialize};

pub mod geo;
pub mod geopack;
pub mod metadata;
pub mod organizer;
pub mod transfer;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PhotoAssetRecord {
    pub z_pk: i64,
    pub directory: String,
    pub filename: String,
    pub original_filename: Option<String>,
    pub afc_path: String,
    pub kind: String,
    pub capture_unix_ts: Option<i64>,
    pub is_local: bool,
    pub size_bytes: u64,
    pub albums: Vec<String>,
    pub gps: Option<(f64, f64)>,
}
