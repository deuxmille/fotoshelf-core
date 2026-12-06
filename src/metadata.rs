//! Pure-Rust, 0-GPL / 0-LGPL media metadata parser.
//!
//! - Reads JPEG/TIFF/PNG EXIF via `kamadak-exif` (BSD-2).
//! - Reads `.HEIC` / `.HEIF` EXIF directly from ISO-BMFF `meta -> iinf + iloc` boxes
//!   without decoding pixels (zero `libheif` LGPL dependency).
//! - Reads `.MOV` / `.MP4` / `.M4V` Apple QuickTime `com.apple.quicktime.creationdate`,
//!   `make`, `model`, and `mvhd` creation_time by seeking past `mdat` in < 1 ms
//!   (zero `ffprobe` GPL binary dependency).

use chrono::{DateTime, Local, NaiveDateTime, TimeZone, Utc};
use exif::{In, Reader as ExifReader, Tag};
use std::collections::HashMap;
use std::fs::{File, FileTimes, OpenOptions};
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

const QUICKTIME_EPOCH_OFFSET: i64 = 2_082_844_800; // Seconds between 1904-01-01 and 1970-01-01
const VALID_MIN_YEAR: i32 = 1995;
const VALID_MAX_YEAR: i32 = 2100;

pub const PHOTO_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "heic", "heif", "webp", "dng", "cr2", "nef", "arw", "rw2",
];
pub const VIDEO_EXTENSIONS: &[&str] = &["mov", "mp4", "m4v", "avi", "mkv", "mts", "3gp"];

#[derive(Debug, Clone)]
pub struct MediaMetadata {
    pub capture_time: DateTime<Local>,
    pub device: String,
    pub time_source: String,
    pub gps: Option<(f64, f64)>,
}

pub fn file_ext_lower(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default()
}

pub fn is_photo_path(path: &Path) -> bool {
    let ext = file_ext_lower(path);
    PHOTO_EXTENSIONS.iter().any(|e| *e == ext)
}

pub fn is_video_path(path: &Path) -> bool {
    let ext = file_ext_lower(path);
    VIDEO_EXTENSIONS.iter().any(|e| *e == ext)
}

pub fn is_supported_media(path: &Path) -> bool {
    is_photo_path(path) || is_video_path(path)
}

pub fn is_live_photo_video_clip(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.to_ascii_uppercase().ends_with("_HEVC.MOV"))
        .unwrap_or(false)
}

pub fn sanitize_device(make: &str, model: &str) -> String {
    let make_c = make.trim().trim_matches('\0').replace(' ', "_");
    let model_c = model.trim().trim_matches('\0').replace(' ', "_");
    if make_c.is_empty() && model_c.is_empty() {
        return "UnknownDevice".to_string();
    }
    let combined = if !make_c.is_empty()
        && model_c
            .to_ascii_lowercase()
            .starts_with(&make_c.to_ascii_lowercase())
    {
        model_c
    } else if make_c.is_empty() {
        model_c
    } else if model_c.is_empty() {
        make_c
    } else {
        format!("{make_c}_{model_c}")
    };

    let cleaned: String = combined
        .chars()
        .map(|c| match c {
            '\\' | '/' | '*' | '?' | ':' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            _ => c,
        })
        .collect();
    let trimmed = cleaned.trim_matches('_').to_string();
    if trimmed.is_empty() {
        "UnknownDevice".to_string()
    } else {
        trimmed
    }
}

fn validate_local_dt(dt: DateTime<Local>) -> Option<DateTime<Local>> {
    use chrono::Datelike;
    if (VALID_MIN_YEAR..=VALID_MAX_YEAR).contains(&dt.year()) {
        Some(dt)
    } else {
        None
    }
}

pub fn parse_datetime_string(raw: &str) -> Option<DateTime<Local>> {
    let text = raw.trim().trim_matches('\0').trim_matches('"');
    if text.is_empty() {
        return None;
    }

    // RFC 3339 / ISO-8601 with offset e.g. "2026-12-01T17:08:21+0800" or "+08:00" or "Z"
    let normalized = if text.len() >= 5 {
        let bytes = text.as_bytes();
        let sign_pos = text.len() - 5;
        if (bytes[sign_pos] == b'+' || bytes[sign_pos] == b'-')
            && bytes[sign_pos + 1..].iter().all(|b| b.is_ascii_digit())
        {
            format!("{}:{}", &text[..text.len() - 2], &text[text.len() - 2..])
        } else {
            text.to_string()
        }
    } else {
        text.to_string()
    };

    if let Ok(fixed) = DateTime::parse_from_rfc3339(&normalized) {
        return validate_local_dt(fixed.with_timezone(&Local));
    }

    for fmt in [
        "%Y:%m:%d %H:%M:%S",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S",
        "%Y/%m/%d %H:%M:%S",
    ] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(text, fmt) {
            if let Some(local) = Local.from_local_datetime(&naive).earliest() {
                return validate_local_dt(local);
            }
        }
    }
    None
}

fn parse_exif_from_tiff_bytes(
    tiff_bytes: &[u8],
) -> (Option<DateTime<Local>>, String, Option<(f64, f64)>) {
    let Ok(exif_data) = ExifReader::new().read_raw(tiff_bytes.to_vec()) else {
        return (None, "UnknownDevice".to_string(), None);
    };
    extract_fields_from_exif(&exif_data)
}

fn dms_to_decimal(field: &exif::Field) -> Option<f64> {
    if let exif::Value::Rational(ref vals) = field.value {
        if vals.len() >= 3 {
            let d = vals[0].to_f64();
            let m = vals[1].to_f64();
            let s = vals[2].to_f64();
            if d.is_finite() && m.is_finite() && s.is_finite() {
                return Some(d + m / 60.0 + s / 3600.0);
            }
        }
    }
    None
}

fn extract_gps_from_exif(exif_data: &exif::Exif) -> Option<(f64, f64)> {
    let lat_raw = exif_data
        .get_field(Tag::GPSLatitude, In::PRIMARY)
        .and_then(dms_to_decimal)?;
    let lon_raw = exif_data
        .get_field(Tag::GPSLongitude, In::PRIMARY)
        .and_then(dms_to_decimal)?;

    let lat_ref = exif_data
        .get_field(Tag::GPSLatitudeRef, In::PRIMARY)
        .map(|f| f.display_value().to_string().trim_matches('"').to_ascii_uppercase())
        .unwrap_or_else(|| "N".to_string());
    let lon_ref = exif_data
        .get_field(Tag::GPSLongitudeRef, In::PRIMARY)
        .map(|f| f.display_value().to_string().trim_matches('"').to_ascii_uppercase())
        .unwrap_or_else(|| "E".to_string());

    let lat = if lat_ref.starts_with('S') { -lat_raw } else { lat_raw };
    let lon = if lon_ref.starts_with('W') { -lon_raw } else { lon_raw };
    crate::geo::validate_coords(lat, lon)
}

fn extract_fields_from_exif(
    exif_data: &exif::Exif,
) -> (Option<DateTime<Local>>, String, Option<(f64, f64)>) {
    let dt = [
        Tag::DateTimeOriginal,
        Tag::DateTimeDigitized,
        Tag::DateTime,
    ]
    .iter()
    .find_map(|tag| {
        exif_data
            .get_field(*tag, In::PRIMARY)
            .and_then(|f| parse_datetime_string(&f.display_value().to_string()))
    });

    let make = exif_data
        .get_field(Tag::Make, In::PRIMARY)
        .map(|f| f.display_value().to_string().trim_matches('"').to_string())
        .unwrap_or_default();
    let model = exif_data
        .get_field(Tag::Model, In::PRIMARY)
        .map(|f| f.display_value().to_string().trim_matches('"').to_string())
        .unwrap_or_default();

    let gps = extract_gps_from_exif(exif_data);
    (dt, sanitize_device(&make, &model), gps)
}

fn extract_standard_photo_exif(
    path: &Path,
) -> (Option<DateTime<Local>>, String, Option<(f64, f64)>) {
    let Ok(file) = File::open(path) else {
        return (None, "UnknownDevice".to_string(), None);
    };
    let mut reader = BufReader::new(file);
    match ExifReader::new().read_from_container(&mut reader) {
        Ok(exif_data) => extract_fields_from_exif(&exif_data),
        Err(_) => (None, "UnknownDevice".to_string(), None),
    }
}

// ============================================================================
// Pure-Rust ISO-BMFF Atom Parser (handles BOTH .HEIC EXIF & .MOV/.MP4 QuickTime)
// ============================================================================

#[derive(Debug, Clone, Copy)]
struct BoxHeader {
    kind: [u8; 4],
    data_start: u64,
    end: u64,
}

fn read_box_header<R: Read + Seek>(reader: &mut R, limit: u64) -> Option<BoxHeader> {
    let start = reader.stream_position().ok()?;
    if start + 8 > limit {
        return None;
    }
    let mut buf = [0u8; 8];
    reader.read_exact(&mut buf).ok()?;
    let size32 = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as u64;
    let kind = [buf[4], buf[5], buf[6], buf[7]];

    let (data_start, end) = if size32 == 1 {
        if start + 16 > limit {
            return None;
        }
        let mut ext = [0u8; 8];
        reader.read_exact(&mut ext).ok()?;
        let size64 = u64::from_be_bytes(ext);
        if size64 < 16 || start + size64 > limit {
            return None;
        }
        (start + 16, start + size64)
    } else if size32 == 0 {
        (start + 8, limit)
    } else {
        if size32 < 8 || start + size32 > limit {
            return None;
        }
        (start + 8, start + size32)
    };

    Some(BoxHeader {
        kind,
        data_start,
        end,
    })
}

fn read_be_uint(slice: &[u8]) -> u64 {
    let mut val = 0u64;
    for &b in slice {
        val = (val << 8) | (b as u64);
    }
    val
}

/// Extract raw EXIF TIFF payload from a `.HEIC`/`.HEIF` ISO-BMFF container (zero pixel decoding).
fn extract_heic_exif(path: &Path) -> (Option<DateTime<Local>>, String, Option<(f64, f64)>) {
    let Ok(mut file) = File::open(path) else {
        return (None, "UnknownDevice".to_string(), None);
    };
    let Ok(file_len) = file.seek(SeekFrom::End(0)) else {
        return (None, "UnknownDevice".to_string(), None);
    };
    if file.seek(SeekFrom::Start(0)).is_err() {
        return (None, "UnknownDevice".to_string(), None);
    }

    let mut pos = 0u64;
    while pos < file_len {
        if file.seek(SeekFrom::Start(pos)).is_err() {
            break;
        }
        let Some(hdr) = read_box_header(&mut file, file_len) else {
            break;
        };
        if &hdr.kind == b"meta" && hdr.data_start + 4 <= hdr.end {
            // `meta` is a FullBox (4-byte version+flags)
            let mut exif_item_id: Option<u32> = None;
            let mut item_locations: HashMap<u32, (u64, u64)> = HashMap::new();

            let mut sub_pos = hdr.data_start + 4;
            while sub_pos < hdr.end {
                if file.seek(SeekFrom::Start(sub_pos)).is_err() {
                    break;
                }
                let Some(sub) = read_box_header(&mut file, hdr.end) else {
                    break;
                };
                let body_len = (sub.end - sub.data_start) as usize;
                if (&sub.kind == b"iinf" || &sub.kind == b"iloc") && body_len <= 4 * 1024 * 1024 {
                    let mut body = vec![0u8; body_len];
                    if file.read_exact(&mut body).is_ok() {
                        if &sub.kind == b"iinf" {
                            exif_item_id = parse_iinf_for_exif_id(&body);
                        } else if &sub.kind == b"iloc" {
                            parse_iloc(&body, &mut item_locations);
                        }
                    }
                }
                sub_pos = sub.end;
            }

            if let Some(id) = exif_item_id {
                if let Some(&(offset, length)) = item_locations.get(&id) {
                    if length >= 10
                        && length <= 4 * 1024 * 1024
                        && offset + length <= file_len
                        && file.seek(SeekFrom::Start(offset)).is_ok()
                    {
                        let mut raw = vec![0u8; length as usize];
                        if file.read_exact(&mut raw).is_ok() {
                            // HEIC Exif item starts with 4-byte uint32 offset to TIFF header ("Exif\0\0" + TIFF)
                            let tiff_rel = u32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]) as usize;
                            let tiff_start = 4 + tiff_rel;
                            if tiff_start + 8 <= raw.len() {
                                return parse_exif_from_tiff_bytes(&raw[tiff_start..]);
                            }
                        }
                    }
                }
            }
        }
        pos = hdr.end;
    }

    (None, "UnknownDevice".to_string(), None)
}

fn parse_iinf_for_exif_id(body: &[u8]) -> Option<u32> {
    if body.len() < 6 {
        return None;
    }
    let version = body[0];
    let (entry_count, mut pos) = if version == 0 {
        (u16::from_be_bytes([body[4], body[5]]) as usize, 6usize)
    } else {
        if body.len() < 8 {
            return None;
        }
        (
            u32::from_be_bytes([body[4], body[5], body[6], body[7]]) as usize,
            8usize,
        )
    };

    for _ in 0..entry_count {
        if pos + 8 > body.len() {
            break;
        }
        let sz = u32::from_be_bytes([body[pos], body[pos + 1], body[pos + 2], body[pos + 3]]) as usize;
        if sz < 8 || pos + sz > body.len() {
            break;
        }
        let kind = &body[pos + 4..pos + 8];
        if kind == b"infe" && sz >= 20 {
            let infe_ver = body[pos + 8];
            if infe_ver == 2 {
                let item_id = u16::from_be_bytes([body[pos + 12], body[pos + 13]]) as u32;
                let item_type = &body[pos + 16..pos + 20];
                if item_type == b"Exif" {
                    return Some(item_id);
                }
            } else if infe_ver >= 3 && sz >= 22 {
                let item_id = u32::from_be_bytes([
                    body[pos + 12],
                    body[pos + 13],
                    body[pos + 14],
                    body[pos + 15],
                ]);
                let item_type = &body[pos + 18..pos + 22];
                if item_type == b"Exif" {
                    return Some(item_id);
                }
            }
        }
        pos += sz;
    }
    None
}

fn parse_iloc(body: &[u8], out: &mut HashMap<u32, (u64, u64)>) {
    if body.len() < 8 {
        return;
    }
    let version = body[0];
    let offset_size = (body[4] >> 4) as usize;
    let length_size = (body[4] & 0x0F) as usize;
    let base_offset_size = (body[5] >> 4) as usize;
    let index_size = if version == 1 || version == 2 {
        (body[5] & 0x0F) as usize
    } else {
        0
    };

    let (item_count, mut pos) = if version < 2 {
        (u16::from_be_bytes([body[6], body[7]]) as usize, 8usize)
    } else {
        if body.len() < 10 {
            return;
        }
        (
            u32::from_be_bytes([body[6], body[7], body[8], body[9]]) as usize,
            10usize,
        )
    };

    for _ in 0..item_count {
        let item_id = if version < 2 {
            if pos + 2 > body.len() {
                break;
            }
            let id = u16::from_be_bytes([body[pos], body[pos + 1]]) as u32;
            pos += 2;
            id
        } else {
            if pos + 4 > body.len() {
                break;
            }
            let id = u32::from_be_bytes([body[pos], body[pos + 1], body[pos + 2], body[pos + 3]]);
            pos += 4;
            id
        };

        let mut construction_method = 0u8;
        if version == 1 || version == 2 {
            if pos + 2 > body.len() {
                break;
            }
            construction_method = body[pos + 1] & 0x0F;
            pos += 2;
        }

        // data_reference_index (2 bytes)
        if pos + 2 > body.len() {
            break;
        }
        pos += 2;

        if pos + base_offset_size > body.len() {
            break;
        }
        let base_offset = read_be_uint(&body[pos..pos + base_offset_size]);
        pos += base_offset_size;

        if pos + 2 > body.len() {
            break;
        }
        let extent_count = u16::from_be_bytes([body[pos], body[pos + 1]]) as usize;
        pos += 2;

        for ext_idx in 0..extent_count {
            if pos + index_size + offset_size + length_size > body.len() {
                return;
            }
            pos += index_size;
            let ext_offset = read_be_uint(&body[pos..pos + offset_size]);
            pos += offset_size;
            let ext_length = read_be_uint(&body[pos..pos + length_size]);
            pos += length_size;

            if ext_idx == 0 && construction_method == 0 {
                out.insert(item_id, (base_offset + ext_offset, ext_length));
            }
        }
    }
}

/// Extract Apple QuickTime creation date + device Make/Model + ISO-6709 GPS from `.MOV`/`.MP4` by seeking past `mdat`.
pub fn extract_video_metadata_native(
    path: &Path,
) -> (Option<DateTime<Local>>, String, Option<(f64, f64)>) {
    let Ok(mut file) = File::open(path) else {
        return (None, "UnknownDevice".to_string(), None);
    };
    let Ok(file_len) = file.seek(SeekFrom::End(0)) else {
        return (None, "UnknownDevice".to_string(), None);
    };
    if file.seek(SeekFrom::Start(0)).is_err() {
        return (None, "UnknownDevice".to_string(), None);
    }

    let mut mvhd_time: Option<DateTime<Local>> = None;
    let mut qt_tags: HashMap<String, String> = HashMap::new();

    let mut pos = 0u64;
    while pos < file_len {
        if file.seek(SeekFrom::Start(pos)).is_err() {
            break;
        }
        let Some(hdr) = read_box_header(&mut file, file_len) else {
            break;
        };
        if &hdr.kind == b"moov" {
            parse_moov(&mut file, hdr.data_start, hdr.end, &mut mvhd_time, &mut qt_tags);
            break;
        }
        pos = hdr.end;
    }

    let tag_time = [
        "com.apple.quicktime.creationdate",
        "creation_time",
        "date",
    ]
    .iter()
    .find_map(|k| qt_tags.get(*k).and_then(|v| parse_datetime_string(v)));

    let make = qt_tags
        .get("com.apple.quicktime.make")
        .map(String::as_str)
        .unwrap_or("");
    let model = qt_tags
        .get("com.apple.quicktime.model")
        .map(String::as_str)
        .unwrap_or("");

    let gps = [
        "com.apple.quicktime.location.iso6709",
        "location",
    ]
    .iter()
    .find_map(|k| qt_tags.get(*k).and_then(|v| crate::geo::parse_iso6709(v)));

    (tag_time.or(mvhd_time), sanitize_device(make, model), gps)
}

fn parse_moov<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    end: u64,
    mvhd_time: &mut Option<DateTime<Local>>,
    qt_tags: &mut HashMap<String, String>,
) {
    let mut pos = start;
    while pos < end {
        if reader.seek(SeekFrom::Start(pos)).is_err() {
            break;
        }
        let Some(hdr) = read_box_header(reader, end) else {
            break;
        };
        match &hdr.kind {
            b"mvhd" => {
                let len = (hdr.end - hdr.data_start) as usize;
                if len >= 16 && len <= 1024 {
                    let mut buf = vec![0u8; len];
                    if reader.read_exact(&mut buf).is_ok() {
                        let qt_secs: Option<i64> = if buf[0] == 0 {
                            Some(u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]) as i64)
                        } else if buf[0] == 1 && buf.len() >= 20 {
                            Some(u64::from_be_bytes([
                                buf[4], buf[5], buf[6], buf[7], buf[8], buf[9], buf[10], buf[11],
                            ]) as i64)
                        } else {
                            None
                        };
                        if let Some(secs) = qt_secs {
                            if secs > QUICKTIME_EPOCH_OFFSET {
                                let unix_ts = secs - QUICKTIME_EPOCH_OFFSET;
                                if let Some(utc) = DateTime::<Utc>::from_timestamp(unix_ts, 0) {
                                    *mvhd_time = validate_local_dt(utc.with_timezone(&Local));
                                }
                            }
                        }
                    }
                }
            }
            b"meta" => {
                parse_qt_meta(reader, hdr.data_start, hdr.end, qt_tags);
            }
            b"udta" => {
                parse_udta(reader, hdr.data_start, hdr.end, qt_tags);
            }
            _ => {}
        }
        pos = hdr.end;
    }
}

fn parse_udta<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    end: u64,
    qt_tags: &mut HashMap<String, String>,
) {
    let mut pos = start;
    while pos < end {
        if reader.seek(SeekFrom::Start(pos)).is_err() {
            break;
        }
        let Some(hdr) = read_box_header(reader, end) else {
            break;
        };
        if &hdr.kind == b"meta" {
            parse_qt_meta(reader, hdr.data_start, hdr.end, qt_tags);
        } else if &hdr.kind == b"\xa9xyz" {
            let len = (hdr.end - hdr.data_start) as usize;
            if len >= 6 && len <= 256 {
                let mut buf = vec![0u8; len];
                if reader.read_exact(&mut buf).is_ok() {
                    // QuickTime udta string atom: 2-byte size + 2-byte lang + UTF-8 text
                    let text = String::from_utf8_lossy(&buf[4..]).trim().to_string();
                    if !text.is_empty() {
                        qt_tags.insert("location".to_string(), text);
                    }
                }
            }
        }
        pos = hdr.end;
    }
}

fn parse_qt_meta<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    end: u64,
    qt_tags: &mut HashMap<String, String>,
) {
    // QuickTime `meta` can be a raw container OR a FullBox (4-byte version/flags).
    // Detect by checking whether bytes [start+4..start+8] form a valid child atom (`hdlr`/`keys`/`ilst`).
    let mut child_start = start;
    if reader.seek(SeekFrom::Start(start)).is_ok() {
        let mut probe = [0u8; 8];
        if reader.read_exact(&mut probe).is_ok() {
            let tag = &probe[4..8];
            if tag != b"hdlr" && tag != b"keys" && tag != b"ilst" {
                child_start = start + 4;
            }
        }
    }

    let mut keys: Vec<String> = Vec::new();
    let mut ilst_range: Option<(u64, u64)> = None;

    let mut pos = child_start;
    while pos < end {
        if reader.seek(SeekFrom::Start(pos)).is_err() {
            break;
        }
        let Some(hdr) = read_box_header(reader, end) else {
            break;
        };
        if &hdr.kind == b"keys" {
            let len = (hdr.end - hdr.data_start) as usize;
            if len >= 8 && len <= 1024 * 1024 {
                let mut buf = vec![0u8; len];
                if reader.read_exact(&mut buf).is_ok() {
                    let count = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]) as usize;
                    let mut p = 8usize;
                    for _ in 0..count {
                        if p + 8 > buf.len() {
                            break;
                        }
                        let ksz = u32::from_be_bytes([buf[p], buf[p + 1], buf[p + 2], buf[p + 3]])
                            as usize;
                        if ksz < 8 || p + ksz > buf.len() {
                            break;
                        }
                        let key_str = String::from_utf8_lossy(&buf[p + 8..p + ksz])
                            .to_ascii_lowercase();
                        keys.push(key_str);
                        p += ksz;
                    }
                }
            }
        } else if &hdr.kind == b"ilst" {
            ilst_range = Some((hdr.data_start, hdr.end));
        }
        pos = hdr.end;
    }

    if let Some((ilst_start, ilst_end)) = ilst_range {
        let mut ipos = ilst_start;
        while ipos < ilst_end {
            if reader.seek(SeekFrom::Start(ipos)).is_err() {
                break;
            }
            let Some(item) = read_box_header(reader, ilst_end) else {
                break;
            };
            let idx_1based = u32::from_be_bytes(item.kind) as usize;
            let key_name = if idx_1based >= 1 && idx_1based <= keys.len() {
                Some(keys[idx_1based - 1].clone())
            } else if &item.kind == b"\xa9day" {
                Some("date".to_string())
            } else if &item.kind == b"\xa9mak" {
                Some("com.apple.quicktime.make".to_string())
            } else if &item.kind == b"\xa9mod" {
                Some("com.apple.quicktime.model".to_string())
            } else if &item.kind == b"\xa9xyz" {
                Some("location".to_string())
            } else {
                None
            };

            if let Some(kname) = key_name {
                let mut dpos = item.data_start;
                while dpos < item.end {
                    if reader.seek(SeekFrom::Start(dpos)).is_err() {
                        break;
                    }
                    let Some(data_box) = read_box_header(reader, item.end) else {
                        break;
                    };
                    if &data_box.kind == b"data" && data_box.end - data_box.data_start > 8 {
                        let vlen = (data_box.end - data_box.data_start) as usize;
                        if vlen <= 64 * 1024 {
                            let mut vbuf = vec![0u8; vlen];
                            if reader.read_exact(&mut vbuf).is_ok() {
                                let val = String::from_utf8_lossy(&vbuf[8..]).trim().to_string();
                                if !val.is_empty() {
                                    qt_tags.insert(kname.clone(), val);
                                }
                            }
                        }
                    }
                    dpos = data_box.end;
                }
            }
            ipos = item.end;
        }
    }
}

pub fn extract_media_metadata(path: &Path, fallback_time: Option<DateTime<Local>>) -> MediaMetadata {
    let ext = file_ext_lower(path);

    let (embedded_dt, device, gps, source) = if ext == "heic" || ext == "heif" {
        let (dt, dev, g) = extract_heic_exif(path);
        (dt, dev, g, "iso-bmff-exif")
    } else if is_photo_path(path) {
        let (dt, dev, g) = extract_standard_photo_exif(path);
        (dt, dev, g, "exif")
    } else if is_video_path(path) {
        let (dt, dev, g) = extract_video_metadata_native(path);
        (dt, dev, g, "quicktime-atom")
    } else {
        (None, "UnknownDevice".to_string(), None, "mtime")
    };

    if let Some(dt) = embedded_dt {
        return MediaMetadata {
            capture_time: dt,
            device,
            time_source: source.to_string(),
            gps,
        };
    }

    if let Some(fb) = fallback_time.and_then(validate_local_dt) {
        return MediaMetadata {
            capture_time: fb,
            device,
            time_source: "photos-db".to_string(),
            gps,
        };
    }

    let mtime_dt = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .map(DateTime::<Local>::from)
        .unwrap_or_else(|_| Local::now());

    MediaMetadata {
        capture_time: mtime_dt,
        device,
        time_source: "mtime".to_string(),
        gps,
    }
}

pub fn apply_capture_mtime(path: &Path, fallback_time: Option<DateTime<Local>>) -> MediaMetadata {
    let meta = extract_media_metadata(path, fallback_time);
    if meta.time_source != "mtime" {
        let secs = meta.capture_time.timestamp();
        if secs > 0 {
            if let Ok(file) = OpenOptions::new().write(true).open(path) {
                let sys_time = UNIX_EPOCH + Duration::from_secs(secs as u64);
                let _ = file.set_times(FileTimes::new().set_modified(sys_time));
            }
        }
    }
    meta
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    fn make_atom(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let total = (8 + payload.len()) as u32;
        let mut out = Vec::with_capacity(total as usize);
        out.extend_from_slice(&total.to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn parses_quicktime_creationdate_and_device_without_ffprobe() {
        // Build keys box: version+flags(4) + count(4) + 3 keys
        let mut keys_payload = vec![0u8; 4];
        keys_payload.extend_from_slice(&3u32.to_be_bytes());
        for k in [
            "com.apple.quicktime.creationdate",
            "com.apple.quicktime.make",
            "com.apple.quicktime.model",
        ] {
            let entry_len = (8 + k.len()) as u32;
            keys_payload.extend_from_slice(&entry_len.to_be_bytes());
            keys_payload.extend_from_slice(b"mdta");
            keys_payload.extend_from_slice(k.as_bytes());
        }
        let keys_box = make_atom(b"keys", &keys_payload);

        let mut ilst_payload = Vec::new();
        for (idx, val) in [
            (1u32, "2026-11-29T13:25:49+0800"),
            (2u32, "Apple"),
            (3u32, "iPhone 12"),
        ] {
            let mut data_payload = vec![0, 0, 0, 1, 0, 0, 0, 0]; // type=UTF8 + locale
            data_payload.extend_from_slice(val.as_bytes());
            let data_box = make_atom(b"data", &data_payload);
            ilst_payload.extend_from_slice(&make_atom(&idx.to_be_bytes(), &data_box));
        }
        let ilst_box = make_atom(b"ilst", &ilst_payload);

        let mut meta_payload = Vec::new();
        meta_payload.extend_from_slice(&keys_box);
        meta_payload.extend_from_slice(&ilst_box);
        let meta_box = make_atom(b"meta", &meta_payload);
        let moov_box = make_atom(b"moov", &meta_box);
        let ftyp_box = make_atom(b"ftyp", b"qt  \x00\x00\x00\x00qt  ");

        let mut tmp = NamedTempFile::with_suffix(".mov").unwrap();
        tmp.write_all(&ftyp_box).unwrap();
        tmp.write_all(&moov_box).unwrap();
        tmp.flush().unwrap();

        let meta = extract_media_metadata(tmp.path(), None);
        assert_eq!(meta.time_source, "quicktime-atom");
        assert_eq!(meta.device, "Apple_iPhone_12");
        assert_eq!(meta.capture_time.format("%Y-%m-%d").to_string(), "2026-11-29");
    }

    #[test]
    fn parses_heic_exif_without_libheif() {
        // Minimal valid big-endian TIFF EXIF with Make="Apple", Model="iPhone 12", DateTime="2025:10:06 15:54:58"
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"MM"); // Big endian
        tiff.extend_from_slice(&42u16.to_be_bytes());
        tiff.extend_from_slice(&8u32.to_be_bytes()); // IFD0 offset

        // IFD0: 3 entries (2 + 3*12 + 4 = 42 bytes -> data starts at offset 8 + 42 = 50)
        tiff.extend_from_slice(&3u16.to_be_bytes());
        let s_make = b"Apple\0";
        let s_model = b"iPhone 12\0";
        let s_dt = b"2025:10:06 15:54:58\0";
        let off_make = 50u32;
        let off_model = off_make + s_make.len() as u32;
        let off_dt = off_model + s_model.len() as u32;

        // Tag 0x010F Make (ASCII=2)
        tiff.extend_from_slice(&0x010Fu16.to_be_bytes());
        tiff.extend_from_slice(&2u16.to_be_bytes());
        tiff.extend_from_slice(&(s_make.len() as u32).to_be_bytes());
        tiff.extend_from_slice(&off_make.to_be_bytes());

        // Tag 0x0110 Model
        tiff.extend_from_slice(&0x0110u16.to_be_bytes());
        tiff.extend_from_slice(&2u16.to_be_bytes());
        tiff.extend_from_slice(&(s_model.len() as u32).to_be_bytes());
        tiff.extend_from_slice(&off_model.to_be_bytes());

        // Tag 0x0132 DateTime
        tiff.extend_from_slice(&0x0132u16.to_be_bytes());
        tiff.extend_from_slice(&2u16.to_be_bytes());
        tiff.extend_from_slice(&(s_dt.len() as u32).to_be_bytes());
        tiff.extend_from_slice(&off_dt.to_be_bytes());

        tiff.extend_from_slice(&0u32.to_be_bytes()); // next IFD
        tiff.extend_from_slice(s_make);
        tiff.extend_from_slice(s_model);
        tiff.extend_from_slice(s_dt);

        // Exif item payload: 4-byte offset=6 + "Exif\0\0" + tiff
        let mut exif_item = Vec::new();
        exif_item.extend_from_slice(&6u32.to_be_bytes());
        exif_item.extend_from_slice(b"Exif\0\0");
        exif_item.extend_from_slice(&tiff);

        // infe v2 entry for item_id=1, type="Exif"
        let mut infe_payload = vec![2, 0, 0, 0]; // version=2
        infe_payload.extend_from_slice(&1u16.to_be_bytes()); // item_id=1
        infe_payload.extend_from_slice(&0u16.to_be_bytes()); // protection
        infe_payload.extend_from_slice(b"Exif");
        let infe_box = make_atom(b"infe", &infe_payload);

        let mut iinf_payload = vec![0, 0, 0, 0];
        iinf_payload.extend_from_slice(&1u16.to_be_bytes());
        iinf_payload.extend_from_slice(&infe_box);
        let iinf_box = make_atom(b"iinf", &iinf_payload);

        // Compute exact mdat offset after ftyp + meta
        let ftyp_box = make_atom(b"ftyp", b"heic\x00\x00\x00\x00heic");
        // iloc v0: 4(ver/flags) + 2(sizes: offset=4,len=4,base=0) + 2(count=1) + 2(id) + 2(ref) + 2(ext_cnt) + 4(off) + 4(len) = 22 bytes + 8 header = 30
        let meta_len = 8 + 4 + iinf_box.len() + 30;
        let exif_file_offset = (ftyp_box.len() + meta_len + 8) as u32;

        let mut iloc_payload = vec![0, 0, 0, 0, 0x44, 0x00];
        iloc_payload.extend_from_slice(&1u16.to_be_bytes()); // item_count=1
        iloc_payload.extend_from_slice(&1u16.to_be_bytes()); // item_id=1
        iloc_payload.extend_from_slice(&0u16.to_be_bytes()); // data_ref
        iloc_payload.extend_from_slice(&1u16.to_be_bytes()); // extent_count=1
        iloc_payload.extend_from_slice(&exif_file_offset.to_be_bytes());
        iloc_payload.extend_from_slice(&(exif_item.len() as u32).to_be_bytes());
        let iloc_box = make_atom(b"iloc", &iloc_payload);

        let mut meta_payload = vec![0, 0, 0, 0];
        meta_payload.extend_from_slice(&iinf_box);
        meta_payload.extend_from_slice(&iloc_box);
        let meta_box = make_atom(b"meta", &meta_payload);
        let mdat_box = make_atom(b"mdat", &exif_item);

        let mut tmp = NamedTempFile::with_suffix(".heic").unwrap();
        tmp.write_all(&ftyp_box).unwrap();
        tmp.write_all(&meta_box).unwrap();
        tmp.write_all(&mdat_box).unwrap();
        tmp.flush().unwrap();

        let meta = extract_media_metadata(tmp.path(), None);
        assert_eq!(meta.time_source, "iso-bmff-exif");
        assert_eq!(meta.device, "Apple_iPhone_12");
        assert_eq!(meta.capture_time.format("%Y-%m-%d").to_string(), "2025-10-06");
    }
}
