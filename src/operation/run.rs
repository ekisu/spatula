use std::any::Any;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::thread;
use std::time::Instant;

use super::model::{
    CancellationToken, OperationId, OperationPhase, OperationProgress, OperationRequest,
    OperationSnapshot, ProgressStage,
};
use crate::auth::{AccountIdentity, AuthorizationFailure};
use crate::client::{ClientError, ClientFailure};
use crate::error::{FailureCode, LauncherError};
use crate::updater::{HealthReport, InstallationHealth, LocalInstallInspection, ReconcileTimings};

pub type OperationAuthorization = Box<dyn Any + Send>;

pub trait OperationTarget: Send + Sync {
    fn current_release_version(&self) -> Option<&str> {
        None
    }

    fn local_installation(&self) -> Result<Option<LocalInstallInspection>, LauncherError> {
        Ok(None)
    }

    fn inspect(
        &self,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<HealthReport, LauncherError>;

    fn inspect_with_local(
        &self,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<(HealthReport, Option<LocalInstallInspection>), LauncherError> {
        let health = self.inspect(cancellation, progress)?;
        let local = self.local_installation()?;
        Ok((health, local))
    }

    fn verify(
        &self,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<HealthReport, LauncherError> {
        self.inspect(cancellation, progress)
    }

    fn verify_with_local(
        &self,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<(HealthReport, Option<LocalInstallInspection>), LauncherError> {
        let health = self.verify(cancellation, progress)?;
        let local = self.local_installation()?;
        Ok((health, local))
    }

    fn reconcile(
        &self,
        download_workers: usize,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
        timings: Option<&mut ReconcileTimings>,
    ) -> Result<HealthReport, LauncherError>;
}

pub trait TargetResolver: Send + Sync {
    fn resolve(
        &self,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<Box<dyn OperationTarget>, LauncherError>;
}

pub trait OperationAuthorizer: Send + Sync {
    fn authorize(
        &self,
        cancellation: &CancellationToken,
        on_visible: Option<Box<dyn FnOnce() + Send>>,
    ) -> Result<OperationAuthorization, AuthorizationFailure>;

    fn clear_sign_in_data(&self) -> Result<(), LauncherError> {
        Err(LauncherError::of(FailureCode::MissingPrerequisite))
    }
}

pub trait ClientReadiness: Send + Sync {
    fn acquire_runtime(
        &self,
        _cancellation: &CancellationToken,
        _progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<(), LauncherError> {
        Ok(())
    }

    fn prepare_runtime(
        &self,
        _cancellation: &CancellationToken,
        _progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<(), LauncherError> {
        Ok(())
    }

    fn launch_and_supervise(
        &self,
        authorization: OperationAuthorization,
        health: &HealthReport,
        cancellation: &CancellationToken,
        supervising: &mut dyn FnMut(OperationProgress),
    ) -> Result<(), ClientError>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OperationRequestError {
    Busy,
    Closed,
}

enum Command {
    Start {
        request: OperationRequest,
        response: mpsc::Sender<Result<OperationId, OperationRequestError>>,
    },
    Cancel,
}

enum RunEvent {
    Snapshot(Box<OperationSnapshot>),
    Terminal(Box<OperationSnapshot>),
}

impl RunEvent {
    fn snapshot(snapshot: OperationSnapshot) -> Self {
        Self::Snapshot(Box::new(snapshot))
    }
}

enum WorkerMessage {
    Command(Command),
    Event(RunEvent),
    Shutdown,
}

#[derive(Clone)]
struct EventSender {
    tx: mpsc::Sender<WorkerMessage>,
}

impl EventSender {
    fn send(&self, event: RunEvent) -> Result<(), mpsc::SendError<WorkerMessage>> {
        self.tx.send(WorkerMessage::Event(event))
    }
}

struct ServiceChannel {
    tx: mpsc::Sender<WorkerMessage>,
}

impl Drop for ServiceChannel {
    fn drop(&mut self) {
        let _ = self.tx.send(WorkerMessage::Shutdown);
    }
}

struct ActiveOperation {
    id: OperationId,
    cancellation: CancellationToken,
}

#[derive(Clone, Default)]
struct Dependencies {
    resolver: Option<Arc<dyn TargetResolver>>,
    authorizer: Option<Arc<dyn OperationAuthorizer>>,
    client: Option<Arc<dyn ClientReadiness>>,
}

#[derive(Clone)]
pub struct OperationService {
    channel: Arc<ServiceChannel>,
    current: Arc<Mutex<OperationSnapshot>>,
    subscribers: Arc<Mutex<Vec<mpsc::Sender<OperationSnapshot>>>>,
    busy: Arc<AtomicBool>,
}

impl OperationService {
    pub fn new() -> Self {
        Self::with_dependencies_inner(Dependencies::default())
    }

    pub(crate) fn for_account_setup(
        authorizer: Arc<dyn OperationAuthorizer>,
        account: Option<AccountIdentity>,
    ) -> Self {
        Self::with_dependencies_and_snapshot(
            Dependencies {
                authorizer: Some(authorizer),
                ..Dependencies::default()
            },
            OperationSnapshot {
                account,
                ..OperationSnapshot::idle()
            },
        )
    }

    pub fn with_dependencies(
        resolver: Arc<dyn TargetResolver>,
        authorizer: Arc<dyn OperationAuthorizer>,
        client: Arc<dyn ClientReadiness>,
    ) -> Self {
        Self::with_dependencies_inner(Dependencies {
            resolver: Some(resolver),
            authorizer: Some(authorizer),
            client: Some(client),
        })
    }

    pub fn with_dependencies_and_local_installation(
        resolver: Arc<dyn TargetResolver>,
        authorizer: Arc<dyn OperationAuthorizer>,
        client: Arc<dyn ClientReadiness>,
        local_installation: LocalInstallInspection,
    ) -> Self {
        Self::with_dependencies_and_snapshot(
            Dependencies {
                resolver: Some(resolver),
                authorizer: Some(authorizer),
                client: Some(client),
            },
            OperationSnapshot {
                local_installation: Some(local_installation),
                ..OperationSnapshot::idle()
            },
        )
    }

    pub fn with_dependencies_and_local_installation_and_account(
        resolver: Arc<dyn TargetResolver>,
        authorizer: Arc<dyn OperationAuthorizer>,
        client: Arc<dyn ClientReadiness>,
        local_installation: LocalInstallInspection,
        account: Option<AccountIdentity>,
    ) -> Self {
        Self::with_dependencies_and_snapshot(
            Dependencies {
                resolver: Some(resolver),
                authorizer: Some(authorizer),
                client: Some(client),
            },
            OperationSnapshot {
                local_installation: Some(local_installation),
                account,
                ..OperationSnapshot::idle()
            },
        )
    }

    fn with_dependencies_inner(dependencies: Dependencies) -> Self {
        Self::with_dependencies_and_snapshot(dependencies, OperationSnapshot::idle())
    }

    fn with_dependencies_and_snapshot(
        dependencies: Dependencies,
        initial: OperationSnapshot,
    ) -> Self {
        let (tx, receiver) = mpsc::channel();
        let current = Arc::new(Mutex::new(initial));
        let subscribers = Arc::new(Mutex::new(Vec::new()));
        let busy = Arc::new(AtomicBool::new(false));

        let worker_tx = tx.clone();
        let worker_current = Arc::clone(&current);
        let worker_subscribers = Arc::clone(&subscribers);
        let worker_busy = Arc::clone(&busy);
        thread::Builder::new()
            .name("spatula-operation".to_string())
            .spawn(move || {
                worker_loop(
                    worker_tx,
                    receiver,
                    worker_current,
                    worker_subscribers,
                    worker_busy,
                    dependencies,
                )
            })
            .expect("operation thread should start");

        Self {
            channel: Arc::new(ServiceChannel { tx }),
            current,
            subscribers,
            busy,
        }
    }

    pub fn request(&self, request: OperationRequest) -> Result<OperationId, OperationRequestError> {
        let (response_sender, response_receiver) = mpsc::channel();
        self.channel
            .tx
            .send(WorkerMessage::Command(Command::Start {
                request,
                response: response_sender,
            }))
            .map_err(|_| OperationRequestError::Closed)?;
        response_receiver
            .recv()
            .map_err(|_| OperationRequestError::Closed)?
    }

    pub fn cancel(&self) -> Result<(), OperationRequestError> {
        self.channel
            .tx
            .send(WorkerMessage::Command(Command::Cancel))
            .map_err(|_| OperationRequestError::Closed)
    }

    pub fn is_busy(&self) -> bool {
        self.busy.load(Ordering::Acquire)
    }

    pub(crate) fn seed_completed_snapshot(&self, snapshot: OperationSnapshot) {
        publish(snapshot, &self.current, &self.subscribers);
    }

    pub fn subscribe(&self) -> mpsc::Receiver<OperationSnapshot> {
        let (sender, receiver) = mpsc::channel();
        let current = self
            .current
            .lock()
            .expect("operation state is not poisoned");
        let mut subscribers = self
            .subscribers
            .lock()
            .expect("operation subscribers are not poisoned");
        let _ = sender.send(current.clone());
        subscribers.push(sender);
        receiver
    }
}

impl Default for OperationService {
    fn default() -> Self {
        Self::new()
    }
}

fn worker_loop(
    worker_tx: mpsc::Sender<WorkerMessage>,
    receiver: mpsc::Receiver<WorkerMessage>,
    current: Arc<Mutex<OperationSnapshot>>,
    subscribers: Arc<Mutex<Vec<mpsc::Sender<OperationSnapshot>>>>,
    busy: Arc<AtomicBool>,
    dependencies: Dependencies,
) {
    let event_sender = EventSender { tx: worker_tx };
    let mut active = None;
    let mut next_id = 1;
    let mut shutdown_requested = false;

    while let Ok(message) = receiver.recv() {
        match message {
            WorkerMessage::Command(Command::Start { request, response }) => {
                if active.is_some() {
                    log::debug!("operation request rejected: worker busy");
                    let _ = response.send(Err(OperationRequestError::Busy));
                } else {
                    log::info!("accepting operation request: {}", request.label());
                    let id = next_id;
                    next_id += 1;
                    let cancellation = CancellationToken::new();
                    active = Some(ActiveOperation {
                        id,
                        cancellation: cancellation.clone(),
                    });
                    busy.store(true, Ordering::Release);
                    let _ = response.send(Ok(id));
                    spawn_operation(
                        id,
                        request,
                        cancellation,
                        event_sender.clone(),
                        dependencies.clone(),
                    );
                }
            }
            WorkerMessage::Command(Command::Cancel) => {
                if let Some(operation) = &active {
                    log::debug!("cancellation requested for operation {}", operation.id);
                    operation.cancellation.cancel();
                }
            }
            WorkerMessage::Event(RunEvent::Snapshot(snapshot)) => {
                publish(*snapshot, &current, &subscribers);
            }
            WorkerMessage::Event(RunEvent::Terminal(snapshot)) => {
                if active
                    .as_ref()
                    .is_some_and(|operation| Some(operation.id) == snapshot.operation_id)
                {
                    active = None;
                    busy.store(false, Ordering::Release);
                }
                publish(*snapshot, &current, &subscribers);
                if shutdown_requested && active.is_none() {
                    return;
                }
            }
            WorkerMessage::Shutdown => {
                shutdown_requested = true;
                if active.is_none() {
                    return;
                }
            }
        }
    }
}

fn spawn_operation(
    id: OperationId,
    request: OperationRequest,
    cancellation: CancellationToken,
    events: EventSender,
    dependencies: Dependencies,
) {
    let failure_events = events.clone();
    let spawn_result = thread::Builder::new()
        .name(format!("spatula-operation-{id}"))
        .spawn(move || run_operation(id, request, cancellation, &events, &dependencies));

    if spawn_result.is_err() {
        send_failed(
            id,
            request,
            LauncherError::of(FailureCode::Startup),
            &failure_events,
        );
    }
}

fn run_operation(
    id: OperationId,
    request: OperationRequest,
    cancellation: CancellationToken,
    events: &EventSender,
    dependencies: &Dependencies,
) {
    log::info!("operation {id} started: {}", request.label());
    let started = Instant::now();
    let result = orchestrate(id, request, &cancellation, events, dependencies);
    log::info!("operation {id} elapsed: {:?}", started.elapsed());
    match result {
        Ok(()) => {}
        Err(failure) if failure.classification() == FailureCode::Cancelled => {
            send_cancelled(id, request, events)
        }
        Err(failure) => send_failed(id, request, failure, events),
    }
}

fn orchestrate(
    id: OperationId,
    request: OperationRequest,
    cancellation: &CancellationToken,
    events: &EventSender,
    dependencies: &Dependencies,
) -> Result<(), LauncherError> {
    cancellation.check()?;
    if request == OperationRequest::ClearSignInData {
        let progress = ProgressAggregator::new(request);
        send_phase_with_progress(
            id,
            request,
            OperationPhase::ClearingSignInData,
            None,
            &progress,
            events,
        );
        dependencies
            .authorizer
            .as_deref()
            .ok_or(LauncherError::of(FailureCode::MissingPrerequisite))?
            .clear_sign_in_data()?;
        cancellation.check()?;
        let _ = events.send(RunEvent::Terminal(Box::new(OperationSnapshot {
            operation_id: Some(id),
            request: Some(request),
            phase: OperationPhase::Completed,
            progress: None,
            failure: None,
            health: None,
            local_installation: None,
            current_release_version: None,
            account: None,
        })));
        return Ok(());
    }
    let mut progress = ProgressAggregator::new(request);
    send_phase_with_progress(
        id,
        request,
        OperationPhase::ResolvingTarget,
        None,
        &progress,
        events,
    );
    let resolver = dependencies
        .resolver
        .as_deref()
        .ok_or(LauncherError::of(FailureCode::MissingPrerequisite))?;
    let target = if request == OperationRequest::Run {
        resolve_and_reconcile_while_acquiring_runtime(
            id,
            request,
            resolver,
            cancellation,
            events,
            dependencies,
            &mut progress,
        )?
    } else {
        resolve(id, request, resolver, cancellation, events, &mut progress)?
    };

    match request {
        OperationRequest::Inspect => {
            let (health, local_installation) = inspect(
                id,
                request,
                target.as_ref(),
                cancellation,
                events,
                &mut progress,
            )?;
            send_completed_with_metadata(
                id,
                request,
                health,
                target.as_ref(),
                local_installation,
                events,
            );
        }
        OperationRequest::Ensure | OperationRequest::Repair => {
            let health = reconcile(
                id,
                request,
                target.as_ref(),
                crate::updater::DEFAULT_DOWNLOAD_WORKERS,
                cancellation,
                events,
                &mut progress,
            )?;
            let local_installation = target.local_installation()?;
            send_completed_with_metadata(
                id,
                request,
                health,
                target.as_ref(),
                local_installation,
                events,
            );
        }
        OperationRequest::Verify => {
            let (health, local_installation) = verify(
                id,
                request,
                target.as_ref(),
                cancellation,
                events,
                &mut progress,
            )?;
            send_completed_with_metadata(
                id,
                request,
                health,
                target.as_ref(),
                local_installation,
                events,
            );
        }
        OperationRequest::Run => {
            let (health, _) = inspect(
                id,
                request,
                target.as_ref(),
                cancellation,
                events,
                &mut progress,
            )?;
            if health.classification != InstallationHealth::Current {
                return Err(LauncherError::of(FailureCode::InstallationNotCurrent));
            }
            prepare_runtime(
                id,
                request,
                &health,
                cancellation,
                events,
                dependencies,
                &mut progress,
            )?;
            launch(
                id,
                request,
                &health,
                cancellation,
                events,
                dependencies,
                &mut progress,
            )?;
        }
        OperationRequest::ClearSignInData => {
            unreachable!("handled before target resolution")
        }
    }
    Ok(())
}

fn resolve(
    id: OperationId,
    request: OperationRequest,
    resolver: &dyn TargetResolver,
    cancellation: &CancellationToken,
    events: &EventSender,
    progress: &mut ProgressAggregator,
) -> Result<Box<dyn OperationTarget>, LauncherError> {
    let target = {
        let mut resolving = progress_publisher(
            id,
            request,
            OperationPhase::ResolvingTarget,
            events,
            progress,
        );
        resolver.resolve(cancellation, &mut resolving)
    }
    .map_err(|failure| cancelled_or(cancellation, failure))?;
    cancellation.check()?;
    send_metadata(
        id,
        request,
        OperationPhase::ResolvingTarget,
        None,
        target.as_ref(),
        None,
        Some(progress),
        events,
    );
    Ok(target)
}

fn resolve_and_reconcile_while_acquiring_runtime(
    id: OperationId,
    request: OperationRequest,
    resolver: &dyn TargetResolver,
    cancellation: &CancellationToken,
    events: &EventSender,
    dependencies: &Dependencies,
    progress: &mut ProgressAggregator,
) -> Result<Box<dyn OperationTarget>, LauncherError> {
    let client = dependencies
        .client
        .as_deref()
        .ok_or(LauncherError::of(FailureCode::MissingPrerequisite))?;
    thread::scope(|scope| {
        let runtime = scope.spawn(|| {
            let result = client.acquire_runtime(cancellation, &mut |_| {});
            if result.is_err() {
                cancellation.cancel();
            }
            result
        });
        let reconcile =
            resolve(id, request, resolver, cancellation, events, progress).and_then(|target| {
                reconcile(
                    id,
                    request,
                    target.as_ref(),
                    crate::updater::DEFAULT_DOWNLOAD_WORKERS - 1,
                    cancellation,
                    events,
                    progress,
                )?;
                Ok(target)
            });
        if reconcile.is_err() {
            cancellation.cancel();
        }
        let runtime = runtime
            .join()
            .map_err(|_| LauncherError::of(FailureCode::Startup))?;
        match (reconcile, runtime) {
            (Err(failure), Err(runtime_failure))
                if failure.classification() == FailureCode::Cancelled =>
            {
                Err(runtime_failure)
            }
            (Err(failure), _) => Err(failure),
            (Ok(_), Err(failure)) => Err(failure),
            (Ok(target), Ok(())) => Ok(target),
        }
    })
}

fn reconcile(
    id: OperationId,
    request: OperationRequest,
    target: &dyn OperationTarget,
    download_workers: usize,
    cancellation: &CancellationToken,
    events: &EventSender,
    progress: &mut ProgressAggregator,
) -> Result<HealthReport, LauncherError> {
    send_phase_with_progress(
        id,
        request,
        OperationPhase::ReconcilingInstallation,
        None,
        progress,
        events,
    );
    let health = {
        let mut publisher = progress_publisher(
            id,
            request,
            OperationPhase::ReconcilingInstallation,
            events,
            progress,
        );
        target
            .reconcile(download_workers, cancellation, &mut publisher, None)
            .map_err(|failure| cancelled_or(cancellation, failure))?
    };
    cancellation.check()?;
    send_phase_with_progress(
        id,
        request,
        OperationPhase::ReconcilingInstallation,
        Some(health.clone()),
        progress,
        events,
    );
    Ok(health)
}

fn prepare_runtime(
    id: OperationId,
    request: OperationRequest,
    health: &HealthReport,
    cancellation: &CancellationToken,
    events: &EventSender,
    dependencies: &Dependencies,
    progress: &mut ProgressAggregator,
) -> Result<(), LauncherError> {
    send_phase_with_progress(
        id,
        request,
        OperationPhase::PreparingRuntime,
        Some(health.clone()),
        progress,
        events,
    );
    {
        let mut publisher = progress_publisher(
            id,
            request,
            OperationPhase::PreparingRuntime,
            events,
            progress,
        );
        dependencies
            .client
            .as_deref()
            .ok_or(LauncherError::of(FailureCode::MissingPrerequisite))?
            .prepare_runtime(cancellation, &mut publisher)
            .map_err(|failure| cancelled_or(cancellation, failure))?;
    }
    cancellation.check()
}

fn inspect(
    id: OperationId,
    request: OperationRequest,
    target: &dyn OperationTarget,
    cancellation: &CancellationToken,
    events: &EventSender,
    progress: &mut ProgressAggregator,
) -> Result<(HealthReport, Option<LocalInstallInspection>), LauncherError> {
    send_phase_with_progress(
        id,
        request,
        OperationPhase::VerifyingInstallation,
        None,
        progress,
        events,
    );
    let (health, local_installation) = {
        let mut publisher = progress_publisher(
            id,
            request,
            OperationPhase::VerifyingInstallation,
            events,
            progress,
        );
        target
            .inspect_with_local(cancellation, &mut publisher)
            .map_err(|failure| cancelled_or(cancellation, failure))?
    };
    cancellation.check()?;
    send_metadata(
        id,
        request,
        OperationPhase::VerifyingInstallation,
        Some(health.clone()),
        target,
        local_installation.clone(),
        Some(progress),
        events,
    );
    Ok((health, local_installation))
}

fn verify(
    id: OperationId,
    request: OperationRequest,
    target: &dyn OperationTarget,
    cancellation: &CancellationToken,
    events: &EventSender,
    progress: &mut ProgressAggregator,
) -> Result<(HealthReport, Option<LocalInstallInspection>), LauncherError> {
    send_phase_with_progress(
        id,
        request,
        OperationPhase::VerifyingInstallation,
        None,
        progress,
        events,
    );
    let (health, local_installation) = {
        let mut publisher = progress_publisher(
            id,
            request,
            OperationPhase::VerifyingInstallation,
            events,
            progress,
        );
        target
            .verify_with_local(cancellation, &mut publisher)
            .map_err(|failure| cancelled_or(cancellation, failure))?
    };
    cancellation.check()?;
    send_metadata(
        id,
        request,
        OperationPhase::VerifyingInstallation,
        Some(health.clone()),
        target,
        local_installation.clone(),
        Some(progress),
        events,
    );
    Ok((health, local_installation))
}

fn launch(
    id: OperationId,
    request: OperationRequest,
    health: &HealthReport,
    cancellation: &CancellationToken,
    events: &EventSender,
    dependencies: &Dependencies,
    progress: &mut ProgressAggregator,
) -> Result<(), LauncherError> {
    let authorizer = dependencies
        .authorizer
        .as_deref()
        .ok_or(LauncherError::of(FailureCode::MissingPrerequisite))?;
    let client = dependencies
        .client
        .as_deref()
        .ok_or(LauncherError::of(FailureCode::MissingPrerequisite))?;

    for attempt in 0..=1 {
        cancellation.check()?;
        send_phase_with_progress(
            id,
            request,
            OperationPhase::AcquiringAuthorization,
            Some(health.clone()),
            progress,
            events,
        );
        let on_visible = {
            let events = events.clone();
            let health = health.clone();
            move || {
                let _ = events.send(RunEvent::snapshot(OperationSnapshot {
                    operation_id: Some(id),
                    request: Some(request),
                    phase: OperationPhase::AcquiringAuthorization,
                    progress: None,
                    failure: None,
                    health: Some(health),
                    local_installation: None,
                    current_release_version: None,
                    account: None,
                }));
            }
        };
        let authorization_started = Instant::now();
        let authorization = authorizer
            .authorize(cancellation, Some(Box::new(on_visible)))
            .map_err(map_authorization_failure)
            .map_err(|failure| cancelled_or(cancellation, failure))?;
        log::info!(
            "operation {id}: launch authorization elapsed: {:?}",
            authorization_started.elapsed()
        );
        cancellation.check()?;
        let mut supervising = |event: OperationProgress| {
            let phase = match event.stage {
                ProgressStage::Start => OperationPhase::StartingClient,
                _ => OperationPhase::SupervisingStartup,
            };
            let scaled = progress.report(phase, event.stage, event.completed, event.total);
            let _ = events.send(RunEvent::snapshot(OperationSnapshot {
                operation_id: Some(id),
                request: Some(request),
                phase,
                progress: Some(scaled),
                failure: None,
                health: Some(health.clone()),
                local_installation: None,
                current_release_version: None,
                account: None,
            }));
        };
        supervising(OperationProgress {
            stage: ProgressStage::Start,
            completed: 0,
            total: Some(2),
        });
        let started = Instant::now();
        let result =
            client.launch_and_supervise(authorization, health, cancellation, &mut supervising);
        log::info!(
            "operation {id}: client startup elapsed: {:?}",
            started.elapsed()
        );
        match result {
            Ok(()) => {
                let _ = events.send(RunEvent::Terminal(Box::new(OperationSnapshot {
                    operation_id: Some(id),
                    request: Some(request),
                    phase: OperationPhase::Ready,
                    progress: None,
                    failure: None,
                    health: Some(health.clone()),
                    local_installation: None,
                    current_release_version: None,
                    account: None,
                })));
                return Ok(());
            }
            Err(error)
                if error.failure == ClientFailure::AuthorizationRejected
                    && attempt == 0
                    && !cancellation.is_cancelled() =>
            {
                log::warn!("operation {id}: authorization rejected, retrying");
            }
            Err(error) => return Err(cancelled_or(cancellation, map_client_error(error))),
        }
    }
    unreachable!("authorization retry loop always returns")
}

fn progress_publisher<'a>(
    id: OperationId,
    request: OperationRequest,
    phase: OperationPhase,
    events: &'a EventSender,
    progress: &'a mut ProgressAggregator,
) -> impl FnMut(OperationProgress) + 'a {
    move |event| {
        let scaled = progress.report(phase, event.stage, event.completed, event.total);
        let _ = events.send(RunEvent::snapshot(OperationSnapshot {
            operation_id: Some(id),
            request: Some(request),
            phase,
            progress: Some(scaled),
            failure: None,
            health: None,
            local_installation: None,
            current_release_version: None,
            account: None,
        }));
    }
}

#[cfg(test)]
mod temporal;

const PROGRESS_SCALE: u64 = 1_000_000;

struct ProgressBand {
    phase: OperationPhase,
    stage: ProgressStage,
    start: f64,
    end: f64,
}

#[derive(Default)]
struct ReconcileOrigins {
    download: Option<(f64, f64)>,
    materialize: Option<(f64, f64)>,
    verify: Option<(f64, f64)>,
    commit: Option<(f64, f64)>,
}

impl ReconcileOrigins {
    /// Estimate the elapsed share of the operation. Downstream seconds are
    /// bounded heuristic priors from synthetic cases, not measured deadlines.
    fn position(
        &mut self,
        request: OperationRequest,
        stage: ProgressStage,
        fraction: f64,
        total: u64,
        seconds: f64,
    ) -> Option<f64> {
        let run = match request {
            OperationRequest::Ensure => false,
            OperationRequest::Run => true,
            _ => return None,
        };
        // The updater interleaves commit_step(..., 5) transaction markers
        // with promoted-file verification bytes. Only bytes establish a rate.
        const COMMIT_STEP_TOTAL: u64 = 5;
        let origin = match stage {
            ProgressStage::Download => &mut self.download,
            ProgressStage::Materialize => &mut self.materialize,
            ProgressStage::Verify => &mut self.verify,
            ProgressStage::Commit if total == COMMIT_STEP_TOTAL => return Some(0.0),
            ProgressStage::Commit => &mut self.commit,
            _ => return None,
        };

        // Resumed or overlapping work can already be partway through the stage.
        let (start, initial) = *origin.get_or_insert((seconds, fraction));
        let remaining = if fraction >= 1.0 {
            0.0
        } else if seconds > start && fraction > initial {
            (seconds - start) * (1.0 - fraction) / (fraction - initial)
        } else {
            // The monotonic floor holds the last position until a rate is observable.
            return Some(0.0);
        };
        let stage_seconds = seconds - start + remaining;
        let startup = if run { 18.0 } else { 0.0 };
        let downstream = match stage {
            ProgressStage::Download if run => (65.0 + total as f64 / 20_000_000.0)
                .min(155.0)
                .max((total as f64 - 500_000_000.0) / 12_000_000.0)
                .min(600.0),
            ProgressStage::Download => {
                (125.0 + (total as f64 - 8e9).max(0.0) / 6_000_000.0).min(1800.0)
            }
            ProgressStage::Materialize if !run && total > 6_000_000_000 => {
                let prior = 65.0 * (stage_seconds / 65.0).sqrt().clamp(0.60, 1.3);
                let validation =
                    (1.0 - 6e9 / total as f64) * stage_seconds / (1.0 - initial).max(0.25);
                (prior + validation).min(1800.0)
            }
            ProgressStage::Materialize => {
                (65.0 + startup) * (stage_seconds / 65.0).sqrt().clamp(0.60, 1.3)
                    + (total as f64 - 6e9).max(0.0) / 110_000_000.0
            }
            ProgressStage::Verify => {
                let cap = 60.0 / (total as f64 / 6e9).max(1.0);
                (stage_seconds * 0.75).max(5.0).min(cap) + startup
            }
            ProgressStage::Commit if run => startup,
            ProgressStage::Commit => 0.5,
            _ => unreachable!("only timed stages have origins"),
        };
        Some((seconds / (seconds + remaining + downstream)).min(0.99))
    }
}

/// Maps per-phase, per-stage byte progress onto a single monotonic 0..1 scale
/// for the whole operation, so sequential sub-steps never reset the bar.
struct ProgressAggregator {
    request: OperationRequest,
    started: Instant,
    origins: ReconcileOrigins,
    bands: Vec<ProgressBand>,
    last: u64,
    last_stage: ProgressStage,
}

impl ProgressAggregator {
    fn new(request: OperationRequest) -> Self {
        let weights: &[((OperationPhase, ProgressStage), u32)] = match request {
            OperationRequest::Run => &[
                ((OperationPhase::ResolvingTarget, ProgressStage::Inspect), 2),
                (
                    (
                        OperationPhase::ReconcilingInstallation,
                        ProgressStage::Inspect,
                    ),
                    4,
                ),
                (
                    (
                        OperationPhase::ReconcilingInstallation,
                        ProgressStage::Download,
                    ),
                    41,
                ),
                (
                    (
                        OperationPhase::ReconcilingInstallation,
                        ProgressStage::Materialize,
                    ),
                    16,
                ),
                (
                    (
                        OperationPhase::ReconcilingInstallation,
                        ProgressStage::Verify,
                    ),
                    6,
                ),
                (
                    (
                        OperationPhase::ReconcilingInstallation,
                        ProgressStage::Commit,
                    ),
                    4,
                ),
                (
                    (
                        OperationPhase::VerifyingInstallation,
                        ProgressStage::Inspect,
                    ),
                    4,
                ),
                (
                    (OperationPhase::PreparingRuntime, ProgressStage::Download),
                    8,
                ),
                (
                    (
                        OperationPhase::PreparingRuntime,
                        ProgressStage::VerifyArtifact,
                    ),
                    1,
                ),
                (
                    (OperationPhase::PreparingRuntime, ProgressStage::Extract),
                    5,
                ),
                (
                    (OperationPhase::PreparingRuntime, ProgressStage::Configure),
                    1,
                ),
                (
                    (OperationPhase::PreparingRuntime, ProgressStage::Bootstrap),
                    3,
                ),
                ((OperationPhase::StartingClient, ProgressStage::Start), 1),
                (
                    (OperationPhase::SupervisingStartup, ProgressStage::Supervise),
                    4,
                ),
            ],
            OperationRequest::Ensure | OperationRequest::Repair => &[
                ((OperationPhase::ResolvingTarget, ProgressStage::Inspect), 2),
                (
                    (
                        OperationPhase::ReconcilingInstallation,
                        ProgressStage::Inspect,
                    ),
                    4,
                ),
                (
                    (
                        OperationPhase::ReconcilingInstallation,
                        ProgressStage::Download,
                    ),
                    48,
                ),
                (
                    (
                        OperationPhase::ReconcilingInstallation,
                        ProgressStage::Materialize,
                    ),
                    22,
                ),
                (
                    (
                        OperationPhase::ReconcilingInstallation,
                        ProgressStage::Verify,
                    ),
                    8,
                ),
                (
                    (
                        OperationPhase::ReconcilingInstallation,
                        ProgressStage::Commit,
                    ),
                    16,
                ),
            ],
            OperationRequest::Inspect | OperationRequest::Verify => &[
                ((OperationPhase::ResolvingTarget, ProgressStage::Inspect), 5),
                (
                    (
                        OperationPhase::VerifyingInstallation,
                        ProgressStage::Inspect,
                    ),
                    95,
                ),
            ],
            OperationRequest::ClearSignInData => &[],
        };
        let total_weight = weights
            .iter()
            .map(|(_, weight)| u64::from(*weight))
            .sum::<u64>();
        let mut bands = Vec::with_capacity(weights.len());
        let mut cursor = 0.0;
        for ((phase, stage), weight) in weights {
            let width = f64::from(*weight) / total_weight as f64;
            bands.push(ProgressBand {
                phase: *phase,
                stage: *stage,
                start: cursor,
                end: cursor + width,
            });
            cursor += width;
        }
        Self {
            request,
            started: Instant::now(),
            origins: ReconcileOrigins::default(),
            bands,
            last: 0,
            last_stage: ProgressStage::Inspect,
        }
    }

    fn report(
        &mut self,
        phase: OperationPhase,
        stage: ProgressStage,
        completed: u64,
        total: Option<u64>,
    ) -> OperationProgress {
        self.report_at(phase, stage, completed, total, self.started.elapsed())
    }

    fn report_at(
        &mut self,
        phase: OperationPhase,
        stage: ProgressStage,
        completed: u64,
        total: Option<u64>,
        elapsed: std::time::Duration,
    ) -> OperationProgress {
        let Some(band) = self.bands.iter().find(|band| {
            band.phase == phase
                && (band.stage == stage
                    || (phase == OperationPhase::VerifyingInstallation
                        && stage == ProgressStage::Verify
                        && band.stage == ProgressStage::Inspect))
        }) else {
            return OperationProgress {
                stage,
                completed: self.last,
                total: None,
            };
        };
        let Some(total) = total.filter(|total| *total > 0) else {
            return OperationProgress {
                stage,
                completed: self.last,
                total: None,
            };
        };
        let fraction = (completed as f64 / total as f64).clamp(0.0, 1.0);
        let position = if phase == OperationPhase::ReconcilingInstallation {
            self.origins
                .position(self.request, stage, fraction, total, elapsed.as_secs_f64())
        } else {
            None
        }
        .unwrap_or(band.start + (band.end - band.start) * fraction);
        let scaled = position * PROGRESS_SCALE as f64;
        let scaled = scaled
            .round()
            .clamp(self.last as f64, PROGRESS_SCALE as f64) as u64;
        self.last = scaled;
        self.last_stage = stage;
        OperationProgress {
            stage,
            completed: scaled,
            total: Some(PROGRESS_SCALE),
        }
    }

    /// The last determinate position, for phase transitions that carry no
    /// fresh byte progress of their own. Keeps non-interactive phases from
    /// regressing to an indeterminate bar.
    fn current(&self) -> OperationProgress {
        OperationProgress {
            stage: self.last_stage,
            completed: self.last,
            total: Some(PROGRESS_SCALE),
        }
    }
}

fn send_phase_with_progress(
    id: OperationId,
    request: OperationRequest,
    phase: OperationPhase,
    health: Option<HealthReport>,
    progress: &ProgressAggregator,
    events: &EventSender,
) {
    log::debug!("operation {id} phase: {}", phase.label());
    let _ = events.send(RunEvent::snapshot(OperationSnapshot {
        operation_id: Some(id),
        request: Some(request),
        phase,
        progress: Some(progress.current()),
        failure: None,
        health,
        local_installation: None,
        current_release_version: None,
        account: None,
    }));
}

#[allow(clippy::too_many_arguments)]
fn send_metadata(
    id: OperationId,
    request: OperationRequest,
    phase: OperationPhase,
    health: Option<HealthReport>,
    target: &dyn OperationTarget,
    local_installation: Option<LocalInstallInspection>,
    progress: Option<&ProgressAggregator>,
    events: &EventSender,
) {
    let _ = events.send(RunEvent::snapshot(OperationSnapshot {
        operation_id: Some(id),
        request: Some(request),
        phase,
        progress: progress.map(|progress| progress.current()),
        failure: None,
        health,
        local_installation,
        current_release_version: target.current_release_version().map(str::to_owned),
        account: None,
    }));
}

fn send_completed_with_metadata(
    id: OperationId,
    request: OperationRequest,
    health: HealthReport,
    target: &dyn OperationTarget,
    local_installation: Option<LocalInstallInspection>,
    events: &EventSender,
) {
    log::info!("operation {id} completed: {}", request.label());
    let _ = events.send(RunEvent::Terminal(Box::new(OperationSnapshot {
        operation_id: Some(id),
        request: Some(request),
        phase: OperationPhase::Completed,
        progress: None,
        failure: None,
        health: Some(health),
        local_installation,
        current_release_version: target.current_release_version().map(str::to_owned),
        account: None,
    })));
}

fn send_cancelled(id: OperationId, request: OperationRequest, events: &EventSender) {
    log::info!("operation {id} cancelled: {}", request.label());
    let _ = events.send(RunEvent::Terminal(Box::new(OperationSnapshot {
        operation_id: Some(id),
        request: Some(request),
        phase: OperationPhase::Cancelled,
        progress: None,
        failure: None,
        health: None,
        local_installation: None,
        current_release_version: None,
        account: None,
    })));
}

fn send_failed(
    id: OperationId,
    request: OperationRequest,
    failure: LauncherError,
    events: &EventSender,
) {
    log::error!(
        "operation {id} failed [{}]: {}",
        request.label(),
        failure.chain()
    );
    let _ = events.send(RunEvent::Terminal(Box::new(OperationSnapshot::failed(
        id, request, failure,
    ))));
}

fn cancelled_or(cancellation: &CancellationToken, failure: LauncherError) -> LauncherError {
    if cancellation.is_cancelled() {
        LauncherError::of(FailureCode::Cancelled)
    } else {
        failure
    }
}

fn map_authorization_failure(failure: AuthorizationFailure) -> LauncherError {
    match failure {
        AuthorizationFailure::Cancelled
        | AuthorizationFailure::Broker(crate::auth::BrokerFailure::Cancelled) => {
            LauncherError::of(FailureCode::Cancelled)
        }
        AuthorizationFailure::Broker(crate::auth::BrokerFailure::Unavailable) => {
            LauncherError::of(FailureCode::MissingPrerequisite)
        }
        AuthorizationFailure::TimedOut
        | AuthorizationFailure::Request(_)
        | AuthorizationFailure::Profile(_)
        | AuthorizationFailure::Broker(_)
        | AuthorizationFailure::Callback(_)
        | AuthorizationFailure::Identity(_) => LauncherError::of(FailureCode::Authentication),
    }
}

fn map_client_error(error: ClientError) -> LauncherError {
    let code = match error.failure {
        ClientFailure::Cancelled => FailureCode::Cancelled,
        ClientFailure::RuntimeUnavailable => FailureCode::RuntimeUnavailable,
        ClientFailure::SessionTrackingUnavailable => FailureCode::SessionTrackingUnavailable,
        ClientFailure::ProcessConflict => FailureCode::ProcessConflict,
        ClientFailure::InstallationNotCurrent => FailureCode::InstallationNotCurrent,
        ClientFailure::UnresolvedTransaction => FailureCode::UnresolvedTransaction,
        ClientFailure::AuthorizationRejected => FailureCode::Authentication,
        ClientFailure::MissingBootstrap | ClientFailure::MissingShippingExecutable => {
            FailureCode::MissingPrerequisite
        }
        ClientFailure::InvalidInstallPath
        | ClientFailure::EvidenceUnavailable
        | ClientFailure::ProcessStart
        | ClientFailure::BootstrapExited
        | ClientFailure::Timeout
        | ClientFailure::Supervision => FailureCode::Startup,
    };
    LauncherError::of(code).caused_by(error)
}

fn publish(
    mut snapshot: OperationSnapshot,
    current: &Arc<Mutex<OperationSnapshot>>,
    subscribers: &Arc<Mutex<Vec<mpsc::Sender<OperationSnapshot>>>>,
) {
    let mut current = current.lock().expect("operation state is not poisoned");
    if snapshot.local_installation.is_none() {
        snapshot.local_installation = current.local_installation.clone();
    }
    if snapshot.current_release_version.is_none() {
        snapshot.current_release_version = current.current_release_version.clone();
    }
    if snapshot.account.is_none() {
        snapshot.account = current.account.clone();
    }
    if snapshot.request == Some(OperationRequest::ClearSignInData)
        && snapshot.phase == OperationPhase::Completed
    {
        snapshot.account = None;
    }
    *current = snapshot.clone();
    drop(current);
    let mut subscribers = subscribers
        .lock()
        .expect("operation subscribers are not poisoned");
    subscribers.retain(|subscriber| subscriber.send(snapshot.clone()).is_ok());
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    #[derive(Clone)]
    struct ConcurrentTarget {
        reconcile_started: Arc<AtomicBool>,
        runtime_started: Arc<AtomicBool>,
        workers: Arc<AtomicUsize>,
    }

    impl TargetResolver for ConcurrentTarget {
        fn resolve(
            &self,
            _cancellation: &CancellationToken,
            _progress: &mut dyn FnMut(OperationProgress),
        ) -> Result<Box<dyn OperationTarget>, LauncherError> {
            Ok(Box::new(self.clone()))
        }
    }

    impl OperationTarget for ConcurrentTarget {
        fn inspect(
            &self,
            _cancellation: &CancellationToken,
            _progress: &mut dyn FnMut(OperationProgress),
        ) -> Result<HealthReport, LauncherError> {
            unreachable!()
        }

        fn reconcile(
            &self,
            workers: usize,
            _cancellation: &CancellationToken,
            _progress: &mut dyn FnMut(OperationProgress),
            _timings: Option<&mut ReconcileTimings>,
        ) -> Result<HealthReport, LauncherError> {
            self.workers.store(workers, Ordering::Release);
            self.reconcile_started.store(true, Ordering::Release);
            wait_for(&self.runtime_started)?;
            Ok(current_health())
        }
    }

    struct ConcurrentClient {
        reconcile_started: Arc<AtomicBool>,
        runtime_started: Arc<AtomicBool>,
    }

    impl ClientReadiness for ConcurrentClient {
        fn acquire_runtime(
            &self,
            _cancellation: &CancellationToken,
            _progress: &mut dyn FnMut(OperationProgress),
        ) -> Result<(), LauncherError> {
            self.runtime_started.store(true, Ordering::Release);
            wait_for(&self.reconcile_started)
        }

        fn launch_and_supervise(
            &self,
            _authorization: OperationAuthorization,
            _health: &HealthReport,
            _cancellation: &CancellationToken,
            _supervising: &mut dyn FnMut(OperationProgress),
        ) -> Result<(), ClientError> {
            unreachable!()
        }
    }

    fn wait_for(value: &AtomicBool) -> Result<(), LauncherError> {
        let deadline = Instant::now() + Duration::from_secs(1);
        while !value.load(Ordering::Acquire) {
            if Instant::now() >= deadline {
                return Err(LauncherError::of(FailureCode::Startup));
            }
            thread::yield_now();
        }
        Ok(())
    }

    fn current_health() -> HealthReport {
        HealthReport {
            classification: InstallationHealth::Current,
            damaged: Vec::new(),
            missing: Vec::new(),
            obsolete: Vec::new(),
        }
    }

    #[test]
    fn run_reconciles_with_three_workers_while_acquiring_runtime() {
        let reconcile_started = Arc::new(AtomicBool::new(false));
        let runtime_started = Arc::new(AtomicBool::new(false));
        let workers = Arc::new(AtomicUsize::new(0));
        let target = ConcurrentTarget {
            reconcile_started: Arc::clone(&reconcile_started),
            runtime_started: Arc::clone(&runtime_started),
            workers: Arc::clone(&workers),
        };
        let dependencies = Dependencies {
            client: Some(Arc::new(ConcurrentClient {
                reconcile_started,
                runtime_started,
            })),
            ..Dependencies::default()
        };
        let (tx, _receiver) = mpsc::channel();
        let events = EventSender { tx };

        resolve_and_reconcile_while_acquiring_runtime(
            1,
            OperationRequest::Run,
            &target,
            &CancellationToken::new(),
            &events,
            &dependencies,
            &mut ProgressAggregator::new(OperationRequest::Run),
        )
        .unwrap();

        assert_eq!(workers.load(Ordering::Acquire), 3);
    }

    #[test]
    fn run_overlaps_target_resolution_and_joins_runtime_on_resolution_failure() {
        struct ResolvingRuntime {
            target: ConcurrentTarget,
            resolve_started: AtomicBool,
            runtime_finished: AtomicBool,
            fail_resolution: bool,
        }

        impl TargetResolver for ResolvingRuntime {
            fn resolve(
                &self,
                _cancellation: &CancellationToken,
                _progress: &mut dyn FnMut(OperationProgress),
            ) -> Result<Box<dyn OperationTarget>, LauncherError> {
                self.resolve_started.store(true, Ordering::Release);
                // Neither branch can finish unless runtime acquisition overlaps resolution.
                wait_for(&self.target.runtime_started)?;
                if self.fail_resolution {
                    Err(LauncherError::of(FailureCode::RetryableNetwork))
                } else {
                    Ok(Box::new(self.target.clone()))
                }
            }
        }

        impl ClientReadiness for ResolvingRuntime {
            fn acquire_runtime(
                &self,
                cancellation: &CancellationToken,
                _progress: &mut dyn FnMut(OperationProgress),
            ) -> Result<(), LauncherError> {
                wait_for(&self.resolve_started)?;
                self.target.runtime_started.store(true, Ordering::Release);
                if self.fail_resolution {
                    let deadline = Instant::now() + Duration::from_secs(1);
                    while !cancellation.is_cancelled() {
                        assert!(Instant::now() < deadline, "resolution must cancel runtime");
                        thread::yield_now();
                    }
                }
                self.runtime_finished.store(true, Ordering::Release);
                cancellation.check()
            }

            fn launch_and_supervise(
                &self,
                _authorization: OperationAuthorization,
                _health: &HealthReport,
                _cancellation: &CancellationToken,
                _supervising: &mut dyn FnMut(OperationProgress),
            ) -> Result<(), ClientError> {
                unreachable!()
            }
        }

        for fail_resolution in [false, true] {
            let runtime = Arc::new(ResolvingRuntime {
                target: ConcurrentTarget {
                    reconcile_started: Arc::new(AtomicBool::new(false)),
                    runtime_started: Arc::new(AtomicBool::new(false)),
                    workers: Arc::new(AtomicUsize::new(0)),
                },
                resolve_started: AtomicBool::new(false),
                runtime_finished: AtomicBool::new(false),
                fail_resolution,
            });
            let dependencies = Dependencies {
                client: Some(runtime.clone()),
                ..Dependencies::default()
            };
            let (tx, _receiver) = mpsc::channel();
            let events = EventSender { tx };
            let cancellation = CancellationToken::new();
            let result = resolve_and_reconcile_while_acquiring_runtime(
                1,
                OperationRequest::Run,
                runtime.as_ref(),
                &cancellation,
                &events,
                &dependencies,
                &mut ProgressAggregator::new(OperationRequest::Run),
            );

            assert!(runtime.runtime_finished.load(Ordering::Acquire));
            assert_eq!(cancellation.is_cancelled(), fail_resolution);
            assert_eq!(
                runtime.target.reconcile_started.load(Ordering::Acquire),
                !fail_resolution
            );
            if fail_resolution {
                assert_eq!(
                    result.err().unwrap().classification(),
                    FailureCode::RetryableNetwork
                );
            } else {
                assert!(result.is_ok());
                assert_eq!(runtime.target.workers.load(Ordering::Acquire), 3);
            }
        }
    }

    #[test]
    fn unavailable_broker_is_a_missing_prerequisite() {
        assert_eq!(
            map_authorization_failure(AuthorizationFailure::Broker(
                crate::auth::BrokerFailure::Unavailable,
            )),
            LauncherError::of(FailureCode::MissingPrerequisite)
        );
    }

    #[test]
    fn unavailable_native_runtime_has_a_specific_launcher_error() {
        assert_eq!(
            map_client_error(ClientError {
                failure: ClientFailure::RuntimeUnavailable,
                cleanup: crate::client::CleanupStatus::NotNeeded,
            }),
            LauncherError::of(FailureCode::RuntimeUnavailable)
        );
    }

    #[test]
    fn run_progress_is_monotonic_across_bands_and_terminates_at_scale() {
        let mut aggregate = ProgressAggregator::new(OperationRequest::Run);
        let steps = [
            (
                OperationPhase::ResolvingTarget,
                ProgressStage::Inspect,
                2_u64,
                2_u64,
            ),
            (
                OperationPhase::ReconcilingInstallation,
                ProgressStage::Inspect,
                4,
                4,
            ),
            (
                OperationPhase::ReconcilingInstallation,
                ProgressStage::Download,
                0,
                100,
            ),
            (
                OperationPhase::ReconcilingInstallation,
                ProgressStage::Download,
                5,
                100,
            ),
            (
                OperationPhase::ReconcilingInstallation,
                ProgressStage::Download,
                41,
                41,
            ),
            (
                OperationPhase::ReconcilingInstallation,
                ProgressStage::Materialize,
                16,
                16,
            ),
            (
                OperationPhase::ReconcilingInstallation,
                ProgressStage::Verify,
                6,
                6,
            ),
            (
                OperationPhase::ReconcilingInstallation,
                ProgressStage::Commit,
                4,
                4,
            ),
            (
                OperationPhase::VerifyingInstallation,
                ProgressStage::Inspect,
                4,
                4,
            ),
            (
                OperationPhase::PreparingRuntime,
                ProgressStage::Download,
                8,
                8,
            ),
            (
                OperationPhase::PreparingRuntime,
                ProgressStage::VerifyArtifact,
                1,
                1,
            ),
            (
                OperationPhase::PreparingRuntime,
                ProgressStage::Extract,
                5,
                5,
            ),
            (
                OperationPhase::PreparingRuntime,
                ProgressStage::Configure,
                1,
                1,
            ),
            (
                OperationPhase::PreparingRuntime,
                ProgressStage::Bootstrap,
                3,
                3,
            ),
            (OperationPhase::StartingClient, ProgressStage::Start, 1, 1),
            (
                OperationPhase::SupervisingStartup,
                ProgressStage::Supervise,
                4,
                4,
            ),
        ];
        let mut previous = 0;
        for (phase, stage, completed, total) in steps {
            let progress = aggregate.report(phase, stage, completed, Some(total));
            let total = progress.total.expect("scaled progress carries a total");
            assert_eq!(total, PROGRESS_SCALE);
            assert!(progress.completed >= previous, "progress moved backwards");
            assert!(progress.completed <= total);
            previous = progress.completed;
        }
        assert_eq!(previous, PROGRESS_SCALE);
    }

    #[test]
    fn run_progress_skipping_a_stage_jumps_forward_not_backwards() {
        let mut aggregate = ProgressAggregator::new(OperationRequest::Run);
        let first = aggregate.report(
            OperationPhase::ReconcilingInstallation,
            ProgressStage::Inspect,
            1,
            Some(1),
        );
        assert!(first.completed > 0);
        let start = aggregate.report(
            OperationPhase::ReconcilingInstallation,
            ProgressStage::Download,
            0,
            Some(100),
        );
        assert!(start.completed >= first.completed);
        let end = aggregate.report(
            OperationPhase::ReconcilingInstallation,
            ProgressStage::Download,
            100,
            Some(100),
        );
        assert!(end.completed >= start.completed);
    }

    #[test]
    fn run_progress_overshoot_is_clamped_to_band_end() {
        let mut aggregate = ProgressAggregator::new(OperationRequest::Run);
        let report = aggregate.report(
            OperationPhase::PreparingRuntime,
            ProgressStage::VerifyArtifact,
            500,
            Some(100),
        );
        // VerifyArtifact owns the [0.85, 0.86) band; overshoot clamps to its
        // end rather than to the whole-scale 100%.
        assert_eq!(report.completed, 860_000);
        assert_eq!(report.total, Some(PROGRESS_SCALE));
    }

    #[test]
    fn run_progress_unknown_band_is_indeterminate() {
        let mut aggregate = ProgressAggregator::new(OperationRequest::Run);
        let report = aggregate.report(
            OperationPhase::AcquiringAuthorization,
            ProgressStage::Inspect,
            1,
            Some(1),
        );
        assert_eq!(report.total, None);
    }

    #[test]
    fn run_progress_phase_ping_keeps_the_last_determinate_position() {
        let mut aggregate = ProgressAggregator::new(OperationRequest::Run);
        aggregate.report(
            OperationPhase::ReconcilingInstallation,
            ProgressStage::Inspect,
            4,
            Some(4),
        );
        let ping = aggregate.current();
        assert_eq!(ping.total, Some(PROGRESS_SCALE));
        assert!(ping.completed > 0);
    }

    #[test]
    fn verifying_installation_verify_stage_maps_to_determinate_band() {
        for request in [OperationRequest::Inspect, OperationRequest::Verify] {
            let mut aggregate = ProgressAggregator::new(request);
            let resolved = aggregate.report(
                OperationPhase::ResolvingTarget,
                ProgressStage::Inspect,
                1,
                Some(1),
            );
            let half = aggregate.report(
                OperationPhase::VerifyingInstallation,
                ProgressStage::Verify,
                50,
                Some(100),
            );
            let done = aggregate.report(
                OperationPhase::VerifyingInstallation,
                ProgressStage::Verify,
                100,
                Some(100),
            );
            assert_eq!(half.stage, ProgressStage::Verify);
            assert_eq!(half.total, Some(PROGRESS_SCALE));
            assert!(half.completed > resolved.completed);
            assert!(done.completed > half.completed);
            assert_eq!(done.stage, ProgressStage::Verify);
        }
    }

    #[test]
    fn resumed_download_and_overlapping_staging_measure_only_new_bytes() {
        for stage in [ProgressStage::Download, ProgressStage::Materialize] {
            let mut progress = ProgressAggregator::new(OperationRequest::Ensure);
            let phase = OperationPhase::ReconcilingInstallation;
            let prior =
                progress.report_at(phase, ProgressStage::Inspect, 1, Some(1), Duration::ZERO);
            let mut sample = |bytes, seconds| {
                progress
                    .report_at(phase, stage, bytes, Some(100), Duration::from_secs(seconds))
                    .completed
            };
            assert_eq!(sample(50, 10), prior.completed);
            assert_eq!(sample(50, 20), prior.completed);
            // 25 new bytes in 40 seconds leaves another 40 seconds of work.
            let halfway = sample(75, 50);
            let mut fresh = ProgressAggregator::new(OperationRequest::Ensure);
            fresh.report_at(phase, stage, 0, Some(100), Duration::from_secs(10));
            let expected = fresh.report_at(phase, stage, 50, Some(100), Duration::from_secs(50));
            assert_eq!(halfway, expected.completed);
            assert!(halfway > prior.completed);
        }
    }

    #[test]
    fn slower_download_accounts_for_more_of_the_operation_at_equal_fraction() {
        for request in [OperationRequest::Ensure, OperationRequest::Run] {
            let halfway = |seconds| {
                let mut progress = ProgressAggregator::new(request);
                let phase = OperationPhase::ReconcilingInstallation;
                let stage = ProgressStage::Download;
                progress.report_at(phase, stage, 0, Some(100), Duration::ZERO);
                progress
                    .report_at(phase, stage, 50, Some(100), Duration::from_secs(seconds))
                    .completed
            };
            assert!(halfway(100) > halfway(20));
        }
    }

    #[test]
    fn commit_steps_do_not_seed_byte_progress_or_show_completion_during_cleanup() {
        for request in [OperationRequest::Ensure, OperationRequest::Run] {
            let mut progress = ProgressAggregator::new(request);
            let phase = OperationPhase::ReconcilingInstallation;
            let verified = progress.report_at(
                phase,
                ProgressStage::Verify,
                100,
                Some(100),
                Duration::from_secs(200),
            );
            let mut commit = |done, total, seconds| {
                progress
                    .report_at(
                        phase,
                        ProgressStage::Commit,
                        done,
                        Some(total),
                        Duration::from_secs(seconds),
                    )
                    .completed
            };
            for step in 1..=3 {
                assert_eq!(commit(step, 5, 200 + step), verified.completed);
            }
            assert_eq!(commit(90, 100, 210), verified.completed);
            let validated = commit(100, 100, 220);
            assert!(validated > verified.completed);
            assert!(validated <= PROGRESS_SCALE * 99 / 100);
            assert_eq!(commit(4, 5, 230), validated);
            if request == OperationRequest::Run {
                let starting = progress.report_at(
                    OperationPhase::StartingClient,
                    ProgressStage::Start,
                    1,
                    Some(1),
                    Duration::from_secs(235),
                );
                assert!(starting.completed > validated);
                assert!(starting.completed < PROGRESS_SCALE);
                let running = progress.report_at(
                    OperationPhase::SupervisingStartup,
                    ProgressStage::Supervise,
                    1,
                    Some(1),
                    Duration::from_secs(245),
                );
                assert_eq!(running.completed, PROGRESS_SCALE);
            }
        }
    }
}
