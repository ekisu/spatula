//! Operation orchestration: the launcher's cancellable, bounded state machines.
//!
//! Maps user intent (`OperationRequest`) onto the launcher's long-running work -
//! reconcile/verify/repair the installation, complete interactive
//! authorization, and supervise client startup. Defines the shared
//! `CancellationToken`, progress events, and snapshots, and the
//! `OperationService` boundary that keeps filesystem, network, authentication,
//! and process work off the UI thread.

mod model;
mod run;

pub use crate::error::LauncherError as OperationFailure;
pub use model::{
    CancellationToken, OperationId, OperationOutcome, OperationPhase, OperationProgress,
    OperationRequest, OperationSnapshot, ProgressStage,
};
pub use run::{
    ClientReadiness, OperationAuthorization, OperationAuthorizer, OperationRequestError,
    OperationService, OperationTarget, TargetResolver,
};
