use crate::utils::get_cache_dir;
use log::{debug, info, warn};
use std::collections::HashMap;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use tokio::sync::Mutex;

const SHARING_ASSETS_XML_URL: &str = "https://mesu.apple.com/assets/com_apple_MobileAsset_SharingDeviceAssets/com_apple_MobileAsset_SharingDeviceAssets.xml";
const USER_AGENT: &str = "MobileAsset/1.0";

static DOWNLOAD_LOCKS: OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = OnceLock::new();

async fn lock_for_product(product_type: &str) -> Arc<Mutex<()>> {
    let map_mutex = DOWNLOAD_LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = map_mutex.lock().await;
    Arc::clone(
        map.entry(product_type.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(()))),
    )
}

/// Maps an AirPods hardware model number (e.g. `"A3055"`) to its Apple
/// `com.apple.MobileAsset.SharingDeviceAssets` `ProductType` identifier.
pub fn product_type_for_model(model_number: &str) -> Option<&'static str> {
    let normalized = model_number.trim().to_ascii_uppercase();
    match normalized.as_str() {
        // AirPods (1st gen)
        "A1523" | "A1722" | "A1602" => Some("AirPods1,1-v2"),
        // AirPods (2nd gen)
        "A2032" | "A2031" | "A1938" => Some("AirPods1,2-v2"),
        // AirPods (3rd gen)
        "A2565" | "A2564" | "A2566" | "A2897" => Some("AirPods1,3-v2"),
        // AirPods 4 (standard)
        "A3053" | "A3050" | "A3054" | "A3058" => Some("AirPods1,4-v2"),
        // AirPods 4 with Active Noise Cancellation
        "A3055" | "A3056" | "A3057" | "A3059" => Some("AirPods1,5-v2"),
        // AirPods 5
        "A3531" | "A3532" | "A3533" | "A3530" => Some("AirPods3,7-v2"),
        // AirPods 5 with Wireless Charging Case
        "A3439" | "A3440" | "A3441" | "A3529" => Some("AirPods3,8-v2"),
        // AirPods Pro (1st gen)
        "A2084" | "A2083" | "A2190" => Some("AirPodsPro1,1-v2"),
        // AirPods Pro (2nd gen — Lightning & USB-C)
        "A2931" | "A2699" | "A2698" | "A3047" | "A3048" | "A3049" | "A2700" | "A2968" => {
            Some("AirPodsPro1,2-v2")
        }
        // AirPods Pro 3
        "A3063" | "A3064" | "A3065" | "A3122" => Some("AirPodsPro1,3-v2"),
        // AirPods Max (Lightning)
        "A2096" => Some("AirPodsMax1,1-v2"),
        // AirPods Max (USB-C)
        "A3184" => Some("AirPodsMax1,2-v2"),
        _ => None,
    }
}

fn cache_dir_for_product(product_type: &str) -> PathBuf {
    let safe_dir = product_type.replace(',', "_");
    get_cache_dir().join("videos").join(safe_dir)
}

fn is_non_empty_file(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|m| m.is_file() && m.len() > 0)
        .unwrap_or(false)
}

/// Returns the already-cached animation path if present on disk (preferring the
/// transparent animated `.webp`, falling back to `.mov`).
pub fn cached_video_path_for_model(model_number: &str) -> Option<PathBuf> {
    let product_type = product_type_for_model(model_number)?;
    cached_video_path(product_type)
}

fn cached_video_path(product_type: &str) -> Option<PathBuf> {
    let dir = cache_dir_for_product(product_type);
    let webp = dir.join("loop.webp");
    if is_non_empty_file(&webp) {
        return Some(webp);
    }
    let mov = dir.join("loop.mov");
    if is_non_empty_file(&mov) {
        return Some(mov);
    }
    None
}

/// Returns the already-cached `(left, right)` Apple photorealistic bud PNG paths
/// if both are present on disk.
pub fn cached_bud_icon_paths_for_model(model_number: &str) -> Option<(PathBuf, PathBuf)> {
    let product_type = product_type_for_model(model_number)?;
    cached_bud_icon_paths(product_type)
}

fn cached_bud_icon_paths(product_type: &str) -> Option<(PathBuf, PathBuf)> {
    let dir = cache_dir_for_product(product_type);
    let left = dir.join("bud_left.png");
    let right = dir.join("bud_right.png");
    if is_non_empty_file(&left) && is_non_empty_file(&right) {
        Some((left, right))
    } else {
        None
    }
}

fn find_asset_url_in_plist(xml_bytes: &[u8], product_type: &str) -> Option<String> {
    let value = plist::Value::from_reader_xml(Cursor::new(xml_bytes)).ok()?;
    let assets = value.as_dictionary()?.get("Assets")?.as_array()?;

    let mut fallback_url = None;
    for entry in assets {
        let Some(dict) = entry.as_dictionary() else {
            continue;
        };
        let Some(pt) = dict.get("ProductType").and_then(|v| v.as_string()) else {
            continue;
        };
        if pt != product_type {
            continue;
        }
        let Some(base_url) = dict.get("__BaseURL").and_then(|v| v.as_string()) else {
            continue;
        };
        let Some(rel_path) = dict.get("__RelativePath").and_then(|v| v.as_string()) else {
            continue;
        };
        let full_url = format!("{}{}", base_url, rel_path);

        // Prefer default White ("0") or Silver ("16"/"19" for AirPods Max).
        let cl = dict.get("CL").and_then(|v| v.as_string()).unwrap_or("");
        if matches!(cl, "0" | "16" | "19") {
            return Some(full_url);
        }
        if fallback_url.is_none() {
            fallback_url = Some(full_url);
        }
    }

    fallback_url
}

fn select_video_entry<'a>(names: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let names: Vec<&'a str> = names.into_iter().collect();
    for suffix in [
        "/ProxCard_loop-charged.mov",
        "/ProxCard_loop.mov",
        "/ProxCard_connect-loop.mov",
    ] {
        if let Some(&found) = names.iter().find(|n| n.ends_with(suffix)) {
            return Some(found);
        }
    }
    None
}

fn select_bud_entry<'a>(names: impl IntoIterator<Item = &'a str>, side: char) -> Option<&'a str> {
    let names: Vec<&'a str> = names.into_iter().collect();
    let candidates = [
        format!("/ProxCard_{side}@3x.png"),
        format!("/ProxCard_{side}@2x.png"),
        format!("/ProxCard_{side}.png"),
    ];
    for suffix in &candidates {
        if let Some(&found) = names.iter().find(|n| n.ends_with(suffix.as_str())) {
            return Some(found);
        }
    }
    None
}

struct ExtractedAssets {
    mov_bytes: Option<Vec<u8>>,
    left_png: Option<Vec<u8>>,
    right_png: Option<Vec<u8>>,
}

fn read_zip_entry(
    archive: &mut zip::ZipArchive<Cursor<&[u8]>>,
    name: &str,
) -> Result<Vec<u8>, String> {
    let mut file = archive
        .by_name(name)
        .map_err(|e| format!("failed to open {name} in zip: {e}"))?;
    let mut buf = Vec::with_capacity(file.size() as usize);
    file.read_to_end(&mut buf)
        .map_err(|e| format!("failed to read {name} from zip: {e}"))?;
    Ok(buf)
}

fn extract_assets_from_zip(zip_bytes: &[u8], want_video: bool) -> Result<ExtractedAssets, String> {
    let mut archive =
        zip::ZipArchive::new(Cursor::new(zip_bytes)).map_err(|e| format!("invalid zip: {e}"))?;

    let entry_names: Vec<String> = (0..archive.len())
        .filter_map(|i| archive.by_index(i).ok().map(|f| f.name().to_string()))
        .collect();

    let mov_bytes = if want_video {
        let target = select_video_entry(entry_names.iter().map(String::as_str))
            .ok_or_else(|| "no ProxCard loop .mov found in asset zip".to_string())?
            .to_string();
        Some(read_zip_entry(&mut archive, &target)?)
    } else {
        None
    };

    let left_png = select_bud_entry(entry_names.iter().map(String::as_str), 'L')
        .map(str::to_string)
        .and_then(|name| read_zip_entry(&mut archive, &name).ok());
    let right_png = select_bud_entry(entry_names.iter().map(String::as_str), 'R')
        .map(str::to_string)
        .and_then(|name| read_zip_entry(&mut archive, &name).ok());

    Ok(ExtractedAssets {
        mov_bytes,
        left_png,
        right_png,
    })
}

async fn download_asset_zip(product_type: &str) -> Result<Vec<u8>, String> {
    let client = reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .build()
        .map_err(|e| format!("failed to build HTTP client: {e}"))?;

    let xml_bytes = client
        .get(SHARING_ASSETS_XML_URL)
        .send()
        .await
        .map_err(|e| format!("failed to fetch Apple asset catalog: {e}"))?
        .error_for_status()
        .map_err(|e| format!("Apple asset catalog HTTP error: {e}"))?
        .bytes()
        .await
        .map_err(|e| format!("failed to read Apple asset catalog: {e}"))?;

    let zip_url = find_asset_url_in_plist(&xml_bytes, product_type)
        .ok_or_else(|| format!("asset {product_type} not found in Apple catalog"))?;

    debug!("Fetching AirPods asset zip from {}", zip_url);
    let zip_bytes = client
        .get(&zip_url)
        .send()
        .await
        .map_err(|e| format!("failed to download asset zip: {e}"))?
        .error_for_status()
        .map_err(|e| format!("asset zip HTTP error: {e}"))?
        .bytes()
        .await
        .map_err(|e| format!("failed to read asset zip: {e}"))?;

    Ok(zip_bytes.to_vec())
}

async fn write_bud_pngs(
    dir: &Path,
    left_png: Option<&[u8]>,
    right_png: Option<&[u8]>,
) -> Option<(PathBuf, PathBuf)> {
    let (Some(left_bytes), Some(right_bytes)) = (left_png, right_png) else {
        return None;
    };

    let left_tmp = dir.join("bud_left.png.tmp");
    let right_tmp = dir.join("bud_right.png.tmp");
    let left_final = dir.join("bud_left.png");
    let right_final = dir.join("bud_right.png");

    if let Err(e) = tokio::fs::write(&left_tmp, left_bytes).await {
        warn!("Failed to write temporary left bud PNG: {}", e);
        return None;
    }
    if let Err(e) = tokio::fs::write(&right_tmp, right_bytes).await {
        warn!("Failed to write temporary right bud PNG: {}", e);
        let _ = tokio::fs::remove_file(&left_tmp).await;
        return None;
    }
    if let Err(e) = tokio::fs::rename(&left_tmp, &left_final).await {
        warn!("Failed to commit cached left bud PNG: {}", e);
        let _ = tokio::fs::remove_file(&left_tmp).await;
        let _ = tokio::fs::remove_file(&right_tmp).await;
        return None;
    }
    if let Err(e) = tokio::fs::rename(&right_tmp, &right_final).await {
        warn!("Failed to commit cached right bud PNG: {}", e);
        let _ = tokio::fs::remove_file(&right_tmp).await;
        return None;
    }

    info!(
        "Cached AirPods bud PNG assets at {:?} and {:?}",
        left_final, right_final
    );
    Some((left_final, right_final))
}

async fn transcode_mov_to_alpha_webp(mov_path: &Path, webp_tmp_path: &Path) -> bool {
    let output = tokio::process::Command::new("ffmpeg")
        .args(["-y", "-loglevel", "error", "-i"])
        .arg(mov_path)
        .args([
            "-vf",
            "fps=30,scale=-2:420",
            "-c:v",
            "libwebp_anim",
            "-lossless",
            "0",
            "-quality",
            "82",
            "-loop",
            "0",
            "-an",
            "-f",
            "webp",
        ])
        .arg(webp_tmp_path)
        .output()
        .await;

    match output {
        Ok(out) if out.status.success() && is_non_empty_file(webp_tmp_path) => true,
        Ok(out) => {
            warn!(
                "ffmpeg transcode failed (status {:?}): {}",
                out.status.code(),
                String::from_utf8_lossy(&out.stderr).trim()
            );
            let _ = tokio::fs::remove_file(webp_tmp_path).await;
            false
        }
        Err(e) => {
            debug!("ffmpeg unavailable ({}), caching raw .mov", e);
            let _ = tokio::fs::remove_file(webp_tmp_path).await;
            false
        }
    }
}

/// Ensures the photorealistic Apple left/right bud PNG assets for `model_number`
/// are cached locally (`~/.cache/prettypods/videos/<ProductType>/bud_{left,right}.png`).
pub async fn ensure_airpods_bud_icons(model_number: &str) -> Result<(PathBuf, PathBuf), String> {
    let product_type = product_type_for_model(model_number)
        .ok_or_else(|| format!("unsupported AirPods model number: {}", model_number))?;

    if let Some(existing) = cached_bud_icon_paths(product_type) {
        return Ok(existing);
    }

    let product_lock = lock_for_product(product_type).await;
    let _guard = product_lock.lock().await;

    if let Some(existing) = cached_bud_icon_paths(product_type) {
        return Ok(existing);
    }

    info!(
        "Downloading AirPods bud PNG assets for {} ({})",
        model_number, product_type
    );

    let zip_bytes = download_asset_zip(product_type).await?;
    let extracted = tokio::task::spawn_blocking(move || extract_assets_from_zip(&zip_bytes, false))
        .await
        .map_err(|e| format!("zip extraction task failed: {e}"))??;

    let dir = cache_dir_for_product(product_type);
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| format!("failed to create cache dir: {e}"))?;

    write_bud_pngs(
        &dir,
        extracted.left_png.as_deref(),
        extracted.right_png.as_deref(),
    )
    .await
    .ok_or_else(|| format!("bud PNG assets not present in Apple archive for {product_type}"))
}

/// Ensures the AirPods proximity animation for `model_number` is downloaded
/// and stored in the local cache (`~/.cache/prettypods/videos/<ProductType>/`).
///
/// Apple distributes these videos as HEVC-with-alpha `.mov` files inside
/// `SharingDeviceAssets` archives. When `ffmpeg` is available we transcode once
/// into a transparent animated `.webp` decoded directly into GTK textures for
/// flicker-free, seamless playback without GStreamer overhead.
pub async fn ensure_airpods_video(model_number: &str) -> Result<PathBuf, String> {
    let product_type = product_type_for_model(model_number)
        .ok_or_else(|| format!("unsupported AirPods model number: {}", model_number))?;

    if let Some(existing) = cached_video_path(product_type) {
        return Ok(existing);
    }

    let product_lock = lock_for_product(product_type).await;
    let _guard = product_lock.lock().await;

    if let Some(existing) = cached_video_path(product_type) {
        return Ok(existing);
    }

    info!(
        "Downloading AirPods animation asset for {} ({})",
        model_number, product_type
    );

    let zip_bytes = download_asset_zip(product_type).await?;
    let extracted = tokio::task::spawn_blocking(move || extract_assets_from_zip(&zip_bytes, true))
        .await
        .map_err(|e| format!("zip extraction task failed: {e}"))??;

    let mov_bytes = extracted
        .mov_bytes
        .ok_or_else(|| "no ProxCard loop .mov found in asset zip".to_string())?;

    let dir = cache_dir_for_product(product_type);
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| format!("failed to create cache dir: {e}"))?;

    // Cache the photorealistic bud PNGs from the same archive while we have it.
    let _ = write_bud_pngs(
        &dir,
        extracted.left_png.as_deref(),
        extracted.right_png.as_deref(),
    )
    .await;

    let mov_tmp = dir.join("loop.mov.tmp");
    tokio::fs::write(&mov_tmp, &mov_bytes)
        .await
        .map_err(|e| format!("failed to write temporary .mov: {e}"))?;

    let webp_tmp = dir.join("loop.webp.tmp");
    let webp_final = dir.join("loop.webp");
    if transcode_mov_to_alpha_webp(&mov_tmp, &webp_tmp).await {
        let _ = tokio::fs::remove_file(&mov_tmp).await;
        let _ = tokio::fs::remove_file(dir.join("loop.webm")).await;
        tokio::fs::rename(&webp_tmp, &webp_final)
            .await
            .map_err(|e| format!("failed to commit cached .webp: {e}"))?;
        info!("Cached transparent AirPods animation at {:?}", webp_final);
        return Ok(webp_final);
    }

    // Fallback when ffmpeg isn't installed: cache the extracted .mov directly.
    let mov_final = dir.join("loop.mov");
    tokio::fs::rename(&mov_tmp, &mov_final)
        .await
        .map_err(|e| format!("failed to commit cached .mov: {e}"))?;
    info!("Cached AirPods animation (.mov) at {:?}", mov_final);
    Ok(mov_final)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_known_airpods_models() {
        assert_eq!(product_type_for_model("A3055"), Some("AirPods1,5-v2"));
        assert_eq!(product_type_for_model("a3056"), Some("AirPods1,5-v2"));
        assert_eq!(product_type_for_model("A3053"), Some("AirPods1,4-v2"));
        assert_eq!(product_type_for_model("A2931"), Some("AirPodsPro1,2-v2"));
        assert_eq!(product_type_for_model("A3063"), Some("AirPodsPro1,3-v2"));
        assert_eq!(product_type_for_model("A2096"), Some("AirPodsMax1,1-v2"));
        assert_eq!(product_type_for_model("UNKNOWN"), None);
    }

    #[test]
    fn selects_preferred_proxcard_mov() {
        let with_charged = [
            "AssetData/x/ProxCard_connect-loop.mov",
            "AssetData/x/ProxCard_loop-charging.mov",
            "AssetData/x/ProxCard_loop-charged.mov",
        ];
        assert_eq!(
            select_video_entry(with_charged),
            Some("AssetData/x/ProxCard_loop-charged.mov")
        );

        let legacy = [
            "AssetData/x/ProxCard_connect-loop.mov",
            "AssetData/x/ProxCard_loop.mov",
        ];
        assert_eq!(
            select_video_entry(legacy),
            Some("AssetData/x/ProxCard_loop.mov")
        );
    }

    #[test]
    fn selects_preferred_bud_png() {
        let entries = [
            "AssetData/x/ProxCard_L@2x.png",
            "AssetData/x/ProxCard_L@3x.png",
            "AssetData/x/ProxCard_R@2x.png",
        ];
        assert_eq!(
            select_bud_entry(entries, 'L'),
            Some("AssetData/x/ProxCard_L@3x.png")
        );
        assert_eq!(
            select_bud_entry(entries, 'R'),
            Some("AssetData/x/ProxCard_R@2x.png")
        );
    }

    #[test]
    fn parses_asset_url_from_plist_xml() {
        let xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Assets</key>
  <array>
    <dict>
      <key>ProductType</key><string>AirPods1,5-v2</string>
      <key>CL</key><string>0</string>
      <key>__BaseURL</key><string>https://example.com/base/</string>
      <key>__RelativePath</key><string>assets/airpods4anc.zip</string>
    </dict>
  </array>
</dict>
</plist>"#;
        assert_eq!(
            find_asset_url_in_plist(xml, "AirPods1,5-v2").as_deref(),
            Some("https://example.com/base/assets/airpods4anc.zip")
        );
        assert_eq!(find_asset_url_in_plist(xml, "AirPods9,9-v2"), None);
    }
}
