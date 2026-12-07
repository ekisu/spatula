use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

use serde_json::Value;
use ureq::ResponseExt;
use url::Url;

const TFT_LANDING_URL: &str = "https://teamfighttactics.leagueoflegends.com/en-us/";
const ALLOWED_PAGE_HOST: &str = "teamfighttactics.leagueoflegends.com";
const ALLOWED_ASSET_HOST: &str = "cmsassets.rgpub.io";
const MAX_PAGE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_ARTWORK_BYTES: u64 = 8 * 1024 * 1024;

const FALLBACK_ARTWORK_BYTES: &[u8] = include_bytes!("../assets/runeterra-fallback.jpg");

#[derive(Clone, Debug)]
pub struct DecodedArtwork {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ArtworkError {
    Network,
    UntrustedUrl,
    Parse,
    Decode,
    Filesystem,
}

pub fn decode_fallback() -> DecodedArtwork {
    decode_image_bytes(FALLBACK_ARTWORK_BYTES).expect("embedded fallback artwork must decode")
}

pub fn load_cached_or_fallback(cache_path: &Path) -> DecodedArtwork {
    load_cached(cache_path).unwrap_or_else(decode_fallback)
}

pub fn load_cached(cache_path: &Path) -> Option<DecodedArtwork> {
    let metadata = fs::symlink_metadata(cache_path).ok()?;
    if metadata.file_type().is_symlink()
        || !metadata.is_file()
        || metadata.len() > MAX_ARTWORK_BYTES
    {
        return None;
    }
    let file = File::open(cache_path).ok()?;
    let mut bytes = Vec::with_capacity(metadata.len().min(MAX_ARTWORK_BYTES) as usize);
    file.take(MAX_ARTWORK_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_ARTWORK_BYTES {
        return None;
    }
    decode_image_bytes(&bytes).ok()
}

/// Fetches the current official seasonal hero banner and caches it atomically.
/// Returns `Ok(None)` when the remote image bytes match the existing cached file.
pub fn fetch_and_cache_seasonal_artwork(
    cache_path: &Path,
) -> Result<Option<DecodedArtwork>, ArtworkError> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .https_only(true)
        .max_redirects(4)
        .timeout_global(Some(Duration::from_secs(25)))
        .timeout_connect(Some(Duration::from_secs(6)))
        .timeout_recv_response(Some(Duration::from_secs(12)))
        .timeout_recv_body(Some(Duration::from_secs(15)))
        .build()
        .into();

    let mut page_response = agent
        .get(TFT_LANDING_URL)
        .header("User-Agent", "spatula-launcher")
        .call()
        .map_err(|_| ArtworkError::Network)?;
    validate_allowed_https(
        page_response.get_uri().to_string().as_str(),
        ALLOWED_PAGE_HOST,
    )?;
    let html_bytes = page_response
        .body_mut()
        .with_config()
        .limit(MAX_PAGE_BYTES)
        .read_to_vec()
        .map_err(|_| ArtworkError::Network)?;
    let html = std::str::from_utf8(&html_bytes).map_err(|_| ArtworkError::Parse)?;
    let artwork_url = extract_seasonal_artwork_url(html).ok_or(ArtworkError::Parse)?;
    validate_allowed_https(&artwork_url, ALLOWED_ASSET_HOST)?;

    let mut image_response = agent
        .get(&artwork_url)
        .header("User-Agent", "spatula-launcher")
        .call()
        .map_err(|_| ArtworkError::Network)?;
    validate_allowed_https(
        image_response.get_uri().to_string().as_str(),
        ALLOWED_ASSET_HOST,
    )?;
    let image_bytes = image_response
        .body_mut()
        .with_config()
        .limit(MAX_ARTWORK_BYTES)
        .read_to_vec()
        .map_err(|_| ArtworkError::Network)?;
    if fs::read(cache_path)
        .ok()
        .is_some_and(|existing| existing == image_bytes)
    {
        return Ok(None);
    }
    let decoded = decode_image_bytes(&image_bytes)?;
    let _ = write_cache_atomically(cache_path, &image_bytes);
    Ok(Some(decoded))
}

fn decode_image_bytes(bytes: &[u8]) -> Result<DecodedArtwork, ArtworkError> {
    let image = image::load_from_memory(bytes).map_err(|_| ArtworkError::Decode)?;
    let rgba = image.to_rgba8();
    let (width, height) = rgba.dimensions();
    if width == 0 || height == 0 {
        return Err(ArtworkError::Decode);
    }
    Ok(DecodedArtwork {
        width,
        height,
        rgba: rgba.into_raw(),
    })
}

fn write_cache_atomically(cache_path: &Path, bytes: &[u8]) -> Result<(), ArtworkError> {
    let parent = cache_path.parent().ok_or(ArtworkError::Filesystem)?;
    fs::create_dir_all(parent).map_err(|_| ArtworkError::Filesystem)?;
    let tmp = parent.join(format!(".seasonal-banner-{}.tmp", std::process::id()));
    let mut file = File::create(&tmp).map_err(|_| ArtworkError::Filesystem)?;
    if file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
        .is_err()
    {
        let _ = fs::remove_file(&tmp);
        return Err(ArtworkError::Filesystem);
    }
    drop(file);
    if fs::rename(&tmp, cache_path).is_err() {
        let _ = fs::remove_file(&tmp);
        return Err(ArtworkError::Filesystem);
    }
    Ok(())
}

fn validate_allowed_https(raw: &str, expected_host: &str) -> Result<(), ArtworkError> {
    let url = Url::parse(raw).map_err(|_| ArtworkError::UntrustedUrl)?;
    if url.scheme() != "https"
        || url.host_str() != Some(expected_host)
        || !url.username().is_empty()
        || url.password().is_some()
        || !matches!(url.port(), None | Some(443))
    {
        return Err(ArtworkError::UntrustedUrl);
    }
    Ok(())
}

/// Extracts the current TFT seasonal hero image URL (`cmsassets.rgpub.io`) from
/// the `__NEXT_DATA__` payload embedded in the official Riot TFT landing page.
pub(crate) fn extract_seasonal_artwork_url(html: &str) -> Option<String> {
    const MARKER: &str = r#"<script id="__NEXT_DATA__" type="application/json">"#;
    let start = html.find(MARKER)? + MARKER.len();
    let rest = &html[start..];
    let end = rest.find("</script>")?;
    let json: Value = serde_json::from_str(&rest[..end]).ok()?;

    let mut preferred = Vec::new();
    let mut fallback_candidates = Vec::new();
    collect_cms_artwork_urls(&json, &mut preferred, &mut fallback_candidates);

    preferred
        .into_iter()
        .chain(fallback_candidates)
        .find(|url| validate_allowed_https(url, ALLOWED_ASSET_HOST).is_ok())
}

fn collect_cms_artwork_urls(
    value: &Value,
    preferred: &mut Vec<String>,
    fallback: &mut Vec<String>,
) {
    match value {
        Value::Object(map) => {
            // Prefer hero / backdrop / game-update widescreen banners.
            if let Some(category) = map
                .get("category")
                .and_then(Value::as_object)
                .and_then(|c| c.get("title"))
                .and_then(Value::as_str)
                && category.eq_ignore_ascii_case("Game Updates")
                && let Some(url) = find_media_url(map)
                && is_widescreen_banner(&url)
            {
                preferred.push(url);
            }
            if let Some(backdrop) = map.get("backdrop").and_then(Value::as_object)
                && let Some(url) = find_media_url(backdrop)
                && is_widescreen_banner(&url)
            {
                preferred.push(url);
            }
            if let Some(url) = map.get("url").and_then(Value::as_str)
                && is_widescreen_banner(url)
            {
                fallback.push(url.to_owned());
            }
            for child in map.values() {
                collect_cms_artwork_urls(child, preferred, fallback);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_cms_artwork_urls(item, preferred, fallback);
            }
        }
        _ => {}
    }
}

fn find_media_url(map: &serde_json::Map<String, Value>) -> Option<String> {
    for key in ["media", "background", "image"] {
        if let Some(url) = map
            .get(key)
            .and_then(Value::as_object)
            .and_then(|inner| inner.get("url"))
            .and_then(Value::as_str)
        {
            return Some(url.to_owned());
        }
    }
    None
}

fn is_widescreen_banner(url: &str) -> bool {
    if validate_allowed_https(url, ALLOWED_ASSET_HOST).is_err() {
        return false;
    }
    let lower = url.to_ascii_lowercase();
    let is_raster = lower.contains(".jpg") || lower.contains(".jpeg") || lower.contains(".png");
    let is_hd =
        lower.contains("1920x1080") || lower.contains("2560x1440") || lower.contains("3840x2160");
    is_raster && is_hd
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_runeterra_fallback_decodes() {
        let art = decode_fallback();
        assert!(art.width >= 1280);
        assert!(art.height >= 720);
        assert_eq!(art.rgba.len(), (art.width * art.height * 4) as usize);
    }

    #[test]
    fn host_allowlist_rejects_untrusted_or_downgraded_urls() {
        assert!(
            validate_allowed_https(
                "https://cmsassets.rgpub.io/sanity/images/dsfx7636/news_live/banner-1920x1080.jpg",
                ALLOWED_ASSET_HOST
            )
            .is_ok()
        );
        assert!(
            validate_allowed_https(
                "http://cmsassets.rgpub.io/sanity/images/banner-1920x1080.jpg",
                ALLOWED_ASSET_HOST
            )
            .is_err()
        );
        assert!(
            validate_allowed_https(
                "https://evil.example/banner-1920x1080.jpg",
                ALLOWED_ASSET_HOST
            )
            .is_err()
        );
    }

    #[test]
    fn next_data_extractor_prefers_official_game_updates_banner() {
        let html = r#"<html><head></head><body><script id="__NEXT_DATA__" type="application/json">{"props":{"pageProps":{"page":{"blades":[{"items":[{"category":{"title":"Game Updates"},"media":{"url":"https://cmsassets.rgpub.io/sanity/images/dsfx7636/news_live/set19-1920x1080.jpg?accountingTag=TFT"}}]}]}}}}</script></body></html>"#;
        assert_eq!(
            extract_seasonal_artwork_url(html).as_deref(),
            Some(
                "https://cmsassets.rgpub.io/sanity/images/dsfx7636/news_live/set19-1920x1080.jpg?accountingTag=TFT"
            )
        );
    }
}
