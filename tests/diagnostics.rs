use spatula::config::PREFERENCES_SCHEMA_VERSION;
use spatula::diagnostics::{
    Architecture, DiagnosticEvent, DiagnosticInput, InstallationStatus, MAX_DIAGNOSTIC_EVENTS,
    Platform, generate,
};
use spatula::error::{FailureCode, LauncherError};

#[test]
fn output_contains_only_stable_allowlisted_fields() {
    let input = DiagnosticInput::new(
        Platform::Linux,
        Architecture::X86_64,
        PREFERENCES_SCHEMA_VERSION,
        [
            DiagnosticEvent::InstallationChecked(InstallationStatus::Damaged),
            DiagnosticEvent::OperationFailed(LauncherError::of(FailureCode::RetryableNetwork)),
            DiagnosticEvent::OperationCancelled,
        ],
    );

    assert_eq!(
        generate(&input),
        concat!(
            "spatula-diagnostics-v1\n",
            "platform=linux\n",
            "architecture=x86_64\n",
            "preferences_schema_version=1\n",
            "event=installation_checked:damaged\n",
            "event=operation_failed:retryable_network\n",
            "event=operation_cancelled\n",
        )
    );
}

#[test]
fn event_collection_is_bounded() {
    let input = DiagnosticInput::new(
        Platform::Windows,
        Architecture::Aarch64,
        PREFERENCES_SCHEMA_VERSION,
        std::iter::repeat_n(
            DiagnosticEvent::OperationFailed(LauncherError::of(FailureCode::Startup)),
            MAX_DIAGNOSTIC_EVENTS + 10,
        ),
    );

    assert_eq!(input.events().len(), MAX_DIAGNOSTIC_EVENTS);
    assert_eq!(
        generate(&input).matches("event=").count(),
        MAX_DIAGNOSTIC_EVENTS
    );
}

#[test]
fn diagnostics_cannot_retain_secret_bearing_text() {
    let errors = [
        LauncherError::of(FailureCode::Cancelled),
        LauncherError::of(FailureCode::RetryableNetwork),
        LauncherError::of(FailureCode::UntrustedRelease),
        LauncherError::of(FailureCode::ForeignInstall),
        LauncherError::of(FailureCode::UnsafePath),
        LauncherError::of(FailureCode::InsufficientSpace),
        LauncherError::of(FailureCode::UnresolvedTransaction),
        LauncherError::of(FailureCode::Authentication),
        LauncherError::of(FailureCode::Filesystem),
        LauncherError::of(FailureCode::MissingPrerequisite),
        LauncherError::of(FailureCode::RuntimeUnavailable),
        LauncherError::of(FailureCode::ProcessConflict),
        LauncherError::of(FailureCode::Startup),
    ];
    let report = generate(&DiagnosticInput::new(
        Platform::Linux,
        Architecture::X86_64,
        PREFERENCES_SCHEMA_VERSION,
        errors.map(DiagnosticEvent::OperationFailed),
    ));

    for forbidden in [
        "authorization_code",
        "access_token",
        "client_secret",
        "http://localhost/redirect",
        "--launch-product",
        "Cookies",
        "/home/private",
        "\\Users\\private",
    ] {
        assert!(
            !report.contains(forbidden),
            "retained forbidden value: {forbidden}"
        );
    }
    assert_eq!(report.matches("authentication_failure").count(), 1);
}
