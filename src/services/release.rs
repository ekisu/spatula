use std::sync::Arc;

use super::UreqSource;
use crate::channel::ReleaseTrack;
use crate::config::LauncherPaths;
use crate::error::{FailureCode, LauncherError};
use crate::operation::{CancellationToken, OperationProgress, OperationTarget, TargetResolver};
use crate::updater::{
    ContentSource, HealthReport, ManifestAuthenticator, PinnedRmanKey, PublicMetadataSource,
    ReconcileResources, ReconcileTimings, ReleaseInspector, SystemSpace, Updater,
};

pub struct AuthenticatedReleaseResolver {
    paths: LauncherPaths,
    metadata_source: Arc<dyn PublicMetadataSource>,
    content_source: Arc<dyn ContentSource>,
    authenticator: Option<Arc<dyn ManifestAuthenticator>>,
    locale: String,
    track: ReleaseTrack,
}

impl AuthenticatedReleaseResolver {
    pub fn new(paths: LauncherPaths, source: Arc<UreqSource>) -> Self {
        Self::with_locale(paths, source, "en_US")
    }

    pub fn with_locale(
        paths: LauncherPaths,
        source: Arc<UreqSource>,
        locale: impl Into<String>,
    ) -> Self {
        Self::for_track(paths, source, locale, ReleaseTrack::pbe())
    }

    pub fn for_track(
        paths: LauncherPaths,
        source: Arc<UreqSource>,
        locale: impl Into<String>,
        track: ReleaseTrack,
    ) -> Self {
        Self {
            paths,
            metadata_source: source.clone(),
            content_source: source,
            authenticator: None,
            locale: locale.into(),
            track,
        }
    }

    pub fn with_sources(
        paths: LauncherPaths,
        metadata_source: Arc<dyn PublicMetadataSource>,
        content_source: Arc<dyn ContentSource>,
        authenticator: Arc<dyn ManifestAuthenticator>,
        locale: impl Into<String>,
        track: ReleaseTrack,
    ) -> Self {
        Self {
            paths,
            metadata_source,
            content_source,
            authenticator: Some(authenticator),
            locale: locale.into(),
            track,
        }
    }

    pub fn locale(&self) -> &str {
        &self.locale
    }
}

impl TargetResolver for AuthenticatedReleaseResolver {
    fn resolve(
        &self,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<Box<dyn OperationTarget>, LauncherError> {
        let authenticator: Arc<dyn ManifestAuthenticator> = match &self.authenticator {
            Some(auth) => Arc::clone(auth),
            None => Arc::new(PinnedRmanKey::load()?),
        };
        let inspector = ReleaseInspector::for_track(
            self.metadata_source.as_ref(),
            authenticator.as_ref(),
            self.track,
        )
        .with_manifest_cache(&self.paths.cache_root);
        let (_release, policy, target, raw_manifest) =
            inspector.inspect_target(&self.locale, cancellation, progress)?;
        validate_release_locale(&self.locale, &policy.available_locales)?;
        cancellation.check()?;
        let updater = Updater::from_validated_target(self.paths.clone(), target);
        Ok(Box::new(AuthenticatedUpdateTarget {
            updater,
            source: Arc::clone(&self.content_source),
            authenticator,
            raw_manifest,
            manifest: std::sync::OnceLock::new(),
        }))
    }
}

struct AuthenticatedUpdateTarget {
    updater: Updater,
    source: Arc<dyn ContentSource>,
    authenticator: Arc<dyn ManifestAuthenticator>,
    raw_manifest: Vec<u8>,
    manifest: std::sync::OnceLock<Arc<crate::updater::AuthenticatedManifest>>,
}

impl AuthenticatedUpdateTarget {
    fn updater_with_manifest(&self) -> Result<Updater, LauncherError> {
        if let Some(manifest) = self.manifest.get() {
            return Ok(self.updater.with_manifest(Arc::clone(manifest)));
        }
        let manifest = Arc::new(crate::updater::parse_rman(
            &self.raw_manifest,
            self.authenticator.as_ref(),
        )?);
        let _ = self.manifest.set(Arc::clone(&manifest));
        Ok(self.updater.with_manifest(manifest))
    }
}

impl OperationTarget for AuthenticatedUpdateTarget {
    fn current_release_version(&self) -> Option<&str> {
        Some(self.updater.current_release_version())
    }

    fn local_installation(
        &self,
    ) -> Result<Option<crate::updater::LocalInstallInspection>, LauncherError> {
        self.updater.inspect_local().map(Some)
    }

    fn inspect(
        &self,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<HealthReport, LauncherError> {
        self.updater.inspect(cancellation, progress)
    }

    fn inspect_with_local(
        &self,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<(HealthReport, Option<crate::updater::LocalInstallInspection>), LauncherError> {
        self.updater
            .inspect_with_local(cancellation, progress)
            .map(|(health, local)| (health, Some(local)))
    }

    fn reconcile(
        &self,
        download_workers: usize,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
        timings: Option<&mut ReconcileTimings>,
    ) -> Result<HealthReport, LauncherError> {
        self.updater_with_manifest()?.reconcile(
            ReconcileResources {
                source: self.source.as_ref(),
                space: &SystemSpace,
                download_workers,
            },
            cancellation,
            progress,
            timings,
        )
    }

    fn verify(
        &self,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<HealthReport, LauncherError> {
        self.updater.verify(cancellation, progress)
    }

    fn verify_with_local(
        &self,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<(HealthReport, Option<crate::updater::LocalInstallInspection>), LauncherError> {
        self.updater
            .verify_with_local(cancellation, progress)
            .map(|(health, local)| (health, Some(local)))
    }
}

fn validate_release_locale(locale: &str, available: &[String]) -> Result<(), LauncherError> {
    if available.iter().any(|candidate| candidate == locale) {
        Ok(())
    } else {
        Err(LauncherError::of(FailureCode::UntrustedRelease))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_locale_must_be_available_in_release_policy() {
        let available = vec!["en_US".to_owned(), "pt_BR".to_owned()];

        assert_eq!(validate_release_locale("pt_BR", &available), Ok(()));
        assert_eq!(
            validate_release_locale("ja_JP", &available),
            Err(LauncherError::of(FailureCode::UntrustedRelease))
        );
    }
}
