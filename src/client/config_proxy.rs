use std::fs::File;
#[cfg(target_os = "linux")]
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
#[cfg(target_os = "linux")]
use std::os::unix::fs::OpenOptionsExt;
#[cfg(target_os = "linux")]
use std::os::unix::process::CommandExt;
use std::path::{Component, Path};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use fs2::FileExt;
use serde_json::Value;
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};
use url::Url;

use crate::channel::TftChannel;

use super::CLIENT_CONFIG_URL;

#[cfg(windows)]
mod windows;

const PROXY_MODE: &str = "--spatula-client-config-proxy";
const CONFLICT_MARKER: &str = "conflict";
const PLAYER_PATH: &str = "/api/v1/config/player";
const MAX_RESPONSE_BYTES: u64 = 32 * 1024 * 1024;
const START_TIMEOUT: Duration = Duration::from_secs(5);
const CLIENT_START_GRACE: Duration = Duration::from_secs(180);
// On Linux the session scope's cgroup is exact (wineserver included), so the
// lease is released as soon as it empties. Windows polls process images.
#[cfg(target_os = "linux")]
const CLIENT_EXIT_GRACE: Duration = Duration::ZERO;
#[cfg(windows)]
const CLIENT_EXIT_GRACE: Duration = Duration::from_secs(3);
const PLAYER_POLICY_KEYS: [&str; 4] = [
    "tft.client_settings.vanguard.required",
    "tft.client_settings.vanguard.netrequired",
    "lol.client_settings.vanguard.enabled",
    "lol.client_settings.vanguard.enabled_embedded",
];
const ALWAYS_EXCLUDED_REQUEST_HEADERS: [&str; 11] = [
    "accept-encoding",
    "connection",
    "content-length",
    "host",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];
const CONDITIONAL_REQUEST_HEADERS: [&str; 5] = [
    "if-match",
    "if-modified-since",
    "if-none-match",
    "if-range",
    "if-unmodified-since",
];
const EXCLUDED_RESPONSE_HEADERS: [&str; 15] = [
    "connection",
    "content-digest",
    "content-length",
    "content-md5",
    "digest",
    "etag",
    "keep-alive",
    "last-modified",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "want-digest",
];

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub(crate) enum ProxyError {
    #[error("the client configuration proxy could not start")]
    Start,
    #[error("another client launch owns the managed runtime")]
    Conflict,
    #[error("the client configuration cache could not be reset")]
    Persistence,
}

pub(crate) struct ClientConfigProxy {
    url: String,
    child: Option<Child>,
}

impl ClientConfigProxy {
    pub(crate) fn start(
        prefix: &Path,
        lease_path: &Path,
        channel: TftChannel,
    ) -> Result<Self, ProxyError> {
        let executable = std::env::current_exe().map_err(|_| ProxyError::Start)?;
        let mut command = Command::new(executable);
        command
            .arg(PROXY_MODE)
            .arg(prefix)
            .arg(lease_path)
            .arg(channel.slug())
            .env_remove("WINEPREFIX")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // CLI handoff can end the launcher process (and its session) as soon as
        // the shipping client is detected. Detach the proxy before spawning so
        // terminal/session cleanup cannot send it SIGHUP and close its listener.
        #[cfg(target_os = "linux")]
        unsafe {
            command.pre_exec(|| {
                // A freshly spawned child is not a process-group leader, so setsid
                // creates an independent session and process group.
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        #[cfg(windows)]
        windows::detach(&mut command);
        let mut child = command.spawn().map_err(|_| ProxyError::Start)?;
        let stdout = child.stdout.take().ok_or(ProxyError::Start)?;
        let (sender, receiver) = mpsc::sync_channel(1);
        if thread::Builder::new()
            .name("spatula-proxy-start".to_string())
            .spawn(move || {
                let mut line = String::new();
                let result = BufReader::new(stdout).read_line(&mut line).map(|_| line);
                let _ = sender.send(result);
            })
            .is_err()
        {
            stop_child(&mut child);
            return Err(ProxyError::Start);
        }
        let line = match receiver.recv_timeout(START_TIMEOUT) {
            Ok(Ok(line)) => line,
            _ => {
                stop_child(&mut child);
                return Err(ProxyError::Start);
            }
        };
        let line = line.trim();
        if line == CONFLICT_MARKER {
            stop_child(&mut child);
            return Err(ProxyError::Conflict);
        }
        let url = validate_loopback_url(line).ok_or_else(|| {
            stop_child(&mut child);
            ProxyError::Start
        })?;
        Ok(Self {
            url,
            child: Some(child),
        })
    }

    pub(crate) fn url(&self) -> &str {
        &self.url
    }

    pub(crate) fn handoff(mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        if thread::Builder::new()
            .name("spatula-proxy-reaper".to_string())
            .spawn(move || {
                let _ = child.wait();
            })
            .is_err()
        {
            log::debug!("client configuration proxy reaper could not start");
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn reset_persistence(path: &Path) -> Result<(), ProxyError> {
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
                return Err(ProxyError::Persistence);
            }
            Ok(_) => fs::remove_dir_all(path).map_err(|_| ProxyError::Persistence)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(ProxyError::Persistence),
        }
        fs::create_dir(path).map_err(|_| ProxyError::Persistence)?;
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .map_err(|_| ProxyError::Persistence)
    }

    #[cfg(windows)]
    pub(crate) fn managed_installations_in_use(installs: &Path) -> Result<bool, ProxyError> {
        windows::managed_installations_in_use(installs)
    }

    #[cfg(windows)]
    pub(crate) fn reset_persistence(path: &Path) -> Result<(), ProxyError> {
        windows::reset_persistence(path)
    }
}

impl Drop for ClientConfigProxy {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            stop_child(child);
        }
    }
}

pub fn run_client_config_proxy_if_invoked() -> Option<i32> {
    let mut arguments = std::env::args_os();
    let _program = arguments.next()?;
    if arguments.next().as_deref() != Some(std::ffi::OsStr::new(PROXY_MODE)) {
        return None;
    }
    let Some(prefix) = arguments.next() else {
        return Some(2);
    };
    let Some(lease_path) = arguments.next() else {
        return Some(2);
    };
    let Some(channel) = arguments
        .next()
        .and_then(|value| value.to_str().and_then(|value| value.parse().ok()))
    else {
        return Some(2);
    };
    Some(run_proxy(
        Path::new(&prefix),
        Path::new(&lease_path),
        channel,
    ))
}

fn run_proxy(prefix: &Path, lease_path: &Path, channel: TftChannel) -> i32 {
    if !valid_managed_path(prefix) || !valid_managed_path(lease_path) {
        return 2;
    }
    let _lease = match open_launch_lease(lease_path) {
        Ok(lease) => lease,
        Err(ProxyError::Conflict) => {
            println!("{CONFLICT_MARKER}");
            let _ = std::io::stdout().flush();
            return 3;
        }
        Err(_) => return 1,
    };
    let Ok(server) = Server::http(("127.0.0.1", 0)) else {
        return 1;
    };
    let Some(address) = server
        .server_addr()
        .to_ip()
        .filter(|address| address.ip().is_loopback())
    else {
        return 1;
    };
    println!("http://127.0.0.1:{}", address.port());
    if std::io::stdout().flush().is_err() {
        return 1;
    }

    #[cfg(target_os = "linux")]
    let Ok(scope) = crate::platform::GameScope::for_prefix(prefix) else {
        return 1;
    };
    let agent = proxy_agent();
    let started = Instant::now();
    let mut client_seen = false;
    let mut empty_since = None;
    loop {
        match server.recv_timeout(Duration::from_millis(250)) {
            Ok(Some(request)) => handle(request, &agent, channel),
            Ok(None) => {}
            Err(_) => return 1,
        }
        #[cfg(target_os = "linux")]
        let in_use = scope.is_populated();
        #[cfg(windows)]
        let in_use = match ClientConfigProxy::managed_installations_in_use(prefix) {
            Ok(in_use) => in_use,
            Err(_) => {
                // An unresolved matching image must not release the shared lease.
                empty_since = None;
                continue;
            }
        };
        if in_use {
            client_seen = true;
            empty_since = None;
        } else if client_seen {
            let empty = empty_since.get_or_insert_with(Instant::now);
            if empty.elapsed() >= CLIENT_EXIT_GRACE {
                return 0;
            }
        } else if started.elapsed() >= CLIENT_START_GRACE {
            return 1;
        }
    }
}

fn proxy_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .https_only(true)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(30)))
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_recv_response(Some(Duration::from_secs(20)))
        .timeout_recv_body(Some(Duration::from_secs(20)))
        .build()
        .into()
}

fn handle(request: Request, agent: &ureq::Agent, channel: TftChannel) {
    let response = match forward(&request, agent, channel) {
        Ok(response) => response,
        Err(()) => json_error(502, "upstream-failed"),
    };
    let _ = request.respond(response);
}

fn forward(
    request: &Request,
    agent: &ureq::Agent,
    channel: TftChannel,
) -> Result<tiny_http::Response<std::io::Cursor<Vec<u8>>>, ()> {
    if request.method() != &Method::Get {
        return Ok(json_error(405, "method-not-allowed"));
    }
    let upstream = upstream_url(request.url()).ok_or(())?;
    let target_player = is_target_player_request(&upstream, channel);
    let mut outgoing = agent
        .get(upstream.as_str())
        .header("Accept-Encoding", "identity");
    {
        let headers = outgoing.headers_mut().ok_or(())?;
        for header in request.headers() {
            let name: &str = header.field.as_str().into();
            if is_excluded_request_header(name, target_player) {
                continue;
            }
            let name =
                ureq::http::header::HeaderName::from_bytes(name.as_bytes()).map_err(|_| ())?;
            let value = ureq::http::header::HeaderValue::from_bytes(header.value.as_bytes())
                .map_err(|_| ())?;
            headers.append(name, value);
        }
    }
    let mut response = outgoing.call().map_err(|_| ())?;
    let status = response.status().as_u16();
    if target_player && !(200..300).contains(&status) {
        return Err(());
    }
    let response_headers = response
        .headers()
        .iter()
        .filter(|(name, _)| !is_excluded_response_header(name.as_str(), target_player))
        .map(|(name, value)| Header::from_bytes(name.as_str(), value.as_bytes()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| ())?;
    let mut body = response
        .body_mut()
        .with_config()
        .limit(MAX_RESPONSE_BYTES + 1)
        .read_to_vec()
        .map_err(|_| ())?;
    if body.len() as u64 > MAX_RESPONSE_BYTES {
        return Err(());
    }
    if target_player {
        body = mutate_player_policy(&body)?;
    }
    let length = body.len();
    Ok(Response::new(
        StatusCode(status),
        response_headers,
        std::io::Cursor::new(body),
        Some(length),
        None,
    ))
}

fn upstream_url(resource: &str) -> Option<Url> {
    if !resource.starts_with('/') || resource.starts_with("//") || resource.contains('#') {
        return None;
    }
    let url = Url::parse(&format!("{CLIENT_CONFIG_URL}{resource}")).ok()?;
    (url.scheme() == "https"
        && url.host_str() == Some("clientconfig.rpg.riotgames.com")
        && url.port_or_known_default() == Some(443)
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}

fn is_target_player_request(url: &Url, channel: TftChannel) -> bool {
    if url.path().trim_end_matches('/') != PLAYER_PATH {
        return false;
    }
    let mut application = None;
    let mut patchline = None;
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "app" | "appName" if application.is_none() => {
                application = Some(value.into_owned());
            }
            "patchline" if patchline.is_none() => patchline = Some(value.into_owned()),
            "app" | "appName" | "patchline" => return false,
            _ => {}
        }
    }
    application.as_deref() == Some("teamfighttactics")
        && patchline.as_deref() == Some(channel.slug())
}

fn mutate_player_policy(body: &[u8]) -> Result<Vec<u8>, ()> {
    let mut value: Value = serde_json::from_slice(body).map_err(|_| ())?;
    let object = value.as_object_mut().ok_or(())?;
    for key in PLAYER_POLICY_KEYS {
        if object.get(key).is_some_and(|value| !value.is_boolean()) {
            return Err(());
        }
        object.insert(key.to_string(), Value::Bool(false));
    }
    serde_json::to_vec(&value).map_err(|_| ())
}

fn is_excluded_request_header(name: &str, target_player: bool) -> bool {
    matches_ignore_ascii_case(name, &ALWAYS_EXCLUDED_REQUEST_HEADERS)
        || (target_player && matches_ignore_ascii_case(name, &CONDITIONAL_REQUEST_HEADERS))
}

fn is_excluded_response_header(name: &str, target_player: bool) -> bool {
    let always_excluded = matches_ignore_ascii_case(
        name,
        &[
            "connection",
            "content-length",
            "keep-alive",
            "proxy-authenticate",
            "proxy-authorization",
            "te",
            "trailer",
            "transfer-encoding",
            "upgrade",
        ],
    );
    always_excluded
        || (target_player
            && EXCLUDED_RESPONSE_HEADERS
                .iter()
                .any(|candidate| name.eq_ignore_ascii_case(candidate)))
}

fn matches_ignore_ascii_case(name: &str, candidates: &[&str]) -> bool {
    candidates
        .iter()
        .any(|candidate| name.eq_ignore_ascii_case(candidate))
}

fn validate_loopback_url(raw: &str) -> Option<String> {
    let url = Url::parse(raw).ok()?;
    (url.scheme() == "http"
        && url.host_str() == Some("127.0.0.1")
        && url.port().is_some()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
        && url.username().is_empty()
        && url.password().is_none())
    .then(|| raw.trim_end_matches('/').to_string())
}

fn valid_managed_path(path: &Path) -> bool {
    path.is_absolute()
        && path.parent().is_some()
        && !path
            .components()
            .any(|component| matches!(component, Component::ParentDir | Component::CurDir))
}

/// Whether no proxy currently holds the shared launch lease. A read-only hint:
/// an unusable lease path counts as free because the launch itself still
/// acquires the lease.
///
/// On Linux the probe reads `/proc/locks` instead of taking the lock, so it can
/// never make a concurrent launch observe a false conflict.
#[cfg(target_os = "linux")]
pub(crate) fn launch_lease_is_free(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(metadata) = fs::metadata(path) else {
        return true;
    };
    let Ok(locks) = fs::read_to_string("/proc/locks") else {
        return true;
    };
    // Match the inode only: on btrfs, `st_dev` names the subvolume while
    // /proc/locks reports the superblock device. A coincidental inode on another
    // filesystem only delays the UI hint; it never blocks a launch.
    let inode = metadata.ino().to_string();
    !locks.lines().any(|line| {
        line.split_whitespace()
            .nth(5)
            .and_then(|identity| identity.rsplit(':').next())
            == Some(inode.as_str())
    })
}

#[cfg(windows)]
pub(crate) fn launch_lease_is_free(path: &Path) -> bool {
    !matches!(open_launch_lease(path), Err(ProxyError::Conflict))
}

#[cfg(target_os = "linux")]
fn open_launch_lease(path: &Path) -> Result<File, ProxyError> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|_| ProxyError::Start)?;
    if !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
        return Err(ProxyError::Start);
    }
    match file.try_lock_exclusive() {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
            return Err(ProxyError::Conflict);
        }
        Err(_) => return Err(ProxyError::Start),
    }
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(|_| ProxyError::Start)?;
    Ok(file)
}

#[cfg(windows)]
fn open_launch_lease(path: &Path) -> Result<File, ProxyError> {
    windows::open_launch_lease(path)
}

fn stop_child(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn json_error(status: u16, kind: &str) -> tiny_http::Response<std::io::Cursor<Vec<u8>>> {
    let body = format!(r#"{{"error":"{kind}"}}"#).into_bytes();
    Response::from_data(body)
        .with_status_code(StatusCode(status))
        .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::net::TcpStream;
    use tempfile::TempDir;

    #[test]
    fn player_policy_mutation_changes_only_the_four_validated_keys() {
        let body = serde_json::json!({
            "tft.client_settings.vanguard.required": true,
            "tft.client_settings.vanguard.netrequired": true,
            "unrelated": {"preserved": [1, 2, 3]}
        });
        let mutated = mutate_player_policy(&serde_json::to_vec(&body).unwrap()).unwrap();
        let value: Value = serde_json::from_slice(&mutated).unwrap();
        for key in PLAYER_POLICY_KEYS {
            assert_eq!(value[key], false);
        }
        assert_eq!(value["unrelated"], body["unrelated"]);
        assert_eq!(value.as_object().unwrap().len(), 5);
    }

    #[test]
    fn malformed_existing_player_policy_fails_closed() {
        for key in PLAYER_POLICY_KEYS {
            for invalid in [serde_json::json!("true"), Value::Null, serde_json::json!(1)] {
                let body = serde_json::json!({key: invalid});
                assert!(mutate_player_policy(&serde_json::to_vec(&body).unwrap()).is_err());
            }
        }
        assert!(mutate_player_policy(b"[]").is_err());
        assert!(mutate_player_policy(b"not-json").is_err());
    }

    #[test]
    fn matcher_accepts_only_the_current_tft_pbe_player_route() {
        let target =
            upstream_url("/api/v1/config/player?app=teamfighttactics&patchline=pbe&region=PBE")
                .unwrap();
        let alias =
            upstream_url("/api/v1/config/player/?appName=teamfighttactics&patchline=pbe").unwrap();
        let public =
            upstream_url("/api/v1/config/public?app=teamfighttactics&patchline=pbe").unwrap();
        let duplicate =
            upstream_url("/api/v1/config/player?app=other&app=teamfighttactics&patchline=pbe")
                .unwrap();
        let live =
            upstream_url("/api/v1/config/player?app=teamfighttactics&patchline=live&region=BR1")
                .unwrap();
        assert!(is_target_player_request(&target, TftChannel::Pbe));
        assert!(is_target_player_request(&alias, TftChannel::Pbe));
        assert!(!is_target_player_request(&target, TftChannel::Live));
        assert!(is_target_player_request(&live, TftChannel::Live));
        assert!(!is_target_player_request(&live, TftChannel::Pbe));
        assert!(!is_target_player_request(&public, TftChannel::Pbe));
        assert!(!is_target_player_request(&duplicate, TftChannel::Pbe));
        assert!(upstream_url("https://example.com/").is_none());
        assert!(upstream_url("//example.com/").is_none());
    }

    #[test]
    fn transformed_responses_and_requests_drop_stale_validators() {
        for name in ["If-None-Match", "If-Modified-Since", "If-Range"] {
            assert!(is_excluded_request_header(name, true));
            assert!(!is_excluded_request_header(name, false));
        }
        for name in ["ETag", "Last-Modified", "Digest", "Content-Digest"] {
            assert!(is_excluded_response_header(name, true));
            assert!(!is_excluded_response_header(name, false));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn persistence_reset_removes_stale_cache_and_recreates_private_directory() {
        let temporary = TempDir::new().unwrap();
        let path = temporary.path().join("persistence");
        fs::create_dir(&path).unwrap();
        fs::write(path.join("ClientConfiguration.json"), b"stale").unwrap();

        ClientConfigProxy::reset_persistence(&path).unwrap();

        assert!(path.is_dir());
        assert!(fs::read_dir(&path).unwrap().next().is_none());
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn persistence_reset_refuses_a_symlink() {
        use std::os::unix::fs::symlink;

        let temporary = TempDir::new().unwrap();
        let target = temporary.path().join("target");
        let path = temporary.path().join("persistence");
        fs::create_dir(&target).unwrap();
        symlink(&target, &path).unwrap();

        assert_eq!(
            ClientConfigProxy::reset_persistence(&path),
            Err(ProxyError::Persistence)
        );
        assert!(target.is_dir());
    }

    #[test]
    fn actual_http_boundary_rejects_non_get_without_upstream_access() {
        let server = Server::http(("127.0.0.1", 0)).unwrap();
        let address = server.server_addr().to_ip().unwrap();
        let worker = thread::spawn(move || {
            let request = server.recv().unwrap();
            handle(request, &proxy_agent(), TftChannel::Pbe);
        });
        let mut stream = TcpStream::connect(address).unwrap();
        stream
            .write_all(b"POST /api/v1/config/player HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        worker.join().unwrap();

        assert!(response.starts_with("HTTP/1.1 405"));
        assert!(response.contains(r#"{"error":"method-not-allowed"}"#));
    }

    #[test]
    fn launch_lease_allows_only_one_proxy_owner() {
        let temporary = TempDir::new().unwrap();
        let path = temporary.path().join("launch.lock");
        let first = open_launch_lease(&path).unwrap();

        assert!(matches!(
            open_launch_lease(&path),
            Err(ProxyError::Conflict)
        ));
        drop(first);
        assert!(open_launch_lease(&path).is_ok());
    }

    #[test]
    fn launch_lease_probe_reports_a_held_lease_and_releases_its_own() {
        let temporary = TempDir::new().unwrap();
        let path = temporary.path().join("launch.lock");
        assert!(launch_lease_is_free(&path));
        // The probe must not keep the lease after returning.
        let held = open_launch_lease(&path).unwrap();
        assert!(!launch_lease_is_free(&path));
        drop(held);
        assert!(launch_lease_is_free(&path));
        assert!(launch_lease_is_free(
            &temporary.path().join("missing/launch.lock")
        ));
    }
}
