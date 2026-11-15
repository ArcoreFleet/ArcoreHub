//! Development-fixture job executors for the sample spokes. Production runtimes
//! register none: spoke job code will run in restricted workers (JOB-06).

use arcore_jobs::manager::BoxFuture;
use arcore_jobs::{Executor, InterruptPolicy, JobContext, JobFailure};
use serde_json::{Value, json};
use std::time::Duration;

/// `com.arcore.sample-jobs` / `count-to`: counts to `to`, one step every `step_ms`,
/// checkpointing each step so it resumes after interruption. `fail_at` makes it fail
/// at that step, to exercise failure handling.
pub struct CountTo;

impl Executor for CountTo {
    fn interrupt_policy(&self) -> InterruptPolicy {
        // Counting has no external side effects, so resuming is always safe.
        InterruptPolicy::ResumeFromCheckpoint
    }

    fn run(&self, ctx: JobContext) -> BoxFuture<Result<Value, JobFailure>> {
        Box::pin(async move {
            let p = ctx.params();
            let to = p["to"].as_u64().unwrap_or(30);
            let step_ms = p["step_ms"].as_u64().unwrap_or(1000);
            if !(1..=10_000).contains(&to) || !(10..=5_000).contains(&step_ms) {
                return Err(JobFailure::permanent(
                    "count-to needs 1 <= to <= 10000 and 10 <= step_ms <= 5000",
                ));
            }
            let fail_at = p["fail_at"].as_u64();
            let start = ctx.checkpoint().and_then(|c| c["n"].as_u64()).unwrap_or(0);
            // Scratch output proves owned temp files are cleaned up at the end.
            std::fs::write(ctx.temp_dir().join("progress.txt"), start.to_string())
                .map_err(|e| JobFailure::permanent(format!("scratch file: {e}")))?;
            for n in start + 1..=to {
                ctx.sleep(Duration::from_millis(step_ms)).await?;
                if fail_at == Some(n) {
                    return Err(JobFailure::permanent(format!("asked to fail at {n}")));
                }
                let _ = std::fs::write(ctx.temp_dir().join("progress.txt"), n.to_string());
                ctx.save_checkpoint(&json!({ "n": n }), n as f64 / to as f64)?;
            }
            Ok(json!({ "counted": to, "resumed_from": start, "attempt": ctx.attempt() }))
        })
    }
}
