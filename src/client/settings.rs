use std::fmt;
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Serialize;

pub const SUPPORTED_PBE_LOCALES: [&str; 20] = [
    "ar_AE", "cs_CZ", "de_DE", "en_US", "es_ES", "es_MX", "fr_FR", "hu_HU", "it_IT", "ja_JP",
    "ko_KR", "pl_PL", "pt_BR", "ru_RU", "th_TH", "tr_TR", "vi_VN", "zh_CN", "zh_MY", "zh_TW",
];

const CLIENT_CONFIG_URL: &str = "https://clientconfig.rpg.riotgames.com";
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
    #[error("The selected locale is not supported by TFT PBE.")]
    UnsupportedLocale,
    #[error("A client integration path cannot be represented safely.")]
    InvalidPath,
    #[error("The client launch settings could not be created.")]
    Serialization,
}

pub struct RiotGamesApiSettings(SecretString);

impl RiotGamesApiSettings {
    pub fn build(
        authorization_key: &str,
        locale: &str,
        parent_session_id: &str,
        paths: &ClientSettingsPaths,
    ) -> Result<Self, SettingsError> {
        if !SUPPORTED_PBE_LOCALES.contains(&locale) {
            return Err(SettingsError::UnsupportedLocale);
        }

        let heartbeat = paths
            .sessions
            .join(format!("{parent_session_id}.heartbeat.json"));
        let integration = ProductIntegration {
            app_update_status: normalized(
                &paths
                    .integration
                    .join("teamfighttactics.pbe.update-status.json"),
            )?,
            heartbeat: normalized(&heartbeat)?,
            lockfile: normalized(&paths.integration.join("teamfighttactics.pbe.lockfile"))?,
            settings: normalized(
                &paths
                    .integration
                    .join("teamfighttactics.pbe.product_settings.yaml"),
            )?,
        };
        let available_locales = SUPPORTED_PBE_LOCALES.to_vec();
        let settings = Settings {
            client_config: ClientConfig {
                url: CLIENT_CONFIG_URL,
            },
            default_region: "PBE1",
            globals: Globals { parent_session_id },
            localization: Localization {
                locale,
                region: "PBE",
            },
            patchline_id: "pbe",
            product_integration: integration,
            product_id: "teamfighttactics",
            publisher: "riot",
            region_data: RegionData {
                pbe: Region {
                    available_locales: &available_locales,
                    default_locale: "en_US",
                    rso: Rso {
                        client: "teamfighttactics-client",
                    },
                },
                pbe1: Region {
                    available_locales: &["en_US"],
                    default_locale: "en_US",
                    rso: Rso {
                        client: "teamfighttactics-client",
                    },
                },
            },
            riotgamesapi: RiotGamesApi {
                persistence_path: normalized(&paths.persistence)?,
            },
            rso_auth: RsoAuth { authorization_key },
        };
        let json = serde_json::to_vec(&settings).map_err(|_| SettingsError::Serialization)?;
        Ok(Self(SecretString(URL_SAFE_NO_PAD.encode(json))))
    }

    pub fn into_launch_arguments(self) -> LaunchArguments {
        LaunchArguments {
            values: [
                SecretArgument {
                    name: SETTINGS_ARGUMENT,
                    value: self.0,
                },
                SecretArgument {
                    name: PATCHLINE_ARGUMENT,
                    value: SecretString("PBE1".to_string()),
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
    client_config: ClientConfig,
    default_region: &'static str,
    globals: Globals<'a>,
    localization: Localization<'a>,
    patchline_id: &'static str,
    #[serde(rename = "product-integration")]
    product_integration: ProductIntegration,
    product_id: &'static str,
    publisher: &'static str,
    region_data: RegionData<'a>,
    riotgamesapi: RiotGamesApi,
    rso_auth: RsoAuth<'a>,
}

#[derive(Serialize)]
struct ClientConfig {
    url: &'static str,
}

#[derive(Serialize)]
struct Globals<'a> {
    #[serde(rename = "parent-session-id")]
    parent_session_id: &'a str,
}

#[derive(Serialize)]
struct Localization<'a> {
    locale: &'a str,
    region: &'static str,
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
struct RegionData<'a> {
    #[serde(rename = "PBE")]
    pbe: Region<'a>,
    #[serde(rename = "PBE1")]
    pbe1: Region<'a>,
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
        let decoded = URL_SAFE_NO_PAD.decode(settings.0.0.as_bytes()).unwrap();
        let value: Value = serde_json::from_slice(&decoded).unwrap();

        assert_eq!(value["client-config"]["url"], CLIENT_CONFIG_URL);
        assert_eq!(value["localization"]["locale"], "pt_BR");
        assert_eq!(value["rso_auth"]["authorization-key"], "one-use-secret");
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
    fn secret_wrappers_never_print_values() {
        let settings = RiotGamesApiSettings(SecretString("encoded-secret".to_string()));
        assert!(!format!("{settings:?}").contains("encoded-secret"));
        let arguments = settings.into_launch_arguments();
        assert!(!format!("{arguments:?}").contains("encoded-secret"));
        assert!(!format!("{arguments:?}").contains("PBE1"));
    }
}
