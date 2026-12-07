use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TftChannel {
    Pbe,
    Live,
}

impl TftChannel {
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Pbe => "pbe",
            Self::Live => "live",
        }
    }

    pub const fn namespace(self) -> &'static str {
        match self {
            Self::Pbe => "keystone.products.teamfighttactics.patchlines.pbe",
            Self::Live => "keystone.products.teamfighttactics.patchlines.live",
        }
    }
}

impl fmt::Display for TftChannel {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.slug())
    }
}

impl FromStr for TftChannel {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.to_ascii_lowercase().as_str() {
            "pbe" => Ok(Self::Pbe),
            "live" => Ok(Self::Live),
            _ => Err(()),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum LiveRegion {
    #[serde(rename = "BR1")]
    Br1,
    #[serde(rename = "EUN1")]
    Eun1,
    #[serde(rename = "EUW1")]
    Euw1,
    #[serde(rename = "JP1")]
    Jp1,
    #[serde(rename = "KR")]
    Kr,
    #[serde(rename = "LA1")]
    La1,
    #[serde(rename = "LA2")]
    La2,
    #[serde(rename = "ME1")]
    Me1,
    #[serde(rename = "NA1")]
    Na1,
    #[serde(rename = "OC1")]
    Oc1,
    #[serde(rename = "RU")]
    Ru,
    #[serde(rename = "SG2")]
    Sg2,
    #[serde(rename = "TR1")]
    Tr1,
    #[serde(rename = "TW2")]
    Tw2,
    #[serde(rename = "VN2")]
    Vn2,
}

impl LiveRegion {
    pub const fn id(self) -> &'static str {
        match self {
            Self::Br1 => "BR1",
            Self::Eun1 => "EUN1",
            Self::Euw1 => "EUW1",
            Self::Jp1 => "JP1",
            Self::Kr => "KR",
            Self::La1 => "LA1",
            Self::La2 => "LA2",
            Self::Me1 => "ME1",
            Self::Na1 => "NA1",
            Self::Oc1 => "OC1",
            Self::Ru => "RU",
            Self::Sg2 => "SG2",
            Self::Tr1 => "TR1",
            Self::Tw2 => "TW2",
            Self::Vn2 => "VN2",
        }
    }

    pub const fn routing_id(self) -> &'static str {
        match self {
            Self::Br1 => "BR",
            Self::Eun1 => "EUNE",
            Self::Euw1 => "EUW",
            Self::Jp1 => "JP",
            Self::Na1 => "NA",
            Self::Tr1 => "TR",
            Self::Kr
            | Self::La1
            | Self::La2
            | Self::Me1
            | Self::Oc1
            | Self::Ru
            | Self::Sg2
            | Self::Tw2
            | Self::Vn2 => self.id(),
        }
    }
}

impl fmt::Display for LiveRegion {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.id())
    }
}

impl FromStr for LiveRegion {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.to_ascii_uppercase().as_str() {
            "BR1" => Ok(Self::Br1),
            "EUN1" => Ok(Self::Eun1),
            "EUW1" => Ok(Self::Euw1),
            "JP1" => Ok(Self::Jp1),
            "KR" => Ok(Self::Kr),
            "LA1" => Ok(Self::La1),
            "LA2" => Ok(Self::La2),
            "ME1" => Ok(Self::Me1),
            "NA1" => Ok(Self::Na1),
            "OC1" => Ok(Self::Oc1),
            "RU" => Ok(Self::Ru),
            "SG2" => Ok(Self::Sg2),
            "TR1" => Ok(Self::Tr1),
            "TW2" => Ok(Self::Tw2),
            "VN2" => Ok(Self::Vn2),
            _ => Err(()),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReleaseTrack {
    channel: TftChannel,
    live_region: Option<LiveRegion>,
}

impl ReleaseTrack {
    pub const fn pbe() -> Self {
        Self {
            channel: TftChannel::Pbe,
            live_region: None,
        }
    }

    pub const fn live(region: LiveRegion) -> Self {
        Self {
            channel: TftChannel::Live,
            live_region: Some(region),
        }
    }

    pub const fn channel(self) -> TftChannel {
        self.channel
    }

    pub const fn live_region(self) -> Option<LiveRegion> {
        self.live_region
    }

    pub const fn configuration_id(self) -> &'static str {
        match self.live_region {
            Some(region) => region.id(),
            None => "global",
        }
    }

    pub const fn routing_id(self) -> &'static str {
        match self.live_region {
            Some(region) => region.routing_id(),
            None => "PBE",
        }
    }

    pub const fn launch_platform_id(self) -> &'static str {
        match self.live_region {
            Some(region) => region.id(),
            None => "PBE1",
        }
    }

    pub fn version_set(self) -> String {
        match self.live_region {
            Some(region) => format!("live-{region}"),
            None => "pbe-global".to_owned(),
        }
    }

    pub fn from_state(patchline: &str, version_set: Option<&str>) -> Option<Self> {
        match (patchline, version_set) {
            ("pbe", None | Some("pbe-global")) => Some(Self::pbe()),
            ("live", Some(version_set)) => version_set
                .strip_prefix("live-")
                .and_then(|region| region.parse().ok())
                .map(Self::live),
            _ => None,
        }
    }
}
