use std::sync::Arc;

use thiserror::Error;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryAction {
    None,
    Retry,
    ChooseManagedRoot,
    FreeSpace,
    RecoverInstallation,
    SignInAgain,
    CheckFilesystem,
    InstallPrerequisite,
    CloseConflictingProcess,
    RestartClient,
}

/// Stable actionable classification of a launcher failure.
///
/// The UI switches on this to choose the recovery action and the plain-language
/// description. A failure also carries an optional captured source and context
/// notes; this enum is deliberately `Copy` and holds no inner error so the
/// classification itself can be compared and stored cheaply.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Error)]
pub enum FailureCode {
    #[error("The operation was cancelled.")]
    Cancelled,
    #[error("The release service could not be reached. Try again.")]
    RetryableNetwork,
    #[error("The release could not be authenticated.")]
    UntrustedRelease,
    #[error("The selected installation is not launcher-managed.")]
    ForeignInstall,
    #[error("The selected path is not safe to manage.")]
    UnsafePath,
    #[error("There is not enough free space for this operation.")]
    InsufficientSpace,
    #[error("An unfinished install transaction needs recovery.")]
    UnresolvedTransaction,
    #[error("Browser authorization was not completed.")]
    Authentication,
    #[error("The managed installation could not be inspected.")]
    Filesystem,
    #[error("The launcher services are not configured yet.")]
    MissingPrerequisite,
    #[error("The client runtime is not available.")]
    RuntimeUnavailable,
    #[error("A systemd user session is required to run TFT on Linux.")]
    SessionTrackingUnavailable,
    #[error("Another launcher operation is already running.")]
    ProcessConflict,
    #[error("The managed installation is not current.")]
    InstallationNotCurrent,
    #[error("The client could not start.")]
    Startup,
}

impl FailureCode {
    pub fn code(self) -> &'static str {
        match self {
            Self::Cancelled => "cancelled",
            Self::RetryableNetwork => "retryable_network",
            Self::UntrustedRelease => "untrusted_release",
            Self::ForeignInstall => "foreign_install",
            Self::UnsafePath => "unsafe_path",
            Self::InsufficientSpace => "insufficient_space",
            Self::UnresolvedTransaction => "unresolved_transaction",
            Self::Authentication => "authentication_failure",
            Self::Filesystem => "filesystem_failure",
            Self::MissingPrerequisite => "missing_prerequisite",
            Self::RuntimeUnavailable => "runtime_unavailable",
            Self::SessionTrackingUnavailable => "session_tracking_unavailable",
            Self::ProcessConflict => "process_conflict",
            Self::InstallationNotCurrent => "installation_not_current",
            Self::Startup => "startup_failure",
        }
    }

    pub fn recovery_action(self) -> RecoveryAction {
        match self {
            Self::Cancelled => RecoveryAction::None,
            Self::RetryableNetwork => RecoveryAction::Retry,
            Self::UntrustedRelease => RecoveryAction::Retry,
            Self::ForeignInstall | Self::UnsafePath => RecoveryAction::ChooseManagedRoot,
            Self::InsufficientSpace => RecoveryAction::FreeSpace,
            Self::UnresolvedTransaction => RecoveryAction::RecoverInstallation,
            Self::Authentication => RecoveryAction::SignInAgain,
            Self::Filesystem => RecoveryAction::CheckFilesystem,
            Self::MissingPrerequisite => RecoveryAction::InstallPrerequisite,
            Self::RuntimeUnavailable | Self::SessionTrackingUnavailable => {
                RecoveryAction::InstallPrerequisite
            }
            Self::ProcessConflict => RecoveryAction::CloseConflictingProcess,
            Self::InstallationNotCurrent => RecoveryAction::RecoverInstallation,
            Self::Startup => RecoveryAction::RestartClient,
        }
    }

    pub fn recovery_guidance(self) -> &'static str {
        match self.recovery_action() {
            RecoveryAction::None => "No action is required.",
            RecoveryAction::Retry => "Try the operation again.",
            RecoveryAction::ChooseManagedRoot => "Choose a separate launcher-managed folder.",
            RecoveryAction::FreeSpace => "Free space on the selected drive and try again.",
            RecoveryAction::RecoverInstallation => "Run repair before starting the client.",
            RecoveryAction::SignInAgain => "Start sign-in again.",
            RecoveryAction::CheckFilesystem => "Check access to the managed folder and try again.",
            RecoveryAction::InstallPrerequisite => {
                "Install or configure the required launcher service."
            }
            RecoveryAction::CloseConflictingProcess => {
                "Close the conflicting launcher or client process and try again."
            }
            RecoveryAction::RestartClient => "Close the client and try starting it again.",
        }
    }
}

/// A launcher failure: an actionable [`FailureCode`] plus the inner error and
/// context notes captured while the failure crossed module boundaries.
///
/// The classification drives the UI (`recovery_action` and the `Display`
/// description); the source and notes are diagnostic detail for the log and
/// support reporting. Equality compares only the classification, so code that
/// switches on the failure kind keeps working regardless of captured detail.
#[derive(Clone, Debug, Error)]
#[error("{code}")]
pub struct LauncherError {
    code: FailureCode,
    #[source]
    source: Option<Arc<dyn std::error::Error + Send + Sync>>,
    notes: Vec<String>,
}

impl LauncherError {
    pub fn of(code: FailureCode) -> Self {
        Self {
            code,
            source: None,
            notes: Vec::new(),
        }
    }

    pub fn classification(&self) -> FailureCode {
        self.code
    }

    pub fn code(&self) -> &'static str {
        self.code.code()
    }

    pub fn recovery_action(&self) -> RecoveryAction {
        self.code.recovery_action()
    }

    pub fn recovery_guidance(&self) -> &'static str {
        self.code.recovery_guidance()
    }

    /// Attach the inner error that caused this failure.
    pub fn caused_by(mut self, source: impl std::error::Error + Send + Sync + 'static) -> Self {
        self.source = Some(Arc::new(source));
        self
    }

    /// Attach a human-readable note describing where the failure occurred.
    pub fn note(mut self, note: impl Into<String>) -> Self {
        self.notes.push(note.into());
        self
    }

    /// The full diagnostic text: description, context notes, and the captured
    /// source chain, each on its own indented line.
    pub fn chain(&self) -> String {
        let mut output = self.code.to_string();
        for note in &self.notes {
            output.push_str(&format!("\n  {note}"));
        }
        let mut current = self
            .source
            .as_ref()
            .map(|source| source.as_ref() as &(dyn std::error::Error + 'static));
        while let Some(error) = current {
            output.push_str(&format!("\n  caused by: {error}"));
            current = error.source();
        }
        output
    }
}

impl PartialEq for LauncherError {
    fn eq(&self, other: &Self) -> bool {
        self.code == other.code
    }
}

impl Eq for LauncherError {}

impl From<FailureCode> for LauncherError {
    fn from(code: FailureCode) -> Self {
        Self::of(code)
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::*;

    #[test]
    fn failure_chain_includes_notes_and_the_source_chain() {
        let failure = LauncherError::of(FailureCode::Filesystem)
            .note("verifying managed root /tmp/root")
            .caused_by(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "permission denied",
            ));
        let chain = failure.chain();
        assert!(chain.contains("could not be inspected"));
        assert!(chain.contains("verifying managed root /tmp/root"));
        assert!(chain.contains("caused by: permission denied"));
    }

    #[test]
    fn failure_without_detail_has_a_flat_chain() {
        assert_eq!(
            LauncherError::of(FailureCode::Cancelled).chain(),
            "The operation was cancelled."
        );
    }

    #[test]
    fn equality_compares_the_classification_only() {
        let plain = LauncherError::of(FailureCode::Filesystem);
        let detailed = LauncherError::of(FailureCode::Filesystem)
            .note("a note")
            .caused_by(io::Error::new(io::ErrorKind::PermissionDenied, "denied"));
        assert_eq!(plain, detailed);
        assert_ne!(plain, LauncherError::of(FailureCode::UnsafePath));
    }

    #[test]
    fn conversion_from_code_preserves_classification() {
        let failure: LauncherError = FailureCode::RetryableNetwork.into();
        assert_eq!(failure.classification(), FailureCode::RetryableNetwork);
        assert_eq!(failure.code(), "retryable_network");
        assert_eq!(failure.recovery_action(), RecoveryAction::Retry);
    }

    #[test]
    fn source_is_exposed_to_the_error_trait() {
        let failure = LauncherError::of(FailureCode::Filesystem)
            .caused_by(io::Error::new(io::ErrorKind::PermissionDenied, "denied"));
        let source = std::error::Error::source(&failure);
        assert!(source.is_some());
        assert_eq!(source.unwrap().to_string(), "denied");
    }
}
