use std::fmt::Write;

use crate::error::LauncherError;

pub const DIAGNOSTICS_SCHEMA_VERSION: u32 = 1;
pub const MAX_DIAGNOSTIC_EVENTS: usize = 64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Platform {
    Windows,
    Linux,
}

impl Platform {
    fn as_str(self) -> &'static str {
        match self {
            Self::Windows => "windows",
            Self::Linux => "linux",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Architecture {
    X86_64,
    Aarch64,
}

impl Architecture {
    fn as_str(self) -> &'static str {
        match self {
            Self::X86_64 => "x86_64",
            Self::Aarch64 => "aarch64",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InstallationStatus {
    Absent,
    Current,
    Outdated,
    Damaged,
    Interrupted,
    Foreign,
}

impl InstallationStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::Foreign => "foreign",
            Self::Interrupted => "interrupted",
            Self::Current => "current",
            Self::Outdated => "outdated",
            Self::Damaged => "damaged",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DiagnosticEvent {
    InstallationChecked(InstallationStatus),
    OperationFailed(LauncherError),
    OperationCancelled,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiagnosticInput {
    platform: Platform,
    architecture: Architecture,
    preferences_schema_version: u32,
    events: Vec<DiagnosticEvent>,
}

impl DiagnosticInput {
    pub fn new(
        platform: Platform,
        architecture: Architecture,
        preferences_schema_version: u32,
        events: impl IntoIterator<Item = DiagnosticEvent>,
    ) -> Self {
        Self {
            platform,
            architecture,
            preferences_schema_version,
            events: events.into_iter().take(MAX_DIAGNOSTIC_EVENTS).collect(),
        }
    }

    pub fn events(&self) -> &[DiagnosticEvent] {
        &self.events
    }
}

pub fn generate(input: &DiagnosticInput) -> String {
    let mut output = String::new();
    writeln!(output, "spatula-diagnostics-v{DIAGNOSTICS_SCHEMA_VERSION}").unwrap();
    writeln!(output, "platform={}", input.platform.as_str()).unwrap();
    writeln!(output, "architecture={}", input.architecture.as_str()).unwrap();
    writeln!(
        output,
        "preferences_schema_version={}",
        input.preferences_schema_version
    )
    .unwrap();

    for event in &input.events {
        match event {
            DiagnosticEvent::InstallationChecked(health) => {
                writeln!(output, "event=installation_checked:{}", health.as_str()).unwrap();
            }
            DiagnosticEvent::OperationFailed(error) => {
                writeln!(output, "event=operation_failed:{}", error.code()).unwrap();
            }
            DiagnosticEvent::OperationCancelled => {
                writeln!(output, "event=operation_cancelled").unwrap();
            }
        }
    }

    output
}
