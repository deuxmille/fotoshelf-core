//! Updatable Global Offline GeoPack v2 (`SHGP`) spatial engine.
//!
//! Architecture:
//! - Ships a compiled, compact (~3 MB) global pack via `include_bytes!("../data/geopack.shgp")`
//!   built from GeoNames (CC-BY-4.0), Natural Earth boundaries (Public Domain), and Unicode CLDR.
//! - Supports 3-stage offline resolution:
//!   1. `1° x 1°` spatial grid -> Admin1 polygon containment (Ray-Casting even-odd) -> nearest
//!      city within that same Admin1 (or country fallback / municipality name).
//!   2. Admin0 country polygon containment -> nearest city within country (or city-state label).
//!   3. Expanding-ring coastal/island fallback within 300 km.
//! - Supports hot-reloading verified external `.shgp` updates without recompiling the app binary.

use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};

const SHGP_MAGIC: &[u8; 4] = b"SHGP";
const SHGP_FORMAT_VERSION: u16 = 2;
const MAX_HEADER_BYTES: usize = 1024 * 1024;
const MAX_COMPRESSED_BYTES: usize = 64 * 1024 * 1024;
const MAX_DECOMPRESSED_BYTES: u64 = 128 * 1024 * 1024;
const BUILTIN_GEOPACK_BYTES: &[u8] = include_bytes!("../data/geopack.shgp");

/// Production Ed25519 public key (32 bytes hex) for signed `.shgp` updates.
/// When left all-zero in development builds, SHA-256 + schema + probe validation still apply.
const GEOPACK_PUBLIC_KEY_HEX: &str =
    "4e27e5b7d329fbe82b3a5db0a280e84c772918658e6acc24cfd3dc527b0bacaa";

const GRID_W: usize = 360;
const GRID_H: usize = 180;
const GRID_CELLS: usize = GRID_W * GRID_H;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeoPackHeader {
    pub version: String,
    pub built_at: String,
    pub attribution: String,
    pub langs: Vec<String>,
    pub country_count: usize,
    pub admin1_count: usize,
    pub admin0_count: usize,
    pub city_count: usize,
    pub payload_sha256: String,
    pub signature_hex: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeoPackInfo {
    pub version: String,
    pub built_at: String,
    pub attribution: String,
    pub source: String,
    pub langs: Vec<String>,
    pub country_count: usize,
    pub admin1_count: usize,
    pub city_count: usize,
    pub size_bytes: usize,
    pub builtin_version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeoPackManifest {
    pub version: String,
    pub url: String,
    pub payload_sha256: String,
    pub signature_hex: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeoPackUpdateResult {
    pub updated: bool,
    pub info: GeoPackInfo,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedPlace {
    pub cc: String,
    pub country: String,
    pub city: Option<String>,
}

struct CountryRec {
    cc: [u8; 2],
    is_city_state: bool,
    name_ids: Vec<u32>,
}

struct BboxE4 {
    min_lat: i32,
    max_lat: i32,
    min_lon: i32,
    max_lon: i32,
}

struct Admin1Rec {
    country_idx: u16,
    is_municipality: bool,
    admin1_key_str: u32,
    name_ids: Vec<u32>,
    bbox: BboxE4,
    rings: Vec<Vec<(f32, f32)>>,
}

struct Admin0Rec {
    country_idx: u16,
    bbox: BboxE4,
    rings: Vec<Vec<(f32, f32)>>,
}

struct CityRec {
    country_idx: u16,
    lat: f32,
    lon: f32,
    name_ids: Vec<u32>,
}

pub struct GeoPack {
    header: GeoPackHeader,
    source: String,
    size_bytes: usize,
    strings: Vec<String>,
    countries: Vec<CountryRec>,
    admin1s: Vec<Admin1Rec>,
    admin0s: Vec<Admin0Rec>,
    cities: Vec<CityRec>,
    admin1_grid: Vec<Vec<u32>>,
    admin0_grid: Vec<Vec<u32>>,
    city_grid: Vec<Vec<u32>>,
    cities_by_admin1: HashMap<(u16, u32), Vec<u32>>,
    cities_by_country: HashMap<u16, Vec<u32>>,
}

struct ByteReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> ByteReader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| "geopack: offset overflow".to_string())?;
        if end > self.buf.len() {
            return Err("geopack: unexpected EOF while decoding payload".to_string());
        }
        let slice = &self.buf[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }

    fn read_u16(&mut self) -> Result<u16, String> {
        let b: [u8; 2] = self.take(2)?.try_into().map_err(|_| "read_u16")?;
        Ok(u16::from_le_bytes(b))
    }

    fn read_u32(&mut self) -> Result<u32, String> {
        let b: [u8; 4] = self.take(4)?.try_into().map_err(|_| "read_u32")?;
        Ok(u32::from_le_bytes(b))
    }

    fn read_i32(&mut self) -> Result<i32, String> {
        let b: [u8; 4] = self.take(4)?.try_into().map_err(|_| "read_i32")?;
        Ok(i32::from_le_bytes(b))
    }
}

fn read_rings(r: &mut ByteReader<'_>) -> Result<Vec<Vec<(f32, f32)>>, String> {
    let ring_count = r.read_u16()? as usize;
    let mut rings = Vec::with_capacity(ring_count);
    for _ in 0..ring_count {
        let pt_count = r.read_u32()? as usize;
        let mut pts = Vec::with_capacity(pt_count);
        let mut lat_e4: i32 = 0;
        let mut lon_e4: i32 = 0;
        for _ in 0..pt_count {
            lat_e4 = lat_e4.wrapping_add(r.read_i32()?);
            lon_e4 = lon_e4.wrapping_add(r.read_i32()?);
            pts.push((lat_e4 as f32 * 1e-4, lon_e4 as f32 * 1e-4));
        }
        rings.push(pts);
    }
    Ok(rings)
}

fn lat_to_tile(lat: f64) -> usize {
    (lat + 90.0).floor().clamp(0.0, (GRID_H - 1) as f64) as usize
}

fn lon_to_tile(lon: f64) -> usize {
    (lon + 180.0).floor().clamp(0.0, (GRID_W - 1) as f64) as usize
}

fn insert_bbox_into_grid(grid: &mut [Vec<u32>], bbox: &BboxE4, idx: u32) {
    let y0 = lat_to_tile(bbox.min_lat as f64 * 1e-4);
    let y1 = lat_to_tile(bbox.max_lat as f64 * 1e-4);
    let x0 = lon_to_tile(bbox.min_lon as f64 * 1e-4);
    let x1 = lon_to_tile(bbox.max_lon as f64 * 1e-4);
    for y in y0..=y1 {
        let row = y * GRID_W;
        for x in x0..=x1 {
            grid[row + x].push(idx);
        }
    }
}

fn point_in_rings(lat: f64, lon: f64, rings: &[Vec<(f32, f32)>]) -> bool {
    let mut inside = false;
    for ring in rings {
        let n = ring.len();
        if n < 3 {
            continue;
        }
        let mut j = n - 1;
        for i in 0..n {
            let yi = ring[i].0 as f64;
            let xi = ring[i].1 as f64;
            let yj = ring[j].0 as f64;
            let xj = ring[j].1 as f64;
            if ((yi > lat) != (yj > lat))
                && (lon < (xj - xi) * (lat - yi) / ((yj - yi) + 1e-18) + xi)
            {
                inside = !inside;
            }
            j = i;
        }
    }
    inside
}

fn haversine_km(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    const EARTH_RADIUS_KM: f64 = 6371.0;
    let p1 = lat1.to_radians();
    let p2 = lat2.to_radians();
    let dp = (lat2 - lat1).to_radians();
    let dl = (lon2 - lon1).to_radians();
    let a = (dp * 0.5).sin().powi(2) + p1.cos() * p2.cos() * (dl * 0.5).sin().powi(2);
    2.0 * EARTH_RADIUS_KM * a.sqrt().min(1.0).asin()
}

fn bbox_contains_e4(bbox: &BboxE4, lat: f64, lon: f64) -> bool {
    let min_la = bbox.min_lat as f64 * 1e-4;
    let max_la = bbox.max_lat as f64 * 1e-4;
    let min_lo = bbox.min_lon as f64 * 1e-4;
    let max_lo = bbox.max_lon as f64 * 1e-4;
    lat >= min_la && lat <= max_la && lon >= min_lo && lon <= max_lo
}

fn compare_versions(a: &str, b: &str) -> Ordering {
    let pa: Vec<u64> = a.split('.').filter_map(|s| s.parse().ok()).collect();
    let pb: Vec<u64> = b.split('.').filter_map(|s| s.parse().ok()).collect();
    let max_len = pa.len().max(pb.len());
    for i in 0..max_len {
        let va = *pa.get(i).unwrap_or(&0);
        let vb = *pb.get(i).unwrap_or(&0);
        match va.cmp(&vb) {
            Ordering::Equal => continue,
            ord => return ord,
        }
    }
    a.cmp(b)
}

fn verify_optional_ed25519(header: &GeoPackHeader) -> Result<(), String> {
    if GEOPACK_PUBLIC_KEY_HEX.chars().all(|c| c == '0') {
        return Ok(());
    }
    let sig_hex = header
        .signature_hex
        .as_deref()
        .ok_or_else(|| "geopack: missing Ed25519 signature".to_string())?;
    let pk_bytes = hex::decode(GEOPACK_PUBLIC_KEY_HEX)
        .map_err(|_| "geopack: invalid built-in public key".to_string())?;
    let pk_arr: [u8; 32] = pk_bytes
        .try_into()
        .map_err(|_| "geopack: invalid public key length".to_string())?;
    let key = VerifyingKey::from_bytes(&pk_arr)
        .map_err(|_| "geopack: malformed Ed25519 key".to_string())?;
    let sig_bytes = hex::decode(sig_hex.trim())
        .map_err(|_| "geopack: malformed signature hex".to_string())?;
    let sig_arr: [u8; 64] = sig_bytes
        .try_into()
        .map_err(|_| "geopack: invalid signature length".to_string())?;
    let sig = Signature::from_bytes(&sig_arr);
    key.verify(header.payload_sha256.as_bytes(), &sig)
        .map_err(|_| "geopack: Ed25519 signature verification failed".to_string())
}

impl GeoPack {
    pub fn from_shgp_bytes(bytes: &[u8], source: &str) -> Result<Self, String> {
        if bytes.len() < 10 || &bytes[0..4] != SHGP_MAGIC {
            return Err("geopack: invalid SHGP file magic".to_string());
        }
        let format_version = u16::from_le_bytes([bytes[4], bytes[5]]);
        if format_version != SHGP_FORMAT_VERSION {
            return Err(format!("geopack: unsupported format v{format_version}"));
        }
        let header_len = u32::from_le_bytes([bytes[6], bytes[7], bytes[8], bytes[9]]) as usize;
        if header_len == 0 || header_len > MAX_HEADER_BYTES || 10 + header_len > bytes.len() {
            return Err("geopack: invalid header length".to_string());
        }

        let header: GeoPackHeader = serde_json::from_slice(&bytes[10..10 + header_len])
            .map_err(|e| format!("geopack: corrupt header JSON: {e}"))?;
        if header.langs.is_empty() {
            return Err("geopack: header declares zero languages".to_string());
        }
        let num_langs = header.langs.len();
        let compressed = &bytes[10 + header_len..];
        if compressed.len() > MAX_COMPRESSED_BYTES {
            return Err("geopack: compressed payload exceeds safety limit".to_string());
        }

        let actual_sha = hex::encode(Sha256::digest(compressed));
        if !actual_sha.eq_ignore_ascii_case(&header.payload_sha256) {
            return Err("geopack: payload SHA-256 verification failed".to_string());
        }
        verify_optional_ed25519(&header)?;

        let mut raw = Vec::new();
        let decoder = GzDecoder::new(compressed);
        decoder
            .take(MAX_DECOMPRESSED_BYTES + 1)
            .read_to_end(&mut raw)
            .map_err(|e| format!("geopack: gzip decode failed: {e}"))?;
        if raw.len() as u64 > MAX_DECOMPRESSED_BYTES {
            return Err("geopack: decompressed payload exceeds limit".to_string());
        }

        let mut r = ByteReader::new(&raw);

        // 1. String table
        let str_count = r.read_u32()? as usize;
        let mut strings = Vec::with_capacity(str_count);
        for _ in 0..str_count {
            let slen = r.read_u16()? as usize;
            let sbytes = r.take(slen)?;
            let s = std::str::from_utf8(sbytes)
                .map_err(|_| "geopack: non-UTF-8 string table entry".to_string())?
                .to_string();
            strings.push(s);
        }

        let read_name_ids = |reader: &mut ByteReader<'_>| -> Result<Vec<u32>, String> {
            let mut ids = Vec::with_capacity(num_langs);
            for _ in 0..num_langs {
                let sid = reader.read_u32()?;
                if (sid as usize) >= strings.len() {
                    return Err("geopack: string id out of bounds".to_string());
                }
                ids.push(sid);
            }
            Ok(ids)
        };

        // 2. Countries
        let country_count = r.read_u16()? as usize;
        let mut countries = Vec::with_capacity(country_count);
        for _ in 0..country_count {
            let cc_b = r.take(2)?;
            let cc = [cc_b[0], cc_b[1]];
            let flags = r.read_u8()?;
            let name_ids = read_name_ids(&mut r)?;
            countries.push(CountryRec {
                cc,
                is_city_state: (flags & 1) != 0,
                name_ids,
            });
        }

        // 3. Admin1 polygons
        let admin1_count = r.read_u32()? as usize;
        let mut admin1s = Vec::with_capacity(admin1_count);
        let mut admin1_grid: Vec<Vec<u32>> = vec![Vec::new(); GRID_CELLS];
        for idx in 0..admin1_count {
            let country_idx = r.read_u16()?;
            if (country_idx as usize) >= countries.len() {
                return Err("geopack: admin1 country_idx out of bounds".to_string());
            }
            let flags = r.read_u8()?;
            let admin1_key_str = r.read_u32()?;
            if (admin1_key_str as usize) >= strings.len() {
                return Err("geopack: admin1 key out of bounds".to_string());
            }
            let name_ids = read_name_ids(&mut r)?;
            let bbox = BboxE4 {
                min_lat: r.read_i32()?,
                max_lat: r.read_i32()?,
                min_lon: r.read_i32()?,
                max_lon: r.read_i32()?,
            };
            let rings = read_rings(&mut r)?;
            insert_bbox_into_grid(&mut admin1_grid, &bbox, idx as u32);
            admin1s.push(Admin1Rec {
                country_idx,
                is_municipality: (flags & 1) != 0,
                admin1_key_str,
                name_ids,
                bbox,
                rings,
            });
        }

        // 4. Admin0 polygons
        let admin0_count = r.read_u32()? as usize;
        let mut admin0s = Vec::with_capacity(admin0_count);
        let mut admin0_grid: Vec<Vec<u32>> = vec![Vec::new(); GRID_CELLS];
        for idx in 0..admin0_count {
            let country_idx = r.read_u16()?;
            if (country_idx as usize) >= countries.len() {
                return Err("geopack: admin0 country_idx out of bounds".to_string());
            }
            let bbox = BboxE4 {
                min_lat: r.read_i32()?,
                max_lat: r.read_i32()?,
                min_lon: r.read_i32()?,
                max_lon: r.read_i32()?,
            };
            let rings = read_rings(&mut r)?;
            insert_bbox_into_grid(&mut admin0_grid, &bbox, idx as u32);
            admin0s.push(Admin0Rec {
                country_idx,
                bbox,
                rings,
            });
        }

        // 5. Cities
        let city_count = r.read_u32()? as usize;
        let mut cities = Vec::with_capacity(city_count);
        let mut city_grid: Vec<Vec<u32>> = vec![Vec::new(); GRID_CELLS];
        let mut cities_by_admin1: HashMap<(u16, u32), Vec<u32>> = HashMap::new();
        let mut cities_by_country: HashMap<u16, Vec<u32>> = HashMap::new();
        for idx in 0..city_count {
            let country_idx = r.read_u16()?;
            if (country_idx as usize) >= countries.len() {
                return Err("geopack: city country_idx out of bounds".to_string());
            }
            let admin1_key_str = r.read_u32()?;
            let lat = r.read_i32()? as f32 * 1e-4;
            let lon = r.read_i32()? as f32 * 1e-4;
            let _pop = r.read_u32()?;
            let name_ids = read_name_ids(&mut r)?;

            let cell = lat_to_tile(lat as f64) * GRID_W + lon_to_tile(lon as f64);
            let idx_u32 = idx as u32;
            city_grid[cell].push(idx_u32);
            if admin1_key_str != 0 {
                cities_by_admin1
                    .entry((country_idx, admin1_key_str))
                    .or_default()
                    .push(idx_u32);
            }
            cities_by_country
                .entry(country_idx)
                .or_default()
                .push(idx_u32);

            cities.push(CityRec {
                country_idx,
                lat,
                lon,
                name_ids,
            });
        }

        Ok(Self {
            header,
            source: source.to_string(),
            size_bytes: bytes.len(),
            strings,
            countries,
            admin1s,
            admin0s,
            cities,
            admin1_grid,
            admin0_grid,
            city_grid,
            cities_by_admin1,
            cities_by_country,
        })
    }

    pub fn info(&self, builtin_version: &str) -> GeoPackInfo {
        GeoPackInfo {
            version: self.header.version.clone(),
            built_at: self.header.built_at.clone(),
            attribution: self.header.attribution.clone(),
            source: self.source.clone(),
            langs: self.header.langs.clone(),
            country_count: self.countries.len(),
            admin1_count: self.admin1s.len(),
            city_count: self.cities.len(),
            size_bytes: self.size_bytes,
            builtin_version: builtin_version.to_string(),
        }
    }

    pub fn resolve_lang_idx(&self, lang: &str) -> usize {
        let low = lang.trim().to_ascii_lowercase();
        let target = if low.starts_with("zh") {
            "zh"
        } else if low.starts_with("ja") {
            "ja"
        } else if low.starts_with("ko") {
            "ko"
        } else if low.starts_with("fr") {
            "fr"
        } else if low.starts_with("de") {
            "de"
        } else if low.starts_with("es") {
            "es"
        } else {
            "en"
        };
        self.header
            .langs
            .iter()
            .position(|l| l.eq_ignore_ascii_case(target))
            .unwrap_or(0)
    }

    fn str_at(&self, id: u32) -> &str {
        self.strings
            .get(id as usize)
            .map(String::as_str)
            .unwrap_or("")
    }

    fn nearest_in_indices(&self, indices: &[u32], lat: f64, lon: f64) -> Option<(usize, f64)> {
        let mut best: Option<(usize, f64)> = None;
        for &raw_idx in indices {
            let idx = raw_idx as usize;
            let c = &self.cities[idx];
            let d = haversine_km(lat, lon, c.lat as f64, c.lon as f64);
            if best.map(|(_, bd)| d < bd).unwrap_or(true) {
                best = Some((idx, d));
            }
        }
        best
    }

    pub fn resolve(&self, lat: f64, lon: f64, lang: &str) -> Option<ResolvedPlace> {
        let lang_idx = self.resolve_lang_idx(lang);
        let cell = lat_to_tile(lat) * GRID_W + lon_to_tile(lon);

        // Stage 1: Admin1 Polygon Containment -> Country + Province-bound City (or Municipality / City-State)
        for &poly_idx_u32 in &self.admin1_grid[cell] {
            let poly = &self.admin1s[poly_idx_u32 as usize];
            if !bbox_contains_e4(&poly.bbox, lat, lon) {
                continue;
            }
            if !point_in_rings(lat, lon, &poly.rings) {
                continue;
            }
            let country = &self.countries[poly.country_idx as usize];
            let cc = String::from_utf8_lossy(&country.cc).to_string();
            let country_name = self.str_at(country.name_ids[lang_idx]).to_string();

            if country.is_city_state {
                return Some(ResolvedPlace {
                    cc,
                    country: country_name,
                    city: None,
                });
            }
            if poly.is_municipality {
                let muni = self.str_at(poly.name_ids[lang_idx]).to_string();
                return Some(ResolvedPlace {
                    cc,
                    country: country_name,
                    city: (!muni.is_empty()).then_some(muni),
                });
            }

            if let Some(pool) = self
                .cities_by_admin1
                .get(&(poly.country_idx, poly.admin1_key_str))
            {
                if let Some((city_idx, _)) = self.nearest_in_indices(pool, lat, lon) {
                    let cname = self.str_at(self.cities[city_idx].name_ids[lang_idx]).to_string();
                    return Some(ResolvedPlace {
                        cc,
                        country: country_name,
                        city: (!cname.is_empty()).then_some(cname),
                    });
                }
            }

            if let Some(cpool) = self.cities_by_country.get(&poly.country_idx) {
                if let Some((city_idx, dist_km)) = self.nearest_in_indices(cpool, lat, lon) {
                    if dist_km <= 250.0 {
                        let cname =
                            self.str_at(self.cities[city_idx].name_ids[lang_idx]).to_string();
                        return Some(ResolvedPlace {
                            cc,
                            country: country_name,
                            city: (!cname.is_empty()).then_some(cname),
                        });
                    }
                }
            }

            let admin_name = self.str_at(poly.name_ids[lang_idx]).to_string();
            return Some(ResolvedPlace {
                cc,
                country: country_name,
                city: (!admin_name.is_empty()).then_some(admin_name),
            });
        }

        // Stage 2: Admin0 Country Polygon Containment
        for &poly_idx_u32 in &self.admin0_grid[cell] {
            let poly = &self.admin0s[poly_idx_u32 as usize];
            if !bbox_contains_e4(&poly.bbox, lat, lon) {
                continue;
            }
            if !point_in_rings(lat, lon, &poly.rings) {
                continue;
            }
            let country = &self.countries[poly.country_idx as usize];
            let cc = String::from_utf8_lossy(&country.cc).to_string();
            let country_name = self.str_at(country.name_ids[lang_idx]).to_string();
            if country.is_city_state {
                return Some(ResolvedPlace {
                    cc,
                    country: country_name,
                    city: None,
                });
            }
            if let Some(cpool) = self.cities_by_country.get(&poly.country_idx) {
                if let Some((city_idx, dist_km)) = self.nearest_in_indices(cpool, lat, lon) {
                    if dist_km <= 300.0 {
                        let cname =
                            self.str_at(self.cities[city_idx].name_ids[lang_idx]).to_string();
                        return Some(ResolvedPlace {
                            cc,
                            country: country_name,
                            city: (!cname.is_empty()).then_some(cname),
                        });
                    }
                }
            }
            return Some(ResolvedPlace {
                cc,
                country: country_name,
                city: None,
            });
        }

        // Stage 3: Coastal / beach / island nearest-city fallback within 300 km
        let y0 = lat_to_tile(lat) as isize;
        let x0 = lon_to_tile(lon) as isize;
        let lon_radius: isize = if lat.abs() > 60.0 { 6 } else { 3 };
        let mut best: Option<(usize, f64)> = None;
        for dy in -3..=3 {
            let y = y0 + dy;
            if !(0..GRID_H as isize).contains(&y) {
                continue;
            }
            let row = (y as usize) * GRID_W;
            for dx in -lon_radius..=lon_radius {
                let x = (x0 + dx).rem_euclid(GRID_W as isize) as usize;
                for &raw_idx in &self.city_grid[row + x] {
                    let idx = raw_idx as usize;
                    let c = &self.cities[idx];
                    let d = haversine_km(lat, lon, c.lat as f64, c.lon as f64);
                    if d <= 300.0 && best.map(|(_, bd)| d < bd).unwrap_or(true) {
                        best = Some((idx, d));
                    }
                }
            }
        }

        if let Some((city_idx, _)) = best {
            let c = &self.cities[city_idx];
            let country = &self.countries[c.country_idx as usize];
            let cc = String::from_utf8_lossy(&country.cc).to_string();
            let country_name = self.str_at(country.name_ids[lang_idx]).to_string();
            if country.is_city_state {
                return Some(ResolvedPlace {
                    cc,
                    country: country_name,
                    city: None,
                });
            }
            let cname = self.str_at(c.name_ids[lang_idx]).to_string();
            return Some(ResolvedPlace {
                cc,
                country: country_name,
                city: (!cname.is_empty()).then_some(cname),
            });
        }

        None
    }
}

fn active_pack_file_path() -> PathBuf {
    let base = dirs::data_local_dir().unwrap_or_else(|| PathBuf::from("."));
    base.join("FotoShelf").join("geodata").join("active.shgp")
}

fn builtin_version_string() -> &'static str {
    static BUILTIN_VER: OnceLock<String> = OnceLock::new();
    BUILTIN_VER
        .get_or_init(|| {
            GeoPack::from_shgp_bytes(BUILTIN_GEOPACK_BYTES, "builtin")
                .map(|p| p.header.version)
                .unwrap_or_else(|_| "0.0.0".to_string())
        })
        .as_str()
}

fn pack_lock() -> &'static RwLock<Arc<GeoPack>> {
    static ACTIVE_PACK: OnceLock<RwLock<Arc<GeoPack>>> = OnceLock::new();
    ACTIVE_PACK.get_or_init(|| {
        let builtin = GeoPack::from_shgp_bytes(BUILTIN_GEOPACK_BYTES, "builtin")
            .expect("built-in SHGP geopack must always be valid");
        let ext_path = active_pack_file_path();
        if let Ok(ext_bytes) = fs::read(&ext_path) {
            if let Ok(ext_pack) = GeoPack::from_shgp_bytes(&ext_bytes, "external") {
                if compare_versions(&ext_pack.header.version, &builtin.header.version)
                    != Ordering::Less
                {
                    return RwLock::new(Arc::new(ext_pack));
                }
            }
        }
        RwLock::new(Arc::new(builtin))
    })
}

pub fn active_pack() -> Arc<GeoPack> {
    let lock = pack_lock();
    Arc::clone(&lock.read().unwrap_or_else(|e| e.into_inner()))
}

pub fn active_pack_info() -> GeoPackInfo {
    active_pack().info(builtin_version_string())
}

fn verify_smoke_probes(pack: &GeoPack) -> Result<(), String> {
    let yt = pack
        .resolve(37.53242, 121.36799, "zh")
        .ok_or_else(|| "geopack smoke failed: Yantai missing".to_string())?;
    if yt.city.as_deref() != Some("烟台") {
        return Err(format!("geopack smoke failed: expected 烟台, got {:?}", yt));
    }
    let tk = pack
        .resolve(35.6589, 139.7066, "en")
        .ok_or_else(|| "geopack smoke failed: Tokyo missing".to_string())?;
    if tk.city.as_deref() != Some("Tokyo") {
        return Err(format!("geopack smoke failed: expected Tokyo, got {:?}", tk));
    }
    Ok(())
}

pub fn install_geopack_from_bytes(bytes: &[u8]) -> Result<GeoPackInfo, String> {
    let pack = GeoPack::from_shgp_bytes(bytes, "external")?;
    if pack.countries.len() < 150 || pack.cities.len() < 5000 {
        return Err("地理包内容不完整（国家或城市数量过少）".to_string());
    }
    verify_smoke_probes(&pack)?;

    let target = active_pack_file_path();
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建地理包目录失败: {e}"))?;
    }
    let tmp = target.with_extension("shgp.tmp");
    fs::write(&tmp, bytes).map_err(|e| format!("写入临时地理包失败: {e}"))?;
    if target.exists() {
        let _ = fs::remove_file(&target);
    }
    fs::rename(&tmp, &target).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("切换离线地理包失败: {e}")
    })?;

    let info = pack.info(builtin_version_string());
    let lock = pack_lock();
    let mut guard = lock.write().unwrap_or_else(|e| e.into_inner());
    *guard = Arc::new(pack);
    Ok(info)
}

pub fn install_geopack_from_file(path: &Path) -> Result<GeoPackInfo, String> {
    let bytes = fs::read(path).map_err(|e| format!("读取地理包文件失败: {e}"))?;
    install_geopack_from_bytes(&bytes)
}

pub fn reset_to_builtin_geopack() -> Result<GeoPackInfo, String> {
    let builtin = GeoPack::from_shgp_bytes(BUILTIN_GEOPACK_BYTES, "builtin")?;
    let target = active_pack_file_path();
    if target.exists() {
        fs::remove_file(&target).map_err(|e| format!("移除外部地理包失败: {e}"))?;
    }
    let info = builtin.info(builtin_version_string());
    let lock = pack_lock();
    let mut guard = lock.write().unwrap_or_else(|e| e.into_inner());
    *guard = Arc::new(builtin);
    Ok(info)
}

#[cfg(feature = "online-geopack")]
pub async fn update_geopack_from_manifest_url(
    manifest_url: &str,
) -> Result<GeoPackUpdateResult, String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .build()
        .map_err(|e| e.to_string())?;
    let manifest: GeoPackManifest = client
        .get(manifest_url)
        .send()
        .await
        .map_err(|e| format!("获取地理包清单失败: {e}"))?
        .error_for_status()
        .map_err(|e| format!("地理包清单响应异常: {e}"))?
        .json()
        .await
        .map_err(|e| format!("解析地理包清单失败: {e}"))?;

    let cur_info = active_pack_info();
    if compare_versions(&manifest.version, &cur_info.version) != Ordering::Greater {
        return Ok(GeoPackUpdateResult {
            updated: false,
            info: cur_info,
        });
    }

    let bytes = client
        .get(&manifest.url)
        .send()
        .await
        .map_err(|e| format!("下载新版地理包失败: {e}"))?
        .error_for_status()
        .map_err(|e| format!("下载新版地理包异常: {e}"))?
        .bytes()
        .await
        .map_err(|e| format!("读取地理包数据失败: {e}"))?;

    let info = install_geopack_from_bytes(&bytes)?;
    Ok(GeoPackUpdateResult {
        updated: true,
        info,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_builtin_geopack_and_verifies_scale() {
        let pack = GeoPack::from_shgp_bytes(BUILTIN_GEOPACK_BYTES, "builtin").unwrap();
        assert!(pack.countries.len() >= 240);
        assert!(pack.admin1s.len() >= 4000);
        assert!(pack.cities.len() >= 25000);
        assert!(pack.header.langs.contains(&"zh".to_string()));
        assert!(pack.header.langs.contains(&"en".to_string()));
        assert!(pack.header.langs.contains(&"ja".to_string()));
    }

    #[test]
    fn resolves_multilingual_cities_and_rejects_corrupt_packs() {
        let pack = active_pack();
        let tokyo_ja = pack.resolve(35.6589, 139.7066, "ja").unwrap();
        assert_eq!(tokyo_ja.country, "日本");
        assert_eq!(tokyo_ja.city.as_deref(), Some("東京"));

        let paris_fr = pack.resolve(48.8412, 2.3003, "fr").unwrap();
        assert_eq!(paris_fr.country, "France");
        assert_eq!(paris_fr.city.as_deref(), Some("Paris"));

        assert!(GeoPack::from_shgp_bytes(b"BAD!", "test").is_err());
        let mut tampered = BUILTIN_GEOPACK_BYTES.to_vec();
        let last = tampered.len() - 1;
        tampered[last] ^= 0xFF;
        assert!(GeoPack::from_shgp_bytes(&tampered, "tampered").is_err());
    }

    #[test]
    fn parses_reversioned_external_shgp_and_orders_versions_accurately() {
        let hlen = u32::from_le_bytes(BUILTIN_GEOPACK_BYTES[6..10].try_into().unwrap()) as usize;
        let mut hdr: GeoPackHeader =
            serde_json::from_slice(&BUILTIN_GEOPACK_BYTES[10..10 + hlen]).unwrap();
        let builtin_ver = hdr.version.clone();
        hdr.version = "2099.12.0".to_string();
        let new_hdr = serde_json::to_vec(&hdr).unwrap();

        let mut ext_bytes = Vec::with_capacity(10 + new_hdr.len() + BUILTIN_GEOPACK_BYTES.len());
        ext_bytes.extend_from_slice(SHGP_MAGIC);
        ext_bytes.extend_from_slice(&SHGP_FORMAT_VERSION.to_le_bytes());
        ext_bytes.extend_from_slice(&(new_hdr.len() as u32).to_le_bytes());
        ext_bytes.extend_from_slice(&new_hdr);
        ext_bytes.extend_from_slice(&BUILTIN_GEOPACK_BYTES[10 + hlen..]);

        let ext_pack = GeoPack::from_shgp_bytes(&ext_bytes, "external").unwrap();
        verify_smoke_probes(&ext_pack).unwrap();
        let ext_info = ext_pack.info(&builtin_ver);
        assert_eq!(ext_info.version, "2099.12.0");
        assert_eq!(ext_info.source, "external");
        assert_eq!(
            compare_versions(&ext_info.version, &builtin_ver),
            Ordering::Greater
        );

        // Tampering the Ed25519 signature must fail strict verification
        hdr.signature_hex = Some("00".repeat(64));
        let bad_hdr = serde_json::to_vec(&hdr).unwrap();
        let mut bad_bytes = Vec::with_capacity(10 + bad_hdr.len() + BUILTIN_GEOPACK_BYTES.len());
        bad_bytes.extend_from_slice(SHGP_MAGIC);
        bad_bytes.extend_from_slice(&SHGP_FORMAT_VERSION.to_le_bytes());
        bad_bytes.extend_from_slice(&(bad_hdr.len() as u32).to_le_bytes());
        bad_bytes.extend_from_slice(&bad_hdr);
        bad_bytes.extend_from_slice(&BUILTIN_GEOPACK_BYTES[10 + hlen..]);
        assert!(GeoPack::from_shgp_bytes(&bad_bytes, "tampered-sig").is_err());
    }
}
