//! Trusted release installation, verification, and transactional update.
//!
//! Owns the fail-closed pipeline that turns a pinned Riot publishing endpoint
//! into a verified, installable client generation: release discovery, RMAN/RBUN
//! signature and content verification, the verification cache, health
//! classification, and the journaled reconcile that stages, verifies, promotes,
//! and commits generations. The algorithm and invariants are documented in
//! `docs/updater-internals.md`; entry points are `Updater` and
//! `ReleaseInspector`.

mod health;
mod model;
mod parsing;
mod paths;
mod state;
mod transaction;
mod verification_cache;

use std::fs;
use std::path::Path;
use std::sync::Arc;

use crate::channel::ReleaseTrack;
use crate::config::LauncherPaths;
use crate::error::{FailureCode, LauncherError};
use crate::operation::{CancellationToken, OperationProgress};

pub use model::{
    Chunk, HealthReport, InstallationHealth, LocalInstallInspection, LocalInstallStatus,
    ManagedFile, TrustedTarget, UpdatePlan,
};
pub use parsing::{
    Artifact, AuthenticatedManifest, Bundle, ManifestAuthenticator, ManifestFile, MetadataResponse,
    PinnedRmanKey, PublicMetadataSource, PublicPolicy, Release, ReleaseInspector, RmanChunk,
    decode_chunk, parse_rman, parse_rman_for_target, resolve_artifact, resolve_artifact_for,
    resolve_release, select_target, select_target_for, sieve_url, sieve_url_for, validate_bundle,
    validate_bundle_file,
};
pub use paths::validate_managed_paths;
pub use transaction::{ContentSource, RangeResponse, ReconcileTimings, SpaceProbe, SystemSpace};

pub fn inspect_local_install(root: &Path) -> Result<LocalInstallInspection, LauncherError> {
    inspect_local_install_for(root, ReleaseTrack::pbe())
}

pub fn inspect_local_install_for(
    root: &Path,
    track: ReleaseTrack,
) -> Result<LocalInstallInspection, LauncherError> {
    let interrupted = transaction::has_journal(root)?;
    let journal_is_foreign = interrupted
        && transaction::journal_release_track(root)
            .is_ok_and(|journal| journal.is_some_and(|journal| journal != track));
    let status = match fs::symlink_metadata(root) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => LocalInstallStatus::Absent,
        Err(_) => return Err(LauncherError::of(FailureCode::Filesystem)),
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            LocalInstallStatus::Foreign
        }
        Ok(_)
            if fs::read_dir(root)
                .map_err(|_| LauncherError::of(FailureCode::Filesystem))?
                .next()
                .is_none() =>
        {
            LocalInstallStatus::Absent
        }
        Ok(_) => LocalInstallStatus::Foreign,
    };

    let loaded_state = if root.join(model::STATE_FILE).is_file() {
        match state::InstallState::load_summary(root) {
            Ok(state) => Some(state),
            Err(failure)
                if matches!(
                    failure.classification(),
                    FailureCode::UntrustedRelease | FailureCode::UnsafePath
                ) =>
            {
                None
            }
            Err(error) => return Err(error),
        }
    } else {
        None
    };
    let state_is_foreign = loaded_state
        .as_ref()
        .is_some_and(|state| !state.matches_track(track));
    let state = loaded_state.filter(|state| state.matches_track(track));
    let installed_release_version = state
        .as_ref()
        .map(|state| state.release_version().to_owned());
    let status = if journal_is_foreign || (interrupted && state_is_foreign) {
        LocalInstallStatus::Foreign
    } else if interrupted {
        LocalInstallStatus::Interrupted
    } else if state.is_some() {
        LocalInstallStatus::Owned
    } else {
        status
    };
    Ok(LocalInstallInspection {
        status,
        installed_release_version,
    })
}

#[derive(Clone)]
pub struct Updater {
    paths: LauncherPaths,
    target: Arc<TrustedTarget>,
    manifest: Option<Arc<AuthenticatedManifest>>,
}

impl Updater {
    pub fn new(paths: LauncherPaths, target: TrustedTarget) -> Result<Self, LauncherError> {
        target.validate()?;
        Ok(Self {
            paths,
            target: Arc::new(target),
            manifest: None,
        })
    }

    pub fn from_authenticated(
        paths: LauncherPaths,
        release: &Release,
        manifest: AuthenticatedManifest,
        locale: &str,
        components: &[String],
    ) -> Result<Self, LauncherError> {
        Self::from_authenticated_for(
            paths,
            ReleaseTrack::pbe(),
            release,
            manifest,
            locale,
            components,
        )
    }

    pub fn from_authenticated_for(
        paths: LauncherPaths,
        track: ReleaseTrack,
        release: &Release,
        manifest: AuthenticatedManifest,
        locale: &str,
        components: &[String],
    ) -> Result<Self, LauncherError> {
        let target = select_target_for(track, release, &manifest, locale, components)?;
        Ok(Self {
            paths,
            target: Arc::new(target),
            manifest: Some(Arc::new(manifest)),
        })
    }

    pub(crate) fn from_validated_target(paths: LauncherPaths, target: TrustedTarget) -> Self {
        Self {
            paths,
            target: Arc::new(target),
            manifest: None,
        }
    }

    pub(crate) fn with_manifest(&self, manifest: Arc<AuthenticatedManifest>) -> Self {
        Self {
            paths: self.paths.clone(),
            target: Arc::clone(&self.target),
            manifest: Some(manifest),
        }
    }

    pub fn inspect(
        &self,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<HealthReport, LauncherError> {
        health::inspect(
            &self.paths.managed_root,
            &self.paths.verification_cache,
            &self.target,
            health::VerificationMode::Quick,
            cancellation,
            progress,
        )
    }

    pub fn inspect_with_local(
        &self,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<(HealthReport, LocalInstallInspection), LauncherError> {
        health::inspect_with_local(
            &self.paths.managed_root,
            &self.paths.verification_cache,
            &self.target,
            health::VerificationMode::Quick,
            cancellation,
            progress,
        )
    }

    pub fn inspect_local(&self) -> Result<LocalInstallInspection, LauncherError> {
        let track =
            ReleaseTrack::from_state(self.target.channel.slug(), Some(&self.target.version_set))
                .expect("validated updater target");
        inspect_local_install_for(&self.paths.managed_root, track)
    }

    pub fn current_release_version(&self) -> &str {
        &self.target.release_version
    }

    pub fn verify(
        &self,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<HealthReport, LauncherError> {
        health::inspect(
            &self.paths.managed_root,
            &self.paths.verification_cache,
            &self.target,
            health::VerificationMode::Deep,
            cancellation,
            progress,
        )
    }

    pub fn verify_with_local(
        &self,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<(HealthReport, LocalInstallInspection), LauncherError> {
        health::inspect_with_local(
            &self.paths.managed_root,
            &self.paths.verification_cache,
            &self.target,
            health::VerificationMode::Deep,
            cancellation,
            progress,
        )
    }

    pub fn plan(&self, cancellation: &CancellationToken) -> Result<UpdatePlan, LauncherError> {
        transaction::plan(
            &self.paths,
            &self.target,
            self.manifest.as_deref(),
            cancellation,
        )
    }

    pub fn plan_with_source(
        &self,
        source: &dyn ContentSource,
        cancellation: &CancellationToken,
    ) -> Result<UpdatePlan, LauncherError> {
        transaction::plan_with_source(
            &self.paths,
            &self.target,
            self.manifest.as_deref(),
            source,
            cancellation,
        )
    }

    pub fn reconcile(
        &self,
        source: &dyn ContentSource,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
        timings: Option<&mut ReconcileTimings>,
    ) -> Result<HealthReport, LauncherError> {
        let manifest = self
            .manifest
            .as_deref()
            .ok_or(LauncherError::of(FailureCode::MissingPrerequisite))?;
        transaction::reconcile(
            &self.paths,
            &self.target,
            manifest,
            transaction::ReconcileResources {
                source,
                space: &SystemSpace,
                download_workers: transaction::DEFAULT_DOWNLOAD_WORKERS,
            },
            cancellation,
            progress,
            timings,
        )
    }

    pub fn reconcile_with_download_workers(
        &self,
        source: &dyn ContentSource,
        download_workers: usize,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
        timings: Option<&mut ReconcileTimings>,
    ) -> Result<HealthReport, LauncherError> {
        let manifest = self
            .manifest
            .as_deref()
            .ok_or(LauncherError::of(FailureCode::MissingPrerequisite))?;
        transaction::reconcile(
            &self.paths,
            &self.target,
            manifest,
            transaction::ReconcileResources {
                source,
                space: &SystemSpace,
                download_workers,
            },
            cancellation,
            progress,
            timings,
        )
    }

    pub fn reconcile_with_space(
        &self,
        source: &dyn ContentSource,
        space: &dyn SpaceProbe,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
        timings: Option<&mut ReconcileTimings>,
    ) -> Result<HealthReport, LauncherError> {
        let manifest = self
            .manifest
            .as_deref()
            .ok_or(LauncherError::of(FailureCode::MissingPrerequisite))?;
        transaction::reconcile(
            &self.paths,
            &self.target,
            manifest,
            transaction::ReconcileResources {
                source,
                space,
                download_workers: transaction::DEFAULT_DOWNLOAD_WORKERS,
            },
            cancellation,
            progress,
            timings,
        )
    }
}
