use crate::journal::{Journal, JournalError, TransitionFields, now_ms};
use crate::model::{JobRecord, JobState};
use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use thiserror::Error;
use tokio::sync::{Notify, watch};

/// Execution attempts allowed for retryable failures, including the first.
pub const MAX_ATTEMPTS: u32 = 3;
pub const DEFAULT_CANCEL_GRACE: Duration = Duration::from_secs(5);
pub const MAX_PARAMS_BYTES: usize = 64 * 1024;
pub const MAX_LIST: u32 = 100;
const MAX_IDEMPOTENCY_KEY: usize = 128;

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// What recovery may do with a job that was running when the runtime stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterruptPolicy {
    /// Safe to continue from the last checkpoint (no uncertain external effects).
    ResumeFromCheckpoint,
    /// May have had partial external effects; leave `interrupted` for review rather
    /// than repeating it blindly.
    RequireReview,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobFailure {
    /// The executor stopped because cancellation or shutdown was requested.
    Stopped,
    Failed {
        message: String,
        retryable: bool,
    },
}

impl JobFailure {
    pub fn permanent(message: impl Into<String>) -> Self {
        JobFailure::Failed {
            message: message.into(),
            retryable: false,
        }
    }
}

/// Runs one job type. Implementations must poll [`JobContext::stop_requested`] (or
/// use [`JobContext::sleep`]) so cancellation is cooperative; they are forcibly
/// aborted only after the cancel grace period.
pub trait Executor: Send + Sync + 'static {
    fn interrupt_policy(&self) -> InterruptPolicy;
    fn run(&self, ctx: JobContext) -> BoxFuture<Result<serde_json::Value, JobFailure>>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Signal {
    Run,
    Cancel,
    Shutdown,
}

/// Everything an executor may touch for one job run.
pub struct JobContext {
    id: String,
    app_id: String,
    params: serde_json::Value,
    checkpoint: Option<serde_json::Value>,
    attempt: u32,
    temp_dir: PathBuf,
    journal: Arc<Journal>,
    signal: watch::Receiver<Signal>,
}

impl JobContext {
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn app_id(&self) -> &str {
        &self.app_id
    }
    pub fn params(&self) -> &serde_json::Value {
        &self.params
    }
    /// The last checkpoint saved by a previous attempt, if any.
    pub fn checkpoint(&self) -> Option<&serde_json::Value> {
        self.checkpoint.as_ref()
    }
    pub fn attempt(&self) -> u32 {
        self.attempt
    }
    /// Job-owned scratch directory; removed when the job reaches a terminal state.
    pub fn temp_dir(&self) -> &Path {
        &self.temp_dir
    }

    pub fn stop_requested(&self) -> bool {
        *self.signal.borrow() != Signal::Run
    }

    fn check(&self) -> Result<(), JobFailure> {
        if self.stop_requested() {
            Err(JobFailure::Stopped)
        } else {
            Ok(())
        }
    }

    pub fn progress(&self, progress: f64, message: Option<&str>) -> Result<(), JobFailure> {
        self.check()?;
        self.journal
            .report(&self.id, Some(progress), message, None)
            .map_err(|e| JobFailure::Failed {
                message: format!("could not record progress: {e}"),
                retryable: true,
            })?;
        Ok(())
    }

    /// Persist a checkpoint (and progress) so an interrupted run can resume.
    pub fn save_checkpoint(
        &self,
        checkpoint: &serde_json::Value,
        progress: f64,
    ) -> Result<(), JobFailure> {
        self.check()?;
        self.journal
            .report(&self.id, Some(progress), None, Some(checkpoint))
            .map_err(|e| JobFailure::Failed {
                message: format!("could not save checkpoint: {e}"),
                retryable: true,
            })?;
        Ok(())
    }

    /// Sleep, returning early with `Stopped` if cancellation or shutdown is requested.
    pub async fn sleep(&self, d: Duration) -> Result<(), JobFailure> {
        self.check()?;
        let mut rx = self.signal.clone();
        tokio::select! {
            () = tokio::time::sleep(d) => Ok(()),
            _ = rx.wait_for(|s| *s != Signal::Run) => Err(JobFailure::Stopped),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JobLimits {
    pub max_concurrency: u32,
    pub max_runtime: Duration,
}

struct JobType {
    executor: Arc<dyn Executor>,
    limits: JobLimits,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutdownMode {
    /// Stop running jobs at a checkpoint; they resume on next start (DEC-03 Exit).
    Checkpoint,
    /// Cancel running and queued jobs.
    Cancel,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RecoveryReport {
    pub interrupted: usize,
    pub resumed: usize,
    pub needs_review: usize,
}

#[derive(Debug, Error)]
pub enum JobError {
    #[error("unknown job type {0}")]
    UnknownType(String),
    #[error("job not found")]
    NotFound,
    #[error("{0}")]
    Conflict(String),
    #[error("invalid job request: {0}")]
    Invalid(String),
    #[error("job is {0} and cannot be cancelled")]
    NotCancellable(JobState),
    #[error("the runtime is shutting down")]
    ShuttingDown,
    #[error(transparent)]
    Journal(#[from] JournalError),
}

struct Running {
    key: (String, String),
    signal: watch::Sender<Signal>,
}

pub struct JobManager {
    journal: Arc<Journal>,
    types: HashMap<(String, String), JobType>,
    temp_root: PathBuf,
    global_limit: usize,
    cancel_grace: Duration,
    running: Mutex<HashMap<String, Running>>,
    wake: Notify,
    shutting_down: AtomicBool,
}

impl JobManager {
    pub fn new(journal: Journal, temp_root: impl Into<PathBuf>, global_limit: usize) -> Self {
        Self {
            journal: Arc::new(journal),
            types: HashMap::new(),
            temp_root: temp_root.into(),
            global_limit: global_limit.max(1),
            cancel_grace: DEFAULT_CANCEL_GRACE,
            running: Mutex::new(HashMap::new()),
            wake: Notify::new(),
            shutting_down: AtomicBool::new(false),
        }
    }

    pub fn with_cancel_grace(mut self, grace: Duration) -> Self {
        self.cancel_grace = grace;
        self
    }

    /// Register the executor for one app's job type, with limits from its manifest.
    pub fn register(
        &mut self,
        app_id: &str,
        job_type: &str,
        executor: Arc<dyn Executor>,
        limits: JobLimits,
    ) {
        self.types.insert(
            (app_id.to_owned(), job_type.to_owned()),
            JobType { executor, limits },
        );
    }

    fn running(&self) -> std::sync::MutexGuard<'_, HashMap<String, Running>> {
        self.running
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Reconcile jobs left behind by an unexpected stop. Call once at startup, before
    /// the scheduler (JOB-05).
    pub fn recover(&self) -> Result<RecoveryReport, JobError> {
        let mut report = RecoveryReport::default();
        for rec in self.journal.list_in_state(JobState::Running)? {
            let fields = TransitionFields {
                message: Some("interrupted: the runtime stopped while this job was running".into()),
                ..TransitionFields::default()
            };
            if self
                .journal
                .transition(&rec.id, JobState::Running, JobState::Interrupted, fields)?
            {
                report.interrupted += 1;
            }
        }
        for rec in self.journal.list_in_state(JobState::Interrupted)? {
            let policy = self
                .types
                .get(&(rec.app_id.clone(), rec.job_type.clone()))
                .map(|t| t.executor.interrupt_policy());
            if policy == Some(InterruptPolicy::ResumeFromCheckpoint) {
                let fields = TransitionFields {
                    message: Some("resuming from the last checkpoint after interruption".into()),
                    ..TransitionFields::default()
                };
                if self.journal.transition(
                    &rec.id,
                    JobState::Interrupted,
                    JobState::Queued,
                    fields,
                )? {
                    report.resumed += 1;
                }
            } else {
                // Left `interrupted`: the owning app (or user) decides to cancel or
                // resubmit once the outcome has been reviewed.
                report.needs_review += 1;
            }
        }
        Ok(report)
    }

    /// Scheduler loop; run it on the runtime's async executor.
    pub async fn run_scheduler(self: Arc<Self>) {
        while !self.shutting_down.load(Ordering::SeqCst) {
            self.schedule_once();
            tokio::select! {
                () = self.wake.notified() => {}
                () = tokio::time::sleep(Duration::from_secs(1)) => {}
            }
        }
    }

    fn schedule_once(self: &Arc<Self>) {
        if self.shutting_down.load(Ordering::SeqCst) {
            return;
        }
        let Ok(queued) = self.journal.list_in_state(JobState::Queued) else {
            return;
        };
        let mut running = self.running();
        for rec in queued {
            if running.len() >= self.global_limit {
                break;
            }
            let key = (rec.app_id.clone(), rec.job_type.clone());
            let Some(jt) = self.types.get(&key) else {
                // Nothing here can run this job (the app was updated or removed, or a
                // development-only type is gone). Left queued it would count as active
                // work forever, keeping the runtime alive and blocking storage changes.
                let _ = self.journal.transition(
                    &rec.id,
                    JobState::Queued,
                    JobState::Failed,
                    TransitionFields {
                        message: Some("job type is not available in this version".into()),
                        error: Some(format!(
                            "this version of the app does not provide the job type {}",
                            rec.job_type
                        )),
                        ..TransitionFields::default()
                    },
                );
                continue;
            };
            let same_type = running.values().filter(|r| r.key == key).count();
            if same_type >= jt.limits.max_concurrency as usize {
                continue;
            }
            let started = self.journal.transition(
                &rec.id,
                JobState::Queued,
                JobState::Running,
                TransitionFields {
                    increment_attempt: true,
                    ..TransitionFields::default()
                },
            );
            if !matches!(started, Ok(true)) {
                continue;
            }
            let (tx, rx) = watch::channel(Signal::Run);
            running.insert(rec.id.clone(), Running { key, signal: tx });
            let me = self.clone();
            let exec = jt.executor.clone();
            let limits = jt.limits;
            tokio::spawn(async move { me.execute(rec, exec, limits, rx).await });
        }
    }

    async fn execute(
        self: Arc<Self>,
        rec: JobRecord,
        exec: Arc<dyn Executor>,
        limits: JobLimits,
        rx: watch::Receiver<Signal>,
    ) {
        let attempt = rec.attempt + 1;
        let temp_dir = self.temp_root.join(&rec.id);
        let _ = std::fs::create_dir_all(&temp_dir);
        let ctx = JobContext {
            id: rec.id.clone(),
            app_id: rec.app_id.clone(),
            params: rec.params.clone(),
            checkpoint: rec.checkpoint.clone(),
            attempt,
            temp_dir: temp_dir.clone(),
            journal: self.journal.clone(),
            signal: rx.clone(),
        };

        // Run in its own task so a panic is contained and the job can be aborted.
        let inner = tokio::spawn(exec.run(ctx));
        let abort = inner.abort_handle();
        let watchdog = {
            let abort = abort.clone();
            let mut rx = rx.clone();
            let grace = self.cancel_grace;
            tokio::spawn(async move {
                if rx.wait_for(|s| *s != Signal::Run).await.is_ok() {
                    tokio::time::sleep(grace).await;
                    abort.abort();
                }
            })
        };
        let outcome = tokio::time::timeout(limits.max_runtime, inner).await;
        watchdog.abort();
        let signal = *rx.borrow();

        let stopped = |signal: Signal| match signal {
            Signal::Cancel => (JobState::Cancelled, Some("cancelled".to_owned()), None),
            Signal::Shutdown => (
                JobState::Interrupted,
                Some("stopped for shutdown at a checkpoint; it will resume".to_owned()),
                None,
            ),
            Signal::Run => (
                JobState::Failed,
                None,
                Some("the job stopped without being asked to".to_owned()),
            ),
        };

        let mut fields = TransitionFields::default();
        let to = match outcome {
            Ok(Ok(Ok(value))) => {
                fields.result = Some(value);
                fields.progress = Some(1.0);
                fields.message = Some("completed".into());
                JobState::Succeeded
            }
            Ok(Ok(Err(JobFailure::Stopped))) => {
                let (to, msg, err) = stopped(signal);
                fields.message = msg;
                fields.error = err;
                to
            }
            Ok(Err(join)) if join.is_cancelled() => {
                let (to, msg, err) = stopped(signal);
                fields.message = msg.map(|m| format!("{m} (forced after {:?})", self.cancel_grace));
                fields.error = err;
                to
            }
            Ok(Ok(Err(JobFailure::Failed { message, retryable }))) => {
                if retryable && attempt < MAX_ATTEMPTS && signal == Signal::Run {
                    fields.message = Some(format!("retrying after attempt {attempt} failed"));
                    fields.error = Some(message);
                    JobState::Queued
                } else {
                    fields.error = Some(message);
                    JobState::Failed
                }
            }
            Ok(Err(_panic)) => {
                fields.error = Some("the job's worker crashed".into());
                JobState::Failed
            }
            Err(_elapsed) => {
                abort.abort();
                fields.error = Some(format!(
                    "exceeded its maximum runtime of {:?}",
                    limits.max_runtime
                ));
                JobState::Failed
            }
        };

        // Clean up owned scratch files *before* publishing a terminal state, so a job
        // observed as finished never still has temp files on disk. Results live in the
        // journal, never in the temp directory.
        if to.is_terminal() {
            let _ = std::fs::remove_dir_all(&temp_dir);
        }
        let _ = self
            .journal
            .transition(&rec.id, JobState::Running, to, fields);
        self.running().remove(&rec.id);
        self.wake.notify_one();
    }

    pub fn submit(
        &self,
        app_id: &str,
        job_type: &str,
        params: serde_json::Value,
        idempotency_key: Option<String>,
    ) -> Result<JobRecord, JobError> {
        if self.shutting_down.load(Ordering::SeqCst) {
            return Err(JobError::ShuttingDown);
        }
        if !self
            .types
            .contains_key(&(app_id.to_owned(), job_type.to_owned()))
        {
            return Err(JobError::UnknownType(job_type.to_owned()));
        }
        if !(params.is_object() || params.is_null()) {
            return Err(JobError::Invalid("params must be an object".into()));
        }
        if params.to_string().len() > MAX_PARAMS_BYTES {
            return Err(JobError::Invalid(format!(
                "params larger than {MAX_PARAMS_BYTES} bytes"
            )));
        }
        if let Some(k) = &idempotency_key {
            if k.is_empty() || k.len() > MAX_IDEMPOTENCY_KEY || k.chars().any(char::is_control) {
                return Err(JobError::Invalid("invalid idempotency key".into()));
            }
            if let Some(existing) = self.journal.find_idempotent(app_id, k)? {
                return if existing.job_type == job_type && existing.params == params {
                    Ok(existing)
                } else {
                    Err(JobError::Conflict(
                        "idempotency key already used for a different job".into(),
                    ))
                };
            }
        }
        let now = now_ms();
        let rec = JobRecord {
            id: uuid::Uuid::new_v4().to_string(),
            app_id: app_id.to_owned(),
            job_type: job_type.to_owned(),
            params,
            idempotency_key,
            state: JobState::Queued,
            attempt: 0,
            progress: 0.0,
            message: Some("queued".into()),
            result: None,
            error: None,
            checkpoint: None,
            created_at: now,
            updated_at: now,
        };
        self.journal.insert(&rec)?;
        self.wake.notify_one();
        Ok(rec)
    }

    /// A job, visible only to the app that owns it.
    pub fn get(&self, app_id: &str, id: &str) -> Result<JobRecord, JobError> {
        match self.journal.get(id)? {
            Some(rec) if rec.app_id == app_id => Ok(rec),
            _ => Err(JobError::NotFound),
        }
    }

    pub fn list(&self, app_id: &str) -> Result<Vec<JobRecord>, JobError> {
        Ok(self.journal.list_for_app(app_id, MAX_LIST)?)
    }

    pub fn cancel(&self, app_id: &str, id: &str) -> Result<JobRecord, JobError> {
        let rec = self.get(app_id, id)?;
        let cancelled = || TransitionFields {
            message: Some("cancelled".into()),
            ..TransitionFields::default()
        };
        match rec.state {
            JobState::Queued => {
                if !self.journal.transition(
                    id,
                    JobState::Queued,
                    JobState::Cancelled,
                    cancelled(),
                )? {
                    // Started meanwhile; cancel the running job instead.
                    self.signal(id, Signal::Cancel);
                }
            }
            JobState::Running => self.signal(id, Signal::Cancel),
            JobState::Interrupted => {
                self.journal.transition(
                    id,
                    JobState::Interrupted,
                    JobState::Cancelled,
                    cancelled(),
                )?;
                let _ = std::fs::remove_dir_all(self.temp_root.join(id));
            }
            terminal => return Err(JobError::NotCancellable(terminal)),
        }
        self.get(app_id, id)
    }

    fn signal(&self, id: &str, s: Signal) {
        if let Some(r) = self.running().get(id) {
            let _ = r.signal.send(s);
        }
    }

    /// Jobs that keep the runtime alive (queued or running).
    pub fn active_count(&self) -> usize {
        self.journal.count_active().unwrap_or(0)
    }

    /// Queued or running jobs of one app.
    pub fn active_count_for(&self, app_id: &str) -> usize {
        self.journal.count_active_for(app_id).unwrap_or(0)
    }

    pub fn running_count(&self) -> usize {
        self.running().len()
    }

    /// Stop accepting work and stop running jobs. Waits up to the cancel grace period
    /// plus one second for them to finish.
    pub async fn shutdown(&self, mode: ShutdownMode) {
        self.shutting_down.store(true, Ordering::SeqCst);
        self.wake.notify_one();
        let signal = match mode {
            ShutdownMode::Checkpoint => Signal::Shutdown,
            ShutdownMode::Cancel => Signal::Cancel,
        };
        for r in self.running().values() {
            let _ = r.signal.send(signal);
        }
        if mode == ShutdownMode::Cancel
            && let Ok(queued) = self.journal.list_in_state(JobState::Queued)
        {
            for rec in queued {
                let _ = self.journal.transition(
                    &rec.id,
                    JobState::Queued,
                    JobState::Cancelled,
                    TransitionFields {
                        message: Some("cancelled at exit".into()),
                        ..TransitionFields::default()
                    },
                );
            }
        }
        let deadline = tokio::time::Instant::now() + self.cancel_grace + Duration::from_secs(1);
        while self.running_count() > 0 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}
