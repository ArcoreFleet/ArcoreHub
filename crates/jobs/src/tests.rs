use crate::journal::{Journal, TransitionFields, now_ms};
use crate::manager::*;
use crate::model::{JobRecord, JobState};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const APP: &str = "com.arcore.sample-jobs";
const OTHER: &str = "com.arcore.sample-notes";

/// Counts to `to`, checkpointing each step. Optional `fail_at`, `retryable`,
/// `panic_at`. Writes a scratch file to prove temp cleanup.
struct Count {
    policy: InterruptPolicy,
}

impl Executor for Count {
    fn interrupt_policy(&self) -> InterruptPolicy {
        self.policy
    }
    fn run(&self, ctx: JobContext) -> BoxFuture<Result<Value, JobFailure>> {
        Box::pin(async move {
            let to = ctx.params()["to"].as_u64().unwrap_or(5);
            let step = Duration::from_millis(ctx.params()["step_ms"].as_u64().unwrap_or(10));
            let start = ctx.checkpoint().and_then(|c| c["n"].as_u64()).unwrap_or(0);
            std::fs::write(ctx.temp_dir().join("work.tmp"), b"scratch")
                .map_err(|e| JobFailure::permanent(e.to_string()))?;
            for n in start + 1..=to {
                ctx.sleep(step).await?;
                if ctx.params()["fail_at"].as_u64() == Some(n) {
                    return Err(JobFailure::Failed {
                        message: format!("failed at {n}"),
                        retryable: ctx.params()["retryable"].as_bool().unwrap_or(false),
                    });
                }
                assert!(
                    ctx.params()["panic_at"].as_u64() != Some(n),
                    "deliberate panic"
                );
                ctx.save_checkpoint(&json!({ "n": n }), n as f64 / to as f64)?;
            }
            Ok(json!({ "counted": to, "resumed_from": start, "attempt": ctx.attempt() }))
        })
    }
}

/// Ignores stop requests entirely, to prove forced abort after the grace period.
struct Stubborn;

impl Executor for Stubborn {
    fn interrupt_policy(&self) -> InterruptPolicy {
        InterruptPolicy::RequireReview
    }
    fn run(&self, _ctx: JobContext) -> BoxFuture<Result<Value, JobFailure>> {
        Box::pin(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
    }
}

struct Env {
    db: PathBuf,
    temp: PathBuf,
}

impl Env {
    fn new() -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "arcore-jobs-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&root).expect("root");
        Self {
            db: root.join("jobs.db"),
            temp: root.join("tmp"),
        }
    }

    fn journal(&self) -> Journal {
        Journal::open(Connection::open(&self.db).expect("open")).expect("journal")
    }

    fn manager(
        &self,
        policy: InterruptPolicy,
        concurrency: u32,
        max_runtime: Duration,
    ) -> Arc<JobManager> {
        let mut m = JobManager::new(self.journal(), &self.temp, 4)
            .with_cancel_grace(Duration::from_millis(300));
        let limits = JobLimits {
            max_concurrency: concurrency,
            max_runtime,
        };
        m.register(APP, "count", Arc::new(Count { policy }), limits);
        m.register(APP, "stubborn", Arc::new(Stubborn), limits);
        Arc::new(m)
    }

    fn started(&self, policy: InterruptPolicy) -> Arc<JobManager> {
        let m = self.manager(policy, 2, Duration::from_secs(30));
        m.recover().expect("recover");
        tokio::spawn(m.clone().run_scheduler());
        m
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        if let Some(root) = self.db.parent() {
            let _ = std::fs::remove_dir_all(root);
        }
    }
}

async fn wait_state(m: &JobManager, id: &str, want: JobState) -> JobRecord {
    let start = Instant::now();
    loop {
        let rec = m.get(APP, id).expect("get");
        if rec.state == want {
            return rec;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "timed out waiting for {want}, job is {:?}",
            rec
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[test]
fn only_documented_transitions_are_legal() {
    use JobState::*;
    let legal = [
        (Queued, Running),
        (Queued, Cancelled),
        (Queued, Failed),
        (Running, Succeeded),
        (Running, Failed),
        (Running, Cancelled),
        (Running, Interrupted),
        (Running, Queued),
        (Interrupted, Queued),
        (Interrupted, Failed),
        (Interrupted, Cancelled),
    ];
    for from in JobState::ALL {
        for to in JobState::ALL {
            assert_eq!(
                from.can_transition_to(to),
                legal.contains(&(from, to)),
                "{from} -> {to}"
            );
        }
    }
    for t in [Succeeded, Failed, Cancelled] {
        assert!(t.is_terminal());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn job_runs_to_completion_and_cleans_up() {
    let env = Env::new();
    let m = env.started(InterruptPolicy::ResumeFromCheckpoint);
    let rec = m
        .submit(APP, "count", json!({"to": 5}), None)
        .expect("submit");
    let done = wait_state(&m, &rec.id, JobState::Succeeded).await;
    assert_eq!(done.attempt, 1);
    assert!((done.progress - 1.0).abs() < f64::EPSILON);
    assert_eq!(
        done.result,
        Some(json!({"counted": 5, "resumed_from": 0, "attempt": 1}))
    );
    assert!(!env.temp.join(&rec.id).exists(), "temp dir not cleaned");
}

#[tokio::test(flavor = "multi_thread")]
async fn duplicate_submissions_are_idempotent() {
    let env = Env::new();
    let m = env.manager(
        InterruptPolicy::ResumeFromCheckpoint,
        1,
        Duration::from_secs(30),
    );
    let a = m
        .submit(APP, "count", json!({"to": 3}), Some("k1".into()))
        .expect("a");
    let b = m
        .submit(APP, "count", json!({"to": 3}), Some("k1".into()))
        .expect("b");
    assert_eq!(a.id, b.id);
    assert!(matches!(
        m.submit(APP, "count", json!({"to": 4}), Some("k1".into())),
        Err(JobError::Conflict(_))
    ));
    // The same key in another app is a different job namespace.
    assert!(matches!(
        m.submit(OTHER, "count", json!({"to": 3}), Some("k1".into())),
        Err(JobError::UnknownType(_))
    ));
    assert_eq!(m.list(APP).expect("list").len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn submissions_are_validated() {
    let env = Env::new();
    let m = env.manager(
        InterruptPolicy::ResumeFromCheckpoint,
        1,
        Duration::from_secs(30),
    );
    assert!(matches!(
        m.submit(APP, "nope", json!({}), None),
        Err(JobError::UnknownType(_))
    ));
    assert!(matches!(
        m.submit(APP, "count", json!([1]), None),
        Err(JobError::Invalid(_))
    ));
    let big = json!({"x": "y".repeat(MAX_PARAMS_BYTES)});
    assert!(matches!(
        m.submit(APP, "count", big, None),
        Err(JobError::Invalid(_))
    ));
    assert!(matches!(
        m.submit(APP, "count", json!({}), Some(String::new())),
        Err(JobError::Invalid(_))
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn jobs_are_scoped_to_their_app() {
    let env = Env::new();
    let m = env.manager(
        InterruptPolicy::ResumeFromCheckpoint,
        1,
        Duration::from_secs(30),
    );
    let rec = m.submit(APP, "count", json!({}), None).expect("submit");
    assert!(matches!(m.get(OTHER, &rec.id), Err(JobError::NotFound)));
    assert!(matches!(m.cancel(OTHER, &rec.id), Err(JobError::NotFound)));
    assert!(m.list(OTHER).expect("list").is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn cancellation_of_queued_running_and_finished_jobs() {
    let env = Env::new();
    let m = env.manager(
        InterruptPolicy::ResumeFromCheckpoint,
        1,
        Duration::from_secs(30),
    );
    // Not started yet: cancelled immediately.
    let q = m
        .submit(APP, "count", json!({"to": 1000}), None)
        .expect("q");
    assert_eq!(
        m.cancel(APP, &q.id).expect("cancel").state,
        JobState::Cancelled
    );

    m.recover().expect("recover");
    tokio::spawn(m.clone().run_scheduler());
    let r = m
        .submit(APP, "count", json!({"to": 1000, "step_ms": 20}), None)
        .expect("r");
    wait_state(&m, &r.id, JobState::Running).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(env.temp.join(&r.id).join("work.tmp").exists());
    m.cancel(APP, &r.id).expect("cancel running");
    let c = wait_state(&m, &r.id, JobState::Cancelled).await;
    assert!(c.progress < 1.0);
    assert!(
        !env.temp.join(&r.id).exists(),
        "owned temp files not cleaned up"
    );
    assert!(matches!(
        m.cancel(APP, &r.id),
        Err(JobError::NotCancellable(JobState::Cancelled))
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn uncooperative_jobs_are_forcibly_stopped_after_grace() {
    let env = Env::new();
    let m = env.started(InterruptPolicy::ResumeFromCheckpoint);
    let rec = m.submit(APP, "stubborn", json!({}), None).expect("submit");
    wait_state(&m, &rec.id, JobState::Running).await;
    let t = Instant::now();
    m.cancel(APP, &rec.id).expect("cancel");
    let done = wait_state(&m, &rec.id, JobState::Cancelled).await;
    assert!(t.elapsed() < Duration::from_secs(3));
    assert!(done.message.unwrap_or_default().contains("forced"));
}

#[tokio::test(flavor = "multi_thread")]
async fn retryable_failures_retry_then_fail() {
    let env = Env::new();
    let m = env.started(InterruptPolicy::ResumeFromCheckpoint);
    let perm = m
        .submit(APP, "count", json!({"to": 3, "fail_at": 2}), None)
        .expect("perm");
    let p = wait_state(&m, &perm.id, JobState::Failed).await;
    assert_eq!(p.attempt, 1);
    assert_eq!(p.error.as_deref(), Some("failed at 2"));

    // Retryable: each retry resumes from the checkpoint before the failure, fails at
    // the same step again, and gives up after MAX_ATTEMPTS.
    let retry = m
        .submit(
            APP,
            "count",
            json!({"to": 3, "fail_at": 2, "retryable": true}),
            None,
        )
        .expect("retry");
    let r = wait_state(&m, &retry.id, JobState::Failed).await;
    assert_eq!(r.attempt, MAX_ATTEMPTS);
}

#[tokio::test(flavor = "multi_thread")]
async fn panicking_worker_fails_the_job_not_the_runtime() {
    let env = Env::new();
    let m = env.started(InterruptPolicy::ResumeFromCheckpoint);
    let bad = m
        .submit(APP, "count", json!({"to": 3, "panic_at": 2}), None)
        .expect("bad");
    let b = wait_state(&m, &bad.id, JobState::Failed).await;
    assert_eq!(b.error.as_deref(), Some("the job's worker crashed"));
    // The manager keeps working.
    let ok = m.submit(APP, "count", json!({"to": 2}), None).expect("ok");
    wait_state(&m, &ok.id, JobState::Succeeded).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn max_runtime_is_enforced() {
    let env = Env::new();
    let m = env.manager(
        InterruptPolicy::ResumeFromCheckpoint,
        1,
        Duration::from_millis(200),
    );
    m.recover().expect("recover");
    tokio::spawn(m.clone().run_scheduler());
    let rec = m
        .submit(APP, "count", json!({"to": 1000, "step_ms": 20}), None)
        .expect("submit");
    let f = wait_state(&m, &rec.id, JobState::Failed).await;
    assert!(f.error.unwrap_or_default().contains("maximum runtime"));
}

#[tokio::test(flavor = "multi_thread")]
async fn per_type_concurrency_is_bounded() {
    let env = Env::new();
    let m = env.manager(
        InterruptPolicy::ResumeFromCheckpoint,
        1,
        Duration::from_secs(30),
    );
    m.recover().expect("recover");
    tokio::spawn(m.clone().run_scheduler());
    let a = m
        .submit(APP, "count", json!({"to": 20, "step_ms": 20}), None)
        .expect("a");
    let b = m.submit(APP, "count", json!({"to": 2}), None).expect("b");
    wait_state(&m, &a.id, JobState::Running).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(m.get(APP, &b.id).expect("b").state, JobState::Queued);
    wait_state(&m, &b.id, JobState::Succeeded).await;
    assert_eq!(m.get(APP, &a.id).expect("a").state, JobState::Succeeded);
}

/// A job queued under a type this version does not register (the app changed, or a
/// development-only type is gone) can never run. It must fail, not stay "active".
#[tokio::test(flavor = "multi_thread")]
async fn queued_job_of_an_unregistered_type_fails_and_stops_counting_as_active() {
    let env = Env::new();
    let j = env.journal();
    let now = now_ms();
    let insert = |app: &str, job_type: &str| {
        let rec = JobRecord {
            id: uuid::Uuid::new_v4().to_string(),
            app_id: app.into(),
            job_type: job_type.into(),
            params: json!({}),
            idempotency_key: None,
            state: JobState::Queued,
            attempt: 0,
            progress: 0.0,
            message: None,
            result: None,
            error: None,
            checkpoint: None,
            created_at: now,
            updated_at: now,
        };
        j.insert(&rec).expect("insert");
        rec.id
    };
    let orphan = insert(APP, "removed-type");
    let other_app = insert(OTHER, "removed-type");
    let m = env.started(InterruptPolicy::ResumeFromCheckpoint);
    let rec = wait_state(&m, &orphan, JobState::Failed).await;
    assert!(
        rec.error
            .as_deref()
            .is_some_and(|e| e.contains("removed-type"))
    );
    // The same holds for another app's job; wait for its state the same way.
    let start = Instant::now();
    while m.get(OTHER, &other_app).expect("get").state != JobState::Failed {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "other app's job stayed queued"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(m.active_count(), 0, "nothing keeps the runtime alive");
    assert_eq!(m.active_count_for(APP), 0);
}

fn crashed_job(env: &Env, job_type: &str, checkpoint_n: u64) -> String {
    // Simulate a runtime crash: a job left in `running` with a saved checkpoint.
    let j = env.journal();
    let now = now_ms();
    let rec = JobRecord {
        id: uuid::Uuid::new_v4().to_string(),
        app_id: APP.into(),
        job_type: job_type.into(),
        params: json!({"to": 8}),
        idempotency_key: None,
        state: JobState::Queued,
        attempt: 0,
        progress: 0.0,
        message: None,
        result: None,
        error: None,
        checkpoint: None,
        created_at: now,
        updated_at: now,
    };
    j.insert(&rec).expect("insert");
    j.transition(
        &rec.id,
        JobState::Queued,
        JobState::Running,
        TransitionFields {
            increment_attempt: true,
            ..TransitionFields::default()
        },
    )
    .expect("start");
    j.report(
        &rec.id,
        Some(checkpoint_n as f64 / 8.0),
        None,
        Some(&json!({"n": checkpoint_n})),
    )
    .expect("checkpoint");
    rec.id
}

#[tokio::test(flavor = "multi_thread")]
async fn crash_recovery_resumes_safe_jobs_from_checkpoint() {
    let env = Env::new();
    let id = crashed_job(&env, "count", 5);
    let m = env.manager(
        InterruptPolicy::ResumeFromCheckpoint,
        1,
        Duration::from_secs(30),
    );
    let report = m.recover().expect("recover");
    assert_eq!(
        (report.interrupted, report.resumed, report.needs_review),
        (1, 1, 0)
    );
    tokio::spawn(m.clone().run_scheduler());
    let done = wait_state(&m, &id, JobState::Succeeded).await;
    assert_eq!(done.attempt, 2);
    assert_eq!(
        done.result,
        Some(json!({"counted": 8, "resumed_from": 5, "attempt": 2}))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn crash_recovery_does_not_blindly_repeat_uncertain_jobs() {
    let env = Env::new();
    let id = crashed_job(&env, "count", 3);
    let m = env.manager(InterruptPolicy::RequireReview, 1, Duration::from_secs(30));
    let report = m.recover().expect("recover");
    assert_eq!(
        (report.interrupted, report.resumed, report.needs_review),
        (1, 0, 1)
    );
    tokio::spawn(m.clone().run_scheduler());
    tokio::time::sleep(Duration::from_millis(300)).await;
    let rec = m.get(APP, &id).expect("get");
    assert_eq!(rec.state, JobState::Interrupted);
    assert_eq!(rec.attempt, 1, "must not have re-run");
    assert_eq!(
        m.cancel(APP, &id).expect("cancel").state,
        JobState::Cancelled
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn checkpoint_shutdown_interrupts_and_next_start_resumes() {
    let env = Env::new();
    let id;
    {
        let m = env.started(InterruptPolicy::ResumeFromCheckpoint);
        id = m
            .submit(APP, "count", json!({"to": 1000, "step_ms": 10}), None)
            .expect("submit")
            .id;
        wait_state(&m, &id, JobState::Running).await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        m.shutdown(ShutdownMode::Checkpoint).await;
        let rec = m.get(APP, &id).expect("get");
        assert_eq!(rec.state, JobState::Interrupted);
        assert!(rec.progress > 0.0);
        assert!(matches!(
            m.submit(APP, "count", json!({}), None),
            Err(JobError::ShuttingDown)
        ));
    }
    let m = env.manager(
        InterruptPolicy::ResumeFromCheckpoint,
        1,
        Duration::from_secs(30),
    );
    assert_eq!(m.recover().expect("recover").resumed, 1);
    let rec = m.get(APP, &id).expect("get");
    assert_eq!(rec.state, JobState::Queued);
    let resumed_from = rec
        .checkpoint
        .as_ref()
        .and_then(|c| c["n"].as_u64())
        .expect("checkpoint");
    assert!(resumed_from > 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_shutdown_cancels_running_and_queued() {
    let env = Env::new();
    let m = env.manager(
        InterruptPolicy::ResumeFromCheckpoint,
        1,
        Duration::from_secs(30),
    );
    m.recover().expect("recover");
    tokio::spawn(m.clone().run_scheduler());
    let a = m
        .submit(APP, "count", json!({"to": 1000, "step_ms": 10}), None)
        .expect("a");
    let b = m
        .submit(APP, "count", json!({"to": 1000}), None)
        .expect("b");
    wait_state(&m, &a.id, JobState::Running).await;
    m.shutdown(ShutdownMode::Cancel).await;
    assert_eq!(m.get(APP, &a.id).expect("a").state, JobState::Cancelled);
    assert_eq!(m.get(APP, &b.id).expect("b").state, JobState::Cancelled);
    assert_eq!(m.active_count(), 0);
}
