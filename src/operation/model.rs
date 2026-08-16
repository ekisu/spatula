use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use crate::auth::AccountIdentity;
use crate::error::LauncherError as OperationFailure;
use crate::updater::{HealthReport, LocalInstallInspection};

pub type OperationId = u64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OperationRequest {
    Inspect,
    Run,
    Ensure,
    Verify,
    Repair,
    Update,
    Launch,
    SignIn,
    ClearSignInData,
}

impl OperationRequest {
    pub fn label(self) -> &'static str {
        match self {
            Self::Inspect => "Inspect",
            Self::Run => "Run",
            Self::Ensure => "Ensure",
            Self::Verify => "Verify",
            Self::Repair => "Repair",
            Self::Update => "Update",
            Self::Launch => "Launch",
            Self::SignIn => "Sign in",
            Self::ClearSignInData => "Clear sign-in data",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OperationPhase {
    Idle,
    ResolvingTarget,
    ReconcilingInstallation,
    VerifyingInstallation,
    PreparingRuntime,
    AcquiringAuthorization,
    StartingClient,
    SupervisingStartup,
    ClearingSignInData,
    Ready,
    Completed,
    Cancelled,
    Rejected,
    Failed,
}

impl OperationPhase {
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "Waiting for an operation",
            Self::ResolvingTarget => "Resolving trusted target",
            Self::ReconcilingInstallation => "Reconciling installation",
            Self::VerifyingInstallation => "Verifying installation",
            Self::PreparingRuntime => "Preparing Linux runtime",
            Self::AcquiringAuthorization => "Waiting for browser authorization",
            Self::StartingClient => "Starting TFTClient",
            Self::SupervisingStartup => "Checking client readiness",
            Self::ClearingSignInData => "Clearing sign-in data",
            Self::Ready => "Client ready",
            Self::Completed => "Operation complete",
            Self::Cancelled => "Operation cancelled",
            Self::Rejected => "Operation refused",
            Self::Failed => "Operation failed",
        }
    }

    pub fn is_active(self) -> bool {
        matches!(
            self,
            Self::ResolvingTarget
                | Self::ReconcilingInstallation
                | Self::VerifyingInstallation
                | Self::PreparingRuntime
                | Self::AcquiringAuthorization
                | Self::StartingClient
                | Self::SupervisingStartup
                | Self::ClearingSignInData
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProgressStage {
    Inspect,
    Download,
    Materialize,
    Verify,
    VerifyArtifact,
    Extract,
    Configure,
    Bootstrap,
    Commit,
    Start,
    Supervise,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OperationProgress {
    pub stage: ProgressStage,
    pub completed: u64,
    pub total: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OperationOutcome {
    Completed,
    Cancelled,
    Failed(OperationFailure),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OperationSnapshot {
    pub operation_id: Option<OperationId>,
    pub request: Option<OperationRequest>,
    pub phase: OperationPhase,
    pub progress: Option<OperationProgress>,
    pub failure: Option<OperationFailure>,
    pub health: Option<HealthReport>,
    pub local_installation: Option<LocalInstallInspection>,
    pub current_release_version: Option<String>,
    pub account: Option<AccountIdentity>,
}

impl OperationSnapshot {
    pub const fn idle() -> Self {
        Self {
            operation_id: None,
            request: None,
            phase: OperationPhase::Idle,
            progress: None,
            failure: None,
            health: None,
            local_installation: None,
            current_release_version: None,
            account: None,
        }
    }

    pub const fn running(
        operation_id: OperationId,
        request: OperationRequest,
        phase: OperationPhase,
    ) -> Self {
        Self {
            operation_id: Some(operation_id),
            request: Some(request),
            phase,
            progress: None,
            failure: None,
            health: None,
            local_installation: None,
            current_release_version: None,
            account: None,
        }
    }

    pub const fn rejected(request: OperationRequest, failure: OperationFailure) -> Self {
        Self {
            operation_id: None,
            request: Some(request),
            phase: OperationPhase::Rejected,
            progress: None,
            failure: Some(failure),
            health: None,
            local_installation: None,
            current_release_version: None,
            account: None,
        }
    }

    pub const fn failed(
        operation_id: OperationId,
        request: OperationRequest,
        failure: OperationFailure,
    ) -> Self {
        Self {
            operation_id: Some(operation_id),
            request: Some(request),
            phase: OperationPhase::Failed,
            progress: None,
            failure: Some(failure),
            health: None,
            local_installation: None,
            current_release_version: None,
            account: None,
        }
    }

    pub const fn completed(
        operation_id: OperationId,
        request: OperationRequest,
        health: HealthReport,
    ) -> Self {
        Self {
            operation_id: Some(operation_id),
            request: Some(request),
            phase: OperationPhase::Completed,
            progress: None,
            failure: None,
            health: Some(health),
            local_installation: None,
            current_release_version: None,
            account: None,
        }
    }

    pub fn is_active(&self) -> bool {
        self.phase.is_active()
    }

    pub fn outcome(&self) -> Option<OperationOutcome> {
        match self.phase {
            OperationPhase::Completed | OperationPhase::Ready => Some(OperationOutcome::Completed),
            OperationPhase::Cancelled => Some(OperationOutcome::Cancelled),
            OperationPhase::Failed | OperationPhase::Rejected => {
                self.failure.clone().map(OperationOutcome::Failed)
            }
            OperationPhase::Idle
            | OperationPhase::ResolvingTarget
            | OperationPhase::ReconcilingInstallation
            | OperationPhase::VerifyingInstallation
            | OperationPhase::PreparingRuntime
            | OperationPhase::AcquiringAuthorization
            | OperationPhase::StartingClient
            | OperationPhase::SupervisingStartup
            | OperationPhase::ClearingSignInData => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct CancellationToken(Arc<AtomicBool>);

impl CancellationToken {
    pub fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

impl Default for CancellationToken {
    fn default() -> Self {
        Self::new()
    }
}
