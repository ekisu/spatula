use std::io::{Read, Write};
use std::time::Duration;

use ureq::ResponseExt;
use url::Url;

use crate::error::{FailureCode, LauncherError};
use crate::operation::{CancellationToken, OperationProgress, ProgressStage};
use crate::runtime::{
    RUNTIME_RELEASE_URL, RuntimeArtifactSource, RuntimeReleaseSource, parse_github_latest_release,
};
use crate::updater::{ContentSource, MetadataResponse, PublicMetadataSource, RangeResponse};

const BUNDLE_HOST: &str = "teamfighttactics.secure.dyn.riotcdn.net";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HttpTimeouts {
    pub global: Duration,
    pub connect: Duration,
    pub read: Duration,
}

impl Default for HttpTimeouts {
    fn default() -> Self {
        Self {
            global: Duration::from_secs(120),
            connect: Duration::from_secs(15),
            read: Duration::from_secs(30),
        }
    }
}

#[derive(Clone)]
pub struct UreqSource {
    agent: ureq::Agent,
}

impl UreqSource {
    pub fn new(timeouts: HttpTimeouts) -> Result<Self, LauncherError> {
        if timeouts.global.is_zero() || timeouts.connect.is_zero() || timeouts.read.is_zero() {
            return Err(LauncherError::of(FailureCode::MissingPrerequisite));
        }
        let config = ureq::Agent::config_builder()
            .https_only(true)
            .max_redirects(5)
            .timeout_global(Some(timeouts.global))
            .timeout_connect(Some(timeouts.connect))
            .timeout_recv_response(Some(timeouts.read))
            .timeout_recv_body(Some(timeouts.read))
            .build();
        Ok(Self {
            agent: config.into(),
        })
    }

    pub(super) fn userinfo(&self, access_token: &str) -> Result<Vec<u8>, LauncherError> {
        const USERINFO_URL: &str = "https://auth.riotgames.com/userinfo";
        const MAX_USERINFO_BYTES: usize = 128 * 1024;

        let mut response = self
            .agent
            .get(USERINFO_URL)
            .header("User-Agent", "spatula-launcher")
            .header("Authorization", &format!("Bearer {access_token}"))
            .call()
            .map_err(map_http_error)?;
        if response.status().as_u16() != 200 || response.get_uri() != USERINFO_URL {
            return Err(LauncherError::of(FailureCode::Authentication));
        }
        validate_content_length(response.headers(), MAX_USERINFO_BYTES as u64)?;
        let bytes = response
            .body_mut()
            .with_config()
            .limit(MAX_USERINFO_BYTES as u64 + 1)
            .read_to_vec()
            .map_err(map_body_error)?;
        if bytes.len() > MAX_USERINFO_BYTES {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        Ok(bytes)
    }
}

impl RuntimeArtifactSource for UreqSource {
    fn download(
        &self,
        url: &Url,
        expected_size: u64,
        start: u64,
        sink: &mut dyn Write,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<(), LauncherError> {
        validate_public_https(url.as_str())?;
        if start > expected_size {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        let mut request = self
            .agent
            .get(url.as_str())
            .header("Accept-Encoding", "identity");
        if start > 0 {
            request = request.header("Range", &format!("bytes={start}-{}", expected_size - 1));
        }
        let mut response = request.call().map_err(|failure| {
            map_http_error(failure).note(format!("requesting runtime artifact from {url}"))
        })?;
        let expected_status = if start == 0 { 200 } else { 206 };
        if response.status().as_u16() != expected_status {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        let final_url = response.get_uri().to_string();
        validate_runtime_final_url(url, &final_url)?;
        let remaining = expected_size - start;
        validate_content_length(response.headers(), remaining)?;
        if start > 0 {
            let observed = response
                .headers()
                .get("Content-Range")
                .and_then(|value| value.to_str().ok())
                .and_then(parse_content_range)
                .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
            if observed != (start, expected_size - 1, expected_size) {
                return Err(LauncherError::of(FailureCode::UntrustedRelease));
            }
        }
        let mut reader = response.body_mut().as_reader();
        let mut buffer = [0_u8; 64 * 1024];
        let mut received = 0_u64;
        loop {
            cancellation.check()?;
            let read = reader.read(&mut buffer).map_err(|source| {
                LauncherError::of(FailureCode::RetryableNetwork)
                    .caused_by(source)
                    .note(format!("downloading runtime artifact from {url}"))
            })?;
            if read == 0 {
                break;
            }
            received = received
                .checked_add(read as u64)
                .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
            if received > remaining {
                return Err(LauncherError::of(FailureCode::UntrustedRelease));
            }
            sink.write_all(&buffer[..read])
                .map_err(|source| LauncherError::of(FailureCode::Filesystem).caused_by(source))?;
            progress(OperationProgress {
                stage: ProgressStage::Download,
                completed: start + received,
                total: Some(expected_size),
            });
        }
        if received != remaining {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        sink.flush()
            .map_err(|source| LauncherError::of(FailureCode::Filesystem).caused_by(source))
    }
}

impl RuntimeReleaseSource for UreqSource {
    fn latest(
        &self,
        cancellation: &CancellationToken,
    ) -> Result<crate::runtime::RuntimeRelease, LauncherError> {
        cancellation.check()?;
        let metadata = <Self as PublicMetadataSource>::get(self, RUNTIME_RELEASE_URL, 1024 * 1024)?;
        if metadata.final_url.as_str() != RUNTIME_RELEASE_URL {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        let candidate = parse_github_latest_release(&metadata.bytes)?;
        cancellation.check()?;
        let checksum_size = usize::try_from(candidate.checksum_size())
            .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
        let checksum = <Self as PublicMetadataSource>::get(
            self,
            candidate.checksum_url().as_str(),
            checksum_size,
        )?;
        if checksum.bytes.len() as u64 != candidate.checksum_size() {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        validate_runtime_final_url(candidate.checksum_url(), &checksum.final_url)?;
        cancellation.check()?;
        candidate.resolve_checksum(&checksum.bytes)
    }
}

impl PublicMetadataSource for UreqSource {
    fn get(&self, url: &str, maximum_bytes: usize) -> Result<MetadataResponse, LauncherError> {
        validate_public_https(url)?;
        if maximum_bytes == 0 {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        let mut response = self
            .agent
            .get(url)
            .header("User-Agent", "spatula-launcher")
            .call()
            .map_err(|failure| {
                map_http_error(failure).note(format!("requesting public metadata from {url}"))
            })?;
        let final_url = response.get_uri().to_string();
        validate_public_https(&final_url)?;
        validate_content_length(response.headers(), maximum_bytes as u64)?;
        let bytes = response
            .body_mut()
            .with_config()
            .limit(maximum_bytes as u64 + 1)
            .read_to_vec()
            .map_err(|failure| {
                map_body_error(failure).note(format!("reading response body from {url}"))
            })?;
        if bytes.len() > maximum_bytes {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        Ok(MetadataResponse { final_url, bytes })
    }
}

impl ContentSource for UreqSource {
    fn read_bundle_range(
        &self,
        bundle_id: u64,
        start: u64,
        end: u64,
        sink: &mut dyn Write,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<RangeResponse, LauncherError> {
        let expected = end
            .checked_sub(start)
            .and_then(|value| value.checked_add(1))
            .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
        let url = format!("https://{BUNDLE_HOST}/channels/public/bundles/{bundle_id:016X}.bundle");
        let mut response = self
            .agent
            .get(&url)
            .header("Range", &format!("bytes={start}-{end}"))
            .header("Accept-Encoding", "identity")
            .call()
            .map_err(|failure| {
                map_http_error(failure).note(format!("requesting bundle range {start}-{end}"))
            })?;
        if response.status().as_u16() != 206 || response.get_uri().to_string() != url {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        let (observed_start, observed_end, total) = response
            .headers()
            .get("Content-Range")
            .and_then(|value| value.to_str().ok())
            .and_then(parse_content_range)
            .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
        if (observed_start, observed_end) != (start, end) || total <= end {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        validate_content_length(response.headers(), expected)?;
        let mut reader = response.body_mut().as_reader();
        let mut buffer = [0_u8; 64 * 1024];
        let mut received = 0_u64;
        loop {
            cancellation.check()?;
            let read = reader.read(&mut buffer).map_err(|source| {
                LauncherError::of(FailureCode::RetryableNetwork)
                    .caused_by(source)
                    .note(format!(
                        "reading bundle {bundle_id:016X} range {start}-{end}"
                    ))
            })?;
            if read == 0 {
                break;
            }
            received = received
                .checked_add(read as u64)
                .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
            if received > expected {
                return Err(LauncherError::of(FailureCode::UntrustedRelease));
            }
            sink.write_all(&buffer[..read])
                .map_err(|source| LauncherError::of(FailureCode::Filesystem).caused_by(source))?;
            progress(OperationProgress {
                stage: ProgressStage::Download,
                completed: start + received,
                total: Some(end + 1),
            });
        }
        if received != expected {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        Ok(RangeResponse { start, end, total })
    }

    fn read_release_manifest(
        &self,
        manifest_id: u64,
        cancellation: &CancellationToken,
    ) -> Result<Option<Vec<u8>>, LauncherError> {
        cancellation.check()?;
        let url =
            format!("https://{BUNDLE_HOST}/channels/public/releases/{manifest_id:016X}.manifest");
        let response = <Self as PublicMetadataSource>::get(self, &url, 128 * 1024 * 1024 + 4096)?;
        if response.final_url != url {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        cancellation.check()?;
        Ok(Some(response.bytes))
    }
}

fn validate_public_https(raw: &str) -> Result<(), LauncherError> {
    let url = Url::parse(raw).map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || url.username() != ""
        || url.password().is_some()
        || !matches!(url.port(), None | Some(443))
        || url.fragment().is_some()
    {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    Ok(())
}

fn validate_runtime_final_url(requested: &Url, final_raw: &str) -> Result<(), LauncherError> {
    let final_url =
        Url::parse(final_raw).map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
    validate_public_https(final_raw)?;
    if &final_url == requested {
        return Ok(());
    }
    let github_asset_redirect = requested.host_str() == Some("github.com")
        && final_url
            .host_str()
            .is_some_and(|host| host.ends_with(".githubusercontent.com"));
    if github_asset_redirect {
        Ok(())
    } else {
        Err(LauncherError::of(FailureCode::UntrustedRelease))
    }
}

fn validate_content_length(
    headers: &ureq::http::HeaderMap,
    maximum: u64,
) -> Result<(), LauncherError> {
    if let Some(length) = headers.get("Content-Length") {
        let length = length
            .to_str()
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
        if length > maximum {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
    }
    Ok(())
}

fn parse_content_range(value: &str) -> Option<(u64, u64, u64)> {
    let value = value.strip_prefix("bytes ")?;
    let (range, total) = value.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    if total.contains('/') || end.contains('-') {
        return None;
    }
    let parsed = (start.parse().ok()?, end.parse().ok()?, total.parse().ok()?);
    (parsed.0 <= parsed.1 && parsed.2 > parsed.1).then_some(parsed)
}

fn map_http_error(error: ureq::Error) -> LauncherError {
    let code = match error {
        ureq::Error::Timeout(_)
        | ureq::Error::HostNotFound
        | ureq::Error::ConnectionFailed
        | ureq::Error::Io(_)
        | ureq::Error::Tls(_)
        | ureq::Error::Rustls(_) => FailureCode::RetryableNetwork,
        _ => FailureCode::UntrustedRelease,
    };
    LauncherError::of(code).caused_by(error)
}

fn map_body_error(error: ureq::Error) -> LauncherError {
    match error {
        ureq::Error::BodyExceedsLimit(_) => {
            LauncherError::of(FailureCode::UntrustedRelease).caused_by(error)
        }
        other => map_http_error(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_range_parser_is_exact() {
        assert_eq!(parse_content_range("bytes 10-19/20"), Some((10, 19, 20)));
        for invalid in [
            "bytes=10-19/20",
            "Bytes 10-19/20",
            "bytes 19-10/20",
            "bytes 10-19/*",
            "bytes 10-19/19",
            "bytes 10-19/20 extra",
        ] {
            assert_eq!(parse_content_range(invalid), None, "{invalid}");
        }
    }

    #[test]
    fn public_urls_reject_credentials_downgrades_and_nonstandard_ports() {
        assert!(validate_public_https("https://example.com/path").is_ok());
        assert!(validate_public_https("http://example.com/path").is_err());
        assert!(validate_public_https("https://user@example.com/path").is_err());
        assert!(validate_public_https("https://example.com:8443/path").is_err());
        assert!(validate_public_https("https://example.com/path#fragment").is_err());
    }

    #[test]
    fn github_release_asset_redirects_are_narrowly_allowed() {
        let requested = Url::parse("https://github.com/example/release.tar.gz").unwrap();
        assert!(
            validate_runtime_final_url(
                &requested,
                "https://release-assets.githubusercontent.com/example/release.tar.gz"
            )
            .is_ok()
        );
        assert!(
            validate_runtime_final_url(&requested, "https://evil.example/release.tar.gz").is_err()
        );
        assert!(
            validate_runtime_final_url(
                &requested,
                "http://release-assets.githubusercontent.com/release.tar.gz"
            )
            .is_err()
        );
    }

    #[test]
    fn zero_http_timeouts_fail_closed() {
        let timeouts = HttpTimeouts {
            global: Duration::ZERO,
            ..HttpTimeouts::default()
        };
        assert!(matches!(
            UreqSource::new(timeouts),
            Err(failure) if failure.classification() == FailureCode::MissingPrerequisite
        ));
    }
}
