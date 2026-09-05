use crate::channel::{ReleaseTrack, TftChannel};
use crate::error::FailureCode;
use crate::operation::{OperationPhase, OperationRequest, OperationSnapshot};
use crate::updater::{InstallationHealth, LocalInstallInspection, LocalInstallStatus};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UpdateCheckStatus {
    Idle,
    Checking,
    Current,
    UpdateAvailable,
    Offline,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChannelState {
    Unknown,
    Absent,
    Installed,
    Current,
    Outdated,
    Damaged,
    Interrupted,
    Foreign,
    Checking,
    Offline,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChannelStatus {
    pub update_check: UpdateCheckStatus,
    pub state: ChannelState,
    pub installed_version: Option<String>,
    pub current_version: Option<String>,
}

impl ChannelStatus {
    pub fn pbe(
        local: Option<&LocalInstallInspection>,
        health: Option<InstallationHealth>,
        update_check: UpdateCheckStatus,
        current_version: Option<String>,
    ) -> Self {
        let state = derive_channel_state(local.map(|value| value.status), health, update_check);
        Self {
            update_check,
            state,
            installed_version: local.and_then(|value| value.installed_release_version.clone()),
            current_version,
        }
    }

    pub fn action_label(&self) -> &'static str {
        self.action_label_for(TftChannel::Pbe)
    }

    pub fn action_label_for(&self, _channel: TftChannel) -> &'static str {
        match self.state {
            ChannelState::Unknown | ChannelState::Installed => "Check for updates",
            ChannelState::Absent => "Install",
            ChannelState::Current => "Play",
            ChannelState::Outdated => "Update",
            ChannelState::Damaged => "Repair",
            ChannelState::Interrupted => "Resume repair",
            ChannelState::Foreign => "Choose another folder",
            ChannelState::Checking => "Checking...",
            ChannelState::Offline => "Retry",
        }
    }

    pub fn state_label(&self) -> &'static str {
        match self.state {
            ChannelState::Unknown => "Not checked",
            ChannelState::Absent => "Not installed",
            ChannelState::Installed => "Installed, not checked",
            ChannelState::Current => "Current",
            ChannelState::Outdated => "Update available",
            ChannelState::Damaged => "Damaged",
            ChannelState::Interrupted => "Update interrupted",
            ChannelState::Foreign => "Not managed by Spatula",
            ChannelState::Checking => "Checking for updates",
            ChannelState::Offline => "Offline",
        }
    }

    pub fn primary_request(&self) -> Option<OperationRequest> {
        self.primary_request_for(TftChannel::Pbe)
    }

    pub fn primary_request_for(&self, _channel: TftChannel) -> Option<OperationRequest> {
        match self.state {
            ChannelState::Absent
            | ChannelState::Current
            | ChannelState::Outdated
            | ChannelState::Damaged
            | ChannelState::Interrupted => Some(OperationRequest::Run),
            ChannelState::Unknown | ChannelState::Installed | ChannelState::Offline => {
                Some(OperationRequest::Inspect)
            }
            ChannelState::Foreign | ChannelState::Checking => None,
        }
    }
}

fn derive_channel_state(
    local: Option<LocalInstallStatus>,
    health: Option<InstallationHealth>,
    update_check: UpdateCheckStatus,
) -> ChannelState {
    match local {
        Some(LocalInstallStatus::Interrupted) => return ChannelState::Interrupted,
        Some(LocalInstallStatus::Foreign) => return ChannelState::Foreign,
        _ => {}
    }
    if update_check == UpdateCheckStatus::Checking {
        return ChannelState::Checking;
    }
    if update_check == UpdateCheckStatus::Offline {
        return ChannelState::Offline;
    }
    match health {
        Some(InstallationHealth::Absent) => ChannelState::Absent,
        Some(InstallationHealth::Current) => ChannelState::Current,
        Some(InstallationHealth::Outdated) => ChannelState::Outdated,
        Some(InstallationHealth::Damaged) => ChannelState::Damaged,
        Some(InstallationHealth::Interrupted) => ChannelState::Interrupted,
        Some(InstallationHealth::Foreign) => ChannelState::Foreign,
        None => match local {
            Some(LocalInstallStatus::Absent) => ChannelState::Absent,
            Some(LocalInstallStatus::Owned) => ChannelState::Installed,
            Some(LocalInstallStatus::Foreign) => ChannelState::Foreign,
            Some(LocalInstallStatus::Interrupted) => ChannelState::Interrupted,
            None => ChannelState::Unknown,
        },
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClientStatus {
    NotConfigured,
    Working,
    Ready,
    NeedsAttention,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AppModel {
    pub client_status: ClientStatus,
    pub track: ReleaseTrack,
    pub channel: ChannelStatus,
    pub operation: OperationSnapshot,
}

impl AppModel {
    pub fn from_snapshot(operation: OperationSnapshot) -> Self {
        Self::from_snapshot_for(operation, ReleaseTrack::pbe())
    }

    pub fn from_snapshot_for(operation: OperationSnapshot, track: ReleaseTrack) -> Self {
        let update_check = match (
            operation.request,
            operation.phase,
            operation.failure.as_ref(),
        ) {
            (Some(OperationRequest::Inspect), phase, _) if phase.is_active() => {
                UpdateCheckStatus::Checking
            }
            (Some(OperationRequest::Inspect), OperationPhase::Failed, Some(failure))
                if failure.classification() == FailureCode::RetryableNetwork =>
            {
                UpdateCheckStatus::Offline
            }
            (_, _, _)
                if operation.health.as_ref().is_some_and(|health| {
                    health.classification == InstallationHealth::Outdated
                }) =>
            {
                UpdateCheckStatus::UpdateAvailable
            }
            (_, _, _) if operation.health.is_some() => UpdateCheckStatus::Current,
            _ => UpdateCheckStatus::Idle,
        };
        let channel = ChannelStatus::pbe(
            operation.local_installation.as_ref(),
            operation
                .health
                .as_ref()
                .map(|health| health.classification),
            update_check,
            operation.current_release_version.clone(),
        );
        let client_status = if operation.phase.is_active() {
            ClientStatus::Working
        } else {
            match channel.state {
                ChannelState::Current => ClientStatus::Ready,
                ChannelState::Unknown | ChannelState::Absent | ChannelState::Installed => {
                    ClientStatus::NotConfigured
                }
                ChannelState::Checking => ClientStatus::Working,
                ChannelState::Outdated
                | ChannelState::Damaged
                | ChannelState::Interrupted
                | ChannelState::Foreign
                | ChannelState::Offline => ClientStatus::NeedsAttention,
            }
        };

        Self {
            client_status,
            track,
            channel,
            operation,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::LauncherError;

    fn local(status: LocalInstallStatus) -> LocalInstallInspection {
        LocalInstallInspection {
            status,
            installed_release_version: (status == LocalInstallStatus::Owned)
                .then(|| "rls-installed".to_owned()),
        }
    }

    #[test]
    fn channel_state_table_never_treats_unknown_health_as_current() {
        let cases = [
            (
                LocalInstallStatus::Absent,
                UpdateCheckStatus::Idle,
                ChannelState::Absent,
                "Install",
            ),
            (
                LocalInstallStatus::Owned,
                UpdateCheckStatus::Idle,
                ChannelState::Installed,
                "Check for updates",
            ),
            (
                LocalInstallStatus::Owned,
                UpdateCheckStatus::Checking,
                ChannelState::Checking,
                "Checking...",
            ),
            (
                LocalInstallStatus::Owned,
                UpdateCheckStatus::Offline,
                ChannelState::Offline,
                "Retry",
            ),
            (
                LocalInstallStatus::Interrupted,
                UpdateCheckStatus::Idle,
                ChannelState::Interrupted,
                "Resume repair",
            ),
            (
                LocalInstallStatus::Foreign,
                UpdateCheckStatus::Idle,
                ChannelState::Foreign,
                "Choose another folder",
            ),
        ];
        for (local, check, expected, action) in cases {
            let status = ChannelStatus::pbe(Some(&self::local(local)), None, check, None);
            assert_eq!(status.state, expected);
            assert_eq!(status.action_label(), action);
        }
    }

    #[test]
    fn target_aware_health_has_distinct_actions() {
        for (health, expected, action) in [
            (InstallationHealth::Current, ChannelState::Current, "Play"),
            (
                InstallationHealth::Outdated,
                ChannelState::Outdated,
                "Update",
            ),
            (InstallationHealth::Damaged, ChannelState::Damaged, "Repair"),
        ] {
            let status = ChannelStatus::pbe(
                Some(&local(LocalInstallStatus::Owned)),
                Some(health),
                UpdateCheckStatus::Current,
                Some("rls-current".to_owned()),
            );
            assert_eq!(status.state, expected);
            assert_eq!(status.action_label(), action);
        }
    }

    #[test]
    fn offline_snapshot_preserves_the_local_version_without_becoming_ready() {
        let mut snapshot = OperationSnapshot::failed(
            7,
            OperationRequest::Inspect,
            LauncherError::of(FailureCode::RetryableNetwork),
        );
        snapshot.local_installation = Some(local(LocalInstallStatus::Owned));
        let model = AppModel::from_snapshot(snapshot);
        assert_eq!(model.channel.state, ChannelState::Offline);
        assert_eq!(
            model.channel.installed_version.as_deref(),
            Some("rls-installed")
        );
        assert_ne!(model.client_status, ClientStatus::Ready);
    }

    #[test]
    fn primary_requests_follow_channel_safety_policy() {
        for (state, expected) in [
            (ChannelState::Absent, Some(OperationRequest::Run)),
            (ChannelState::Current, Some(OperationRequest::Run)),
            (ChannelState::Outdated, Some(OperationRequest::Run)),
            (ChannelState::Damaged, Some(OperationRequest::Run)),
            (ChannelState::Interrupted, Some(OperationRequest::Run)),
            (ChannelState::Installed, Some(OperationRequest::Inspect)),
            (ChannelState::Unknown, Some(OperationRequest::Inspect)),
            (ChannelState::Offline, Some(OperationRequest::Inspect)),
            (ChannelState::Foreign, None),
            (ChannelState::Checking, None),
        ] {
            let mut status = ChannelStatus::pbe(None, None, UpdateCheckStatus::Idle, None);
            status.state = state;
            assert_eq!(status.primary_request(), expected);
        }
    }

    #[test]
    fn live_uses_the_same_reconcile_and_launch_route_after_region_confirmation() {
        let mut status = ChannelStatus::pbe(None, None, UpdateCheckStatus::Idle, None);
        for (state, expected) in [
            (ChannelState::Absent, Some(OperationRequest::Run)),
            (ChannelState::Outdated, Some(OperationRequest::Run)),
            (ChannelState::Damaged, Some(OperationRequest::Run)),
            (ChannelState::Interrupted, Some(OperationRequest::Run)),
            (ChannelState::Current, Some(OperationRequest::Run)),
        ] {
            status.state = state;
            assert_eq!(status.primary_request_for(TftChannel::Live), expected);
        }
    }
}
