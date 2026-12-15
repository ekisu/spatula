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

    let landing_html = fetch_page_html(&agent, TFT_LANDING_URL)?;
    let set_page_art = extract_set_overview_url(&landing_html)
        .and_then(|page_url| fetch_page_html(&agent, &page_url).ok())
        .and_then(|page_html| extract_set_page_artwork_url(&page_html));
    let artwork_url = match set_page_art {
        Some(url) => url,
        None => extract_seasonal_artwork_url(&landing_html).ok_or(ArtworkError::Parse)?,
    };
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

fn fetch_page_html(agent: &ureq::Agent, url: &str) -> Result<String, ArtworkError> {
    let mut page_response = agent
        .get(url)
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
    String::from_utf8(html_bytes).map_err(|_| ArtworkError::Parse)
}

fn next_data_json(html: &str) -> Option<Value> {
    const MARKER: &str = r#"<script id="__NEXT_DATA__" type="application/json">"#;
    let start = html.find(MARKER)? + MARKER.len();
    let rest = &html[start..];
    let end = rest.find("</script>")?;
    serde_json::from_str(&rest[..end]).ok()
}

/// Resolves the landing page's current-set promo link to an allowlisted set page URL.
pub(crate) fn extract_set_overview_url(html: &str) -> Option<String> {
    let json = next_data_json(html)?;
    let raw = find_set_overview_link(&json)?;
    let resolved = Url::parse(TFT_LANDING_URL).ok()?.join(&raw).ok()?;
    if !resolved.path().contains("/set-overview/") {
        return None;
    }
    let url = resolved.to_string();
    validate_allowed_https(&url, ALLOWED_PAGE_HOST).ok()?;
    Some(url)
}

/// Extracts the official 16:9 set key art (`metaImage`) from the current set page.
pub(crate) fn extract_set_page_artwork_url(html: &str) -> Option<String> {
    let json = next_data_json(html)?;
    let url = json
        .pointer("/props/pageProps/page/metaImage/url")?
        .as_str()?;
    is_widescreen_banner(url).then(|| url.to_owned())
}

fn find_set_overview_link(value: &Value) -> Option<String> {
    match value {
        Value::Object(map) => {
            if is_set_overview_promo(map)
                && let Some(link) = set_overview_link(map)
            {
                return Some(link.to_owned());
            }
            map.values().find_map(find_set_overview_link)
        }
        Value::Array(items) => items.iter().find_map(find_set_overview_link),
        _ => None,
    }
}

/// Extracts the current TFT seasonal hero image URL (`cmsassets.rgpub.io`) from
/// the `__NEXT_DATA__` payload embedded in the official Riot TFT landing page.
pub(crate) fn extract_seasonal_artwork_url(html: &str) -> Option<String> {
    let json = next_data_json(html)?;

    let mut set_overview = Vec::new();
    let mut preferred = Vec::new();
    let mut fallback_candidates = Vec::new();
    collect_cms_artwork_urls(
        &json,
        &mut set_overview,
        &mut preferred,
        &mut fallback_candidates,
    );

    set_overview
        .into_iter()
        .chain(preferred)
        .chain(fallback_candidates)
        .find(|url| validate_allowed_https(url, ALLOWED_ASSET_HOST).is_ok())
}

fn collect_cms_artwork_urls(
    value: &Value,
    set_overview: &mut Vec<String>,
    preferred: &mut Vec<String>,
    fallback: &mut Vec<String>,
) {
    match value {
        Value::Object(map) => {
            // The landing page carries a dedicated current-set promo blade whose
            // backdrop is the official set key art. Prefer it over news cards.
            if is_set_overview_promo(map)
                && let Some(backdrop) = map.get("backdrop").and_then(Value::as_object)
                && let Some(url) = find_media_url(backdrop)
                && is_widescreen_banner(&url)
            {
                set_overview.push(url);
            }
            // Fall back to hero / backdrop / game-update widescreen banners.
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
                collect_cms_artwork_urls(child, set_overview, preferred, fallback);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_cms_artwork_urls(item, set_overview, preferred, fallback);
            }
        }
        _ => {}
    }
}

fn is_set_overview_promo(map: &serde_json::Map<String, Value>) -> bool {
    map.get("fragmentId").and_then(Value::as_str) == Some("set-overview-link")
        || set_overview_link(map).is_some()
}

fn set_overview_link(map: &serde_json::Map<String, Value>) -> Option<&str> {
    map.get("item")
        .and_then(Value::as_object)
        .and_then(|item| item.get("links"))
        .and_then(Value::as_array)
        .and_then(|links| {
            links
                .iter()
                .find_map(|link| link.pointer("/action/payload/url").and_then(Value::as_str))
        })
        .filter(|url| url.contains("/set-overview/"))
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
    if !is_raster {
        return false;
    }
    let Some((width, height)) = banner_dimensions(&lower) else {
        return false;
    };
    width >= 1920 && height >= 600 && width * 2 >= height * 3 && width <= height * 4
}

fn banner_dimensions(url: &str) -> Option<(u64, u64)> {
    let path = url.split('?').next()?;
    let file = path.rsplit('/').next()?;
    let stem = file.split('.').next()?;
    let dimensions = stem.rsplit('-').next()?;
    let (width, height) = dimensions.split_once('x')?;
    if !width.chars().all(|c| c.is_ascii_digit()) || !height.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some((width.parse().ok()?, height.parse().ok()?))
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
    fn next_data_extractor_prefers_current_set_key_art_over_game_updates() {
        let html = r#"<html><head></head><body><script id="__NEXT_DATA__" type="application/json">{"props":{"pageProps":{"page":{"blades":[{"items":[{"category":{"title":"Game Updates"},"media":{"url":"https://cmsassets.rgpub.io/sanity/images/dsfx7636/news_live/after-tour-1920x1080.jpg?accountingTag=TFT"}}]},{"fragmentId":"set-overview-link","backdrop":{"background":{"url":"https://cmsassets.rgpub.io/sanity/images/dsfx7636/news_live/prismatic-tour-3840x1298.jpg?accountingTag=TFT"}},"item":{"supertitle":"TEAMFIGHT TACTICS Set 19","title":"Prismatic Tour","links":[{"action":{"payload":{"url":"/en-us/set-overview/tft-set-19-prismatic-tour/"}}}]}}]}}}}</script></body></html>"#;
        assert_eq!(
            extract_seasonal_artwork_url(html).as_deref(),
            Some(
                "https://cmsassets.rgpub.io/sanity/images/dsfx7636/news_live/prismatic-tour-3840x1298.jpg?accountingTag=TFT"
            )
        );
    }

    #[test]
    fn set_overview_promo_is_recognized_by_link_target() {
        let html = r#"<html><head></head><body><script id="__NEXT_DATA__" type="application/json">{"blades":[{"backdrop":{"background":{"url":"https://cmsassets.rgpub.io/sanity/images/dsfx7636/news_live/set-3840x1298.jpg?accountingTag=TFT"}},"item":{"links":[{"action":{"payload":{"url":"/en-us/set-overview/tft-set-19-prismatic-tour/"}}}]}}]}</script></body></html>"#;
        assert_eq!(
            extract_seasonal_artwork_url(html).as_deref(),
            Some(
                "https://cmsassets.rgpub.io/sanity/images/dsfx7636/news_live/set-3840x1298.jpg?accountingTag=TFT"
            )
        );
    }

    #[test]
    fn resolves_current_set_overview_page_from_landing() {
        let html = r#"<html><body><script id="__NEXT_DATA__" type="application/json">{"blades":[{"fragmentId":"set-overview-link","item":{"links":[{"action":{"payload":{"url":"/en-us/set-overview/tft-set-19-prismatic-tour/"}}}]}}]}</script></body></html>"#;
        assert_eq!(
            extract_set_overview_url(html).as_deref(),
            Some(
                "https://teamfighttactics.leagueoflegends.com/en-us/set-overview/tft-set-19-prismatic-tour/"
            )
        );
    }

    #[test]
    fn rejects_external_or_non_set_overview_links() {
        let external = r#"<html><body><script id="__NEXT_DATA__" type="application/json">{"blades":[{"fragmentId":"set-overview-link","item":{"links":[{"action":{"payload":{"url":"https://evil.example/set-overview/x/"}}}]}}]}</script></body></html>"#;
        assert_eq!(extract_set_overview_url(external), None);

        let other = r#"<html><body><script id="__NEXT_DATA__" type="application/json">{"blades":[{"fragmentId":"set-overview-link","item":{"links":[{"action":{"payload":{"url":"/en-us/news/"}}}]}}]}</script></body></html>"#;
        assert_eq!(extract_set_overview_url(other), None);
    }

    #[test]
    fn extracts_set_page_meta_image_key_art() {
        let html = r#"<html><body><script id="__NEXT_DATA__" type="application/json">{"props":{"pageProps":{"page":{"metaImage":{"url":"https://cmsassets.rgpub.io/sanity/images/dsfx7636/news_live/set19-1920x1080.jpg?accountingTag=TFT"}}}}}</script></body></html>"#;
        assert_eq!(
            extract_set_page_artwork_url(html).as_deref(),
            Some(
                "https://cmsassets.rgpub.io/sanity/images/dsfx7636/news_live/set19-1920x1080.jpg?accountingTag=TFT"
            )
        );
    }

    #[test]
    fn accepts_wide_set_backdrops_but_not_small_images() {
        assert!(is_widescreen_banner(
            "https://cmsassets.rgpub.io/sanity/images/dsfx7636/news_live/set-3840x1298.jpg?accountingTag=TFT"
        ));
        assert!(!is_widescreen_banner(
            "https://cmsassets.rgpub.io/sanity/images/dsfx7636/news/promo-1232x978.png"
        ));
        assert!(!is_widescreen_banner(
            "https://cmsassets.rgpub.io/sanity/images/dsfx7636/news/thumb-1280x720.jpg"
        ));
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
