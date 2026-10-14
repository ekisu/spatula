use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Serialize;

pub const SUPPORTED_PBE_LOCALES: [&str; 20] = [
    "ar_AE", "cs_CZ", "de_DE", "en_US", "es_ES", "es_MX", "fr_FR", "hu_HU", "it_IT", "ja_JP",
    "ko_KR", "pl_PL", "pt_BR", "ru_RU", "th_TH", "tr_TR", "vi_VN", "zh_CN", "zh_MY", "zh_TW",
];
pub const SUPPORTED_LIVE_LOCALES: [&str; 19] = [
    "ar_AE", "cs_CZ", "de_DE", "en_US", "es_ES", "es_MX", "fr_FR", "hu_HU", "it_IT", "ja_JP",
    "ko_KR", "pl_PL", "pt_BR", "ru_RU", "th_TH", "tr_TR", "vi_VN", "zh_MY", "zh_TW",
];

use crate::channel::ReleaseTrack;

pub(crate) const CLIENT_CONFIG_URL: &str = "https://clientconfig.rpg.riotgames.com";
const PATCHLINE_ARGUMENT: &str = "riotgamesapi-patchline-id";
const SETTINGS_ARGUMENT: &str = "riotgamesapi-settings";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClientSettingsPaths {
    pub persistence: PathBuf,
    pub integration: PathBuf,
    pub sessions: PathBuf,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SettingsError {
    #[error("The selected locale is not supported by this TFT release track.")]
    UnsupportedLocale,
    #[error("A client integration path cannot be represented safely.")]
    InvalidPath,
    #[error("The client launch settings could not be created.")]
    Serialization,
}

/// Controls the RiotGamesApi keypair configuration sent to TFTClient.
///
/// Linux uses RiotGamesApi's built-in ActiveBypass state because Wine does not
/// provide the Vanguard-backed attestation platform. This does not emulate a
/// TPM, Vanguard, or a successful attestation. Native Windows launches keep the
/// client's platform-default behavior.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum KeyPairPolicy {
    PlatformDefault,
    LinuxActiveBypass,
}

impl KeyPairPolicy {
    pub const fn for_current_platform() -> Self {
        if cfg!(target_os = "linux") {
            Self::LinuxActiveBypass
        } else {
            Self::PlatformDefault
        }
    }

    fn settings(self) -> Option<KeyPair> {
        match self {
            Self::PlatformDefault => None,
            Self::LinuxActiveBypass => Some(KeyPair {
                enabled: true,
                rollout_percentage: 100,
                attestation: KeyPairAttestation { bypass: true },
            }),
        }
    }
}

pub struct RiotGamesApiSettings {
    encoded: SecretString,
    region: &'static str,
}

impl RiotGamesApiSettings {
    pub fn build(
        authorization_key: &str,
        locale: &str,
        parent_session_id: &str,
        paths: &ClientSettingsPaths,
    ) -> Result<Self, SettingsError> {
        Self::build_with_policy(
            authorization_key,
            locale,
            parent_session_id,
            paths,
            KeyPairPolicy::PlatformDefault,
            CLIENT_CONFIG_URL,
            ReleaseTrack::pbe(),
        )
    }

    pub(crate) fn build_with_policy(
        authorization_key: &str,
        locale: &str,
        parent_session_id: &str,
        paths: &ClientSettingsPaths,
        keypair_policy: KeyPairPolicy,
        client_config_url: &str,
        track: ReleaseTrack,
    ) -> Result<Self, SettingsError> {
        let available_locales: &[&str] = if track.channel() == crate::channel::TftChannel::Live {
            &SUPPORTED_LIVE_LOCALES
        } else {
            &SUPPORTED_PBE_LOCALES
        };
        if !available_locales.contains(&locale) {
            return Err(SettingsError::UnsupportedLocale);
        }

        let heartbeat = paths
            .sessions
            .join(format!("{parent_session_id}.heartbeat.json"));
        let integration = ProductIntegration {
            app_update_status: normalized(&paths.integration.join(format!(
                "teamfighttactics.{}.update-status.json",
                track.channel().slug()
            )))?,
            heartbeat: normalized(&heartbeat)?,
            lockfile: normalized(&paths.integration.join(format!(
                "teamfighttactics.{}.lockfile",
                track.channel().slug()
            )))?,
            settings: normalized(&paths.integration.join(format!(
                "teamfighttactics.{}.product_settings.yaml",
                track.channel().slug()
            )))?,
        };
        let mut region_data = BTreeMap::new();
        region_data.insert(
            track.routing_id(),
            Region {
                available_locales,
                default_locale: "en_US",
                rso: Rso {
                    client: "teamfighttactics-client",
                },
            },
        );
        if track.routing_id() != track.launch_platform_id() {
            region_data.insert(
                track.launch_platform_id(),
                Region {
                    available_locales: &["en_US"],
                    default_locale: "en_US",
                    rso: Rso {
                        client: "teamfighttactics-client",
                    },
                },
            );
        }
        let settings = Settings {
            client_config: ClientConfig {
                url: client_config_url,
            },
            default_region: track.launch_platform_id(),
            globals: Globals { parent_session_id },
            keypair: keypair_policy.settings(),
            localization: Localization {
                locale,
                region: track.routing_id(),
            },
            patchline_id: track.channel().slug(),
            product_integration: integration,
            product_id: "teamfighttactics",
            publisher: "riot",
            region_data,
            riotgamesapi: RiotGamesApi {
                persistence_path: normalized(&paths.persistence)?,
            },
            rso_auth: RsoAuth { authorization_key },
        };
        let json = serde_json::to_vec(&settings).map_err(|_| SettingsError::Serialization)?;
        Ok(Self {
            encoded: SecretString(URL_SAFE_NO_PAD.encode(json)),
            region: track.launch_platform_id(),
        })
    }

    pub fn into_launch_arguments(self) -> LaunchArguments {
        LaunchArguments {
            values: [
                SecretArgument {
                    name: SETTINGS_ARGUMENT,
                    value: self.encoded,
                },
                SecretArgument {
                    name: PATCHLINE_ARGUMENT,
                    value: SecretString(self.region.to_string()),
                },
            ],
        }
    }
}

impl fmt::Debug for RiotGamesApiSettings {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("RiotGamesApiSettings([REDACTED])")
    }
}

pub struct LaunchArguments {
    values: [SecretArgument; 2],
}

impl LaunchArguments {
    pub fn option_names(&self) -> [&'static str; 2] {
        [self.values[0].name, self.values[1].name]
    }

    /// Exposes values only for constructing the child process command line.
    /// Callers must not log, persist, or attach these values to errors.
    pub fn expose_for_process(&self) -> impl Iterator<Item = (&'static str, &str)> {
        self.values
            .iter()
            .map(|argument| (argument.name, argument.value.0.as_str()))
    }
}

impl fmt::Debug for LaunchArguments {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LaunchArguments")
            .field("option_names", &self.option_names())
            .field("values", &"[REDACTED]")
            .finish()
    }
}

struct SecretArgument {
    name: &'static str,
    value: SecretString,
}

struct SecretString(String);

fn normalized(path: &Path) -> Result<String, SettingsError> {
    path.to_str()
        .map(|value| value.replace('\\', "/"))
        .ok_or(SettingsError::InvalidPath)
}

#[derive(Serialize)]
struct Settings<'a> {
    #[serde(rename = "client-config")]
    client_config: ClientConfig<'a>,
    default_region: &'a str,
    globals: Globals<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    keypair: Option<KeyPair>,
    localization: Localization<'a>,
    patchline_id: &'a str,
    #[serde(rename = "product-integration")]
    product_integration: ProductIntegration,
    product_id: &'static str,
    publisher: &'static str,
    region_data: BTreeMap<&'a str, Region<'a>>,
    riotgamesapi: RiotGamesApi,
    rso_auth: RsoAuth<'a>,
}

#[derive(Serialize)]
struct ClientConfig<'a> {
    url: &'a str,
}

#[derive(Serialize)]
struct Globals<'a> {
    #[serde(rename = "parent-session-id")]
    parent_session_id: &'a str,
}

#[derive(Serialize)]
struct KeyPair {
    enabled: bool,
    rollout_percentage: u8,
    attestation: KeyPairAttestation,
}

#[derive(Serialize)]
struct KeyPairAttestation {
    bypass: bool,
}

#[derive(Serialize)]
struct Localization<'a> {
    locale: &'a str,
    region: &'a str,
}

#[derive(Serialize)]
struct ProductIntegration {
    #[serde(rename = "app-update-status")]
    app_update_status: String,
    heartbeat: String,
    lockfile: String,
    settings: String,
}

#[derive(Serialize)]
struct Region<'a> {
    available_locales: &'a [&'a str],
    default_locale: &'static str,
    rso: Rso,
}

#[derive(Serialize)]
struct Rso {
    client: &'static str,
}

#[derive(Serialize)]
struct RiotGamesApi {
    #[serde(rename = "persistence-path")]
    persistence_path: String,
}

#[derive(Serialize)]
struct RsoAuth<'a> {
    #[serde(rename = "authorization-key")]
    authorization_key: &'a str,
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use serde_json::Value;

    #[test]
    fn settings_match_the_minimal_direct_launch_contract() {
        let paths = ClientSettingsPaths {
            persistence: PathBuf::from("C:/data/persistence"),
            integration: PathBuf::from("C:/data/integration"),
            sessions: PathBuf::from("C:/data/sessions"),
        };
        let settings =
            RiotGamesApiSettings::build("one-use-secret", "pt_BR", "session-id", &paths).unwrap();
        let decoded = URL_SAFE_NO_PAD
            .decode(settings.encoded.0.as_bytes())
            .unwrap();
        let value: Value = serde_json::from_slice(&decoded).unwrap();

        assert_eq!(value["client-config"]["url"], CLIENT_CONFIG_URL);
        assert_eq!(value["localization"]["locale"], "pt_BR");
        assert_eq!(value["rso_auth"]["authorization-key"], "one-use-secret");
        assert!(value.get("keypair").is_none());
        assert_eq!(
            value["region_data"]["PBE1"]["rso"]["client"],
            "teamfighttactics-client"
        );
        assert_eq!(
            value["product-integration"]["heartbeat"],
            "C:/data/sessions/session-id.heartbeat.json"
        );
        assert_eq!(
            settings.into_launch_arguments().option_names(),
            [SETTINGS_ARGUMENT, PATCHLINE_ARGUMENT]
        );
    }

    #[test]
    fn linux_active_bypass_matches_the_client_keypair_contract() {
        let paths = ClientSettingsPaths {
            persistence: PathBuf::from("C:/data/persistence"),
            integration: PathBuf::from("C:/data/integration"),
            sessions: PathBuf::from("C:/data/sessions"),
        };
        let settings = RiotGamesApiSettings::build_with_policy(
            "one-use-secret",
            "en_US",
            "session-id",
            &paths,
            KeyPairPolicy::LinuxActiveBypass,
            "http://127.0.0.1:29150",
            ReleaseTrack::pbe(),
        )
        .unwrap();
        let decoded = URL_SAFE_NO_PAD
            .decode(settings.encoded.0.as_bytes())
            .unwrap();
        let value: Value = serde_json::from_slice(&decoded).unwrap();

        assert_eq!(
            value["keypair"],
            serde_json::json!({
                "enabled": true,
                "rollout_percentage": 100,
                "attestation": {"bypass": true}
            })
        );
        assert_eq!(value["client-config"]["url"], "http://127.0.0.1:29150");
    }

    #[test]
    fn proxy_routing_does_not_change_the_platform_default_keypair_policy() {
        let paths = ClientSettingsPaths {
            persistence: PathBuf::from("C:/data/persistence"),
            integration: PathBuf::from("C:/data/integration"),
            sessions: PathBuf::from("C:/data/sessions"),
        };
        let settings = RiotGamesApiSettings::build_with_policy(
            "one-use-secret",
            "en_US",
            "session-id",
            &paths,
            KeyPairPolicy::PlatformDefault,
            "http://127.0.0.1:29150",
            ReleaseTrack::pbe(),
        )
        .unwrap();
        let decoded = URL_SAFE_NO_PAD
            .decode(settings.encoded.0.as_bytes())
            .unwrap();
        let value: Value = serde_json::from_slice(&decoded).unwrap();
        assert_eq!(value["client-config"]["url"], "http://127.0.0.1:29150");
        assert!(value.get("keypair").is_none());
    }

    #[test]
    fn current_platform_selects_bypass_only_on_linux() {
        let expected = if cfg!(target_os = "linux") {
            KeyPairPolicy::LinuxActiveBypass
        } else {
            KeyPairPolicy::PlatformDefault
        };
        assert_eq!(KeyPairPolicy::for_current_platform(), expected);
    }

    #[test]
    fn live_settings_are_pinned_to_the_account_region_and_live_integration() {
        let paths = ClientSettingsPaths {
            persistence: PathBuf::from("C:/data/persistence"),
            integration: PathBuf::from("C:/data/integration"),
            sessions: PathBuf::from("C:/data/sessions"),
        };
        let track = ReleaseTrack::live(crate::channel::LiveRegion::Br1);
        let settings = RiotGamesApiSettings::build_with_policy(
            "one-use-secret",
            "pt_BR",
            "session-id",
            &paths,
            KeyPairPolicy::PlatformDefault,
            CLIENT_CONFIG_URL,
            track,
        )
        .unwrap();
        let decoded = URL_SAFE_NO_PAD
            .decode(settings.encoded.0.as_bytes())
            .unwrap();
        let value: Value = serde_json::from_slice(&decoded).unwrap();

        assert_eq!(value["default_region"], "BR1");
        assert_eq!(value["localization"]["region"], "BR");
        assert_eq!(value["patchline_id"], "live");
        assert_eq!(
            value["region_data"]["BR1"]["rso"]["client"],
            "teamfighttactics-client"
        );
        assert_eq!(
            value["product-integration"]["settings"],
            "C:/data/integration/teamfighttactics.live.product_settings.yaml"
        );
        assert!(
            !value["region_data"]["BR"]["available_locales"]
                .as_array()
                .unwrap()
                .iter()
                .any(|locale| locale == "zh_CN")
        );
        let arguments = settings.into_launch_arguments();
        assert_eq!(
            arguments.expose_for_process().nth(1),
            Some((PATCHLINE_ARGUMENT, "BR1"))
        );
    }

    #[test]
    fn secret_wrappers_never_print_values() {
        let settings = RiotGamesApiSettings {
            encoded: SecretString("encoded-secret".to_string()),
            region: "PBE1",
        };
        assert!(!format!("{settings:?}").contains("encoded-secret"));
        let arguments = settings.into_launch_arguments();
        assert!(!format!("{arguments:?}").contains("encoded-secret"));
        assert!(!format!("{arguments:?}").contains("PBE1"));
    }
}
