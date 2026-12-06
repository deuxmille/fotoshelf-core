//! 100% Offline, zero-network Global GeoPack v2 reverse geocoder.
//!
//! Powered by polygon-bounded Natural Earth boundaries + GeoNames cities + Unicode CLDR
//! bundled inside a compact (~3 MB) hot-updatable `.shgp` binary pack.

use crate::geopack::active_pack;

/// Parses Apple QuickTime / Android ISO-6709 coordinates like `+31.2304+121.4737+012.345/`
/// or `-33.8688+151.2093/` into `(latitude, longitude)`.
pub fn parse_iso6709(raw: &str) -> Option<(f64, f64)> {
    let s = raw.trim().trim_end_matches('/').trim_matches('\0');
    if s.len() < 4 {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes[0] != b'+' && bytes[0] != b'-' {
        return None;
    }
    let mut split_points: Vec<usize> = Vec::new();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'+' || b == b'-' {
            split_points.push(i);
        }
    }
    if split_points.len() < 2 {
        return None;
    }
    let lat_str = &s[split_points[0]..split_points[1]];
    let lon_end = if split_points.len() >= 3 {
        split_points[2]
    } else {
        s.len()
    };
    let lon_str = &s[split_points[1]..lon_end];
    let lat: f64 = lat_str.parse().ok()?;
    let lon: f64 = lon_str.parse().ok()?;
    validate_coords(lat, lon)
}

pub fn validate_coords(lat: f64, lon: f64) -> Option<(f64, f64)> {
    if !lat.is_finite() || !lon.is_finite() {
        return None;
    }
    if lat.abs() > 90.0 || lon.abs() > 180.0 {
        return None;
    }
    // Apple Photos sentinel for "no GPS" is -180.0; Null Island (0, 0) is also bogus metadata.
    if lat <= -179.0 || lon <= -179.0 || (lat.abs() < 1e-6 && lon.abs() < 1e-6) {
        return None;
    }
    Some((lat, lon))
}

pub fn sanitize_folder_segment(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| match c {
            '\\' | '/' | '*' | '?' | ':' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            _ => c,
        })
        .collect();
    cleaned.trim_matches(['_', '.', ' ']).to_string()
}

fn format_folder_piece(raw: &str, is_cjk: bool) -> String {
    let trimmed = raw.trim();
    if is_cjk {
        sanitize_folder_segment(trimmed)
    } else {
        sanitize_folder_segment(&trimmed.replace(' ', "_"))
    }
}

/// Resolves `(lat, lon)` into a clean folder name using any supported pack language
/// (`"en"`, `"zh"`, `"ja"`, `"ko"`, `"fr"`, `"de"`, `"es"`).
pub fn resolve_location_label_lang(lat: f64, lon: f64, lang: &str) -> Option<String> {
    let (vlat, vlon) = validate_coords(lat, lon)?;
    let resolved = active_pack().resolve(vlat, vlon, lang)?;
    let low = lang.trim().to_ascii_lowercase();
    let is_cjk = low.starts_with("zh") || low.starts_with("ja") || low.starts_with("ko");

    let country = format_folder_piece(&resolved.country, is_cjk);
    if country.is_empty() {
        return None;
    }
    let Some(raw_city) = resolved.city else {
        return Some(country);
    };
    let city = format_folder_piece(&raw_city, is_cjk);
    if city.is_empty() || city == country || country.ends_with(&city) {
        return Some(country);
    }
    Some(sanitize_folder_segment(&format!("{country}-{city}")))
}

/// Resolves `(lat, lon)` into a clean human-readable folder name such as `中国-上海` or `China-Shanghai`.
pub fn resolve_location_label(lat: f64, lon: f64, prefer_zh: bool) -> Option<String> {
    resolve_location_label_lang(lat, lon, if prefer_zh { "zh" } else { "en" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_iso6709_coordinates() {
        let (lat, lon) = parse_iso6709("+31.2304+121.4737+012.345/").unwrap();
        assert!((lat - 31.2304).abs() < 1e-4);
        assert!((lon - 121.4737).abs() < 1e-4);

        let (lat2, lon2) = parse_iso6709("-33.8688+151.2093/").unwrap();
        assert!((lat2 + 33.8688).abs() < 1e-4);
        assert!((lon2 - 151.2093).abs() < 1e-4);

        assert!(parse_iso6709("invalid").is_none());
    }

    #[test]
    fn offline_geocoder_resolves_chinese_prefectures_and_sar_accurately() {
        assert_eq!(resolve_location_label(37.53242, 121.36799, true).unwrap(), "中国-烟台");
        assert_eq!(resolve_location_label(37.53242, 121.36799, false).unwrap(), "China-Yantai");

        assert_eq!(resolve_location_label(36.19632, 117.12456, true).unwrap(), "中国-泰安");
        assert_eq!(resolve_location_label(36.19632, 117.12456, false).unwrap(), "China-Taian");

        assert_eq!(resolve_location_label(30.55103, 114.11616, true).unwrap(), "中国-武汉");
        assert_eq!(resolve_location_label(30.55103, 114.11616, false).unwrap(), "China-Wuhan");

        assert_eq!(resolve_location_label(33.71061, 119.13063, true).unwrap(), "中国-淮安");
        assert_eq!(resolve_location_label(33.71061, 119.13063, false).unwrap(), "China-Huaian");

        assert_eq!(resolve_location_label(37.93893, 106.42966, true).unwrap(), "中国-吴忠");
        assert_eq!(resolve_location_label(37.93893, 106.42966, false).unwrap(), "China-Wuzhong");

        assert_eq!(resolve_location_label(34.25833, 108.92861, true).unwrap(), "中国-西安");
        assert_eq!(resolve_location_label(34.25833, 108.92861, false).unwrap(), "China-Xian");

        assert_eq!(resolve_location_label(24.92056, 112.28844, true).unwrap(), "中国-清远");
        assert_eq!(resolve_location_label(32.04220, 112.14479, true).unwrap(), "中国-襄阳");

        assert_eq!(resolve_location_label(31.2304, 121.4737, true).unwrap(), "中国-上海");
        assert_eq!(resolve_location_label(31.2304, 121.4737, false).unwrap(), "China-Shanghai");
        assert_eq!(resolve_location_label(39.9042, 116.4074, true).unwrap(), "中国-北京");

        assert_eq!(resolve_location_label(22.37066, 114.10479, true).unwrap(), "中国香港");
        assert_eq!(resolve_location_label(22.20056, 113.54611, true).unwrap(), "中国澳门");
        assert_eq!(resolve_location_label(25.04776, 121.53185, true).unwrap(), "中国台湾-台北");
    }

    #[test]
    fn offline_geocoder_resolves_global_cities_multilingually_and_guards_ocean() {
        // Tokyo metro wards collapse to Tokyo; neighboring Yokohama stays Yokohama
        assert_eq!(resolve_location_label(35.6589, 139.7066, true).unwrap(), "日本-东京");
        assert_eq!(resolve_location_label(35.6581, 139.7515, false).unwrap(), "Japan-Tokyo");
        assert_eq!(resolve_location_label_lang(35.6589, 139.7066, "ja").unwrap(), "日本-東京");
        assert_eq!(resolve_location_label(35.4437, 139.6380, true).unwrap(), "日本-横滨");

        // NYC boroughs collapse to New York
        assert_eq!(resolve_location_label(40.7834, -73.9662, true).unwrap(), "美国-纽约");
        assert_eq!(resolve_location_label(40.6501, -73.9496, false).unwrap(), "USA-New_York");

        // Paris, London, Seoul, Zurich, Sydney, Singapore, Oslo
        assert_eq!(resolve_location_label(48.8412, 2.3003, true).unwrap(), "法国-巴黎");
        assert_eq!(resolve_location_label(48.8412, 2.3003, false).unwrap(), "France-Paris");
        assert_eq!(resolve_location_label(51.5014, -0.1419, true).unwrap(), "英国-伦敦");
        assert_eq!(resolve_location_label(37.4979, 127.0276, true).unwrap(), "韩国-首尔");
        assert_eq!(resolve_location_label(47.3769, 8.5417, true).unwrap(), "瑞士-苏黎世");
        assert_eq!(resolve_location_label(-33.8688, 151.2093, true).unwrap(), "澳大利亚-悉尼");
        assert_eq!(resolve_location_label(1.3521, 103.8198, true).unwrap(), "新加坡");
        assert_eq!(resolve_location_label(1.3521, 103.8198, false).unwrap(), "Singapore");
        assert_eq!(resolve_location_label(59.9139, 10.7522, true).unwrap(), "挪威-奥斯陆");
        assert_eq!(resolve_location_label(59.9139, 10.7522, false).unwrap(), "Norway-Oslo");

        // Sentinel & open mid-ocean must return None
        assert!(resolve_location_label(-180.0, -180.0, true).is_none());
        assert!(resolve_location_label(0.0, 0.0, true).is_none());
        assert!(resolve_location_label(0.0, -140.0, true).is_none());
    }
}
