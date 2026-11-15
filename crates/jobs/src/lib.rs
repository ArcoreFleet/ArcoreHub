//! Durable background jobs (JOB-01 to JOB-05).
//!
//! - [`model`]: job states and the only legal transitions between them.
//! - [`journal`]: the persistent record of every job (an encrypted runtime database).
//! - [`manager`]: submission, scheduling, cancellation, crash recovery and shutdown.
//!
//! Exactly-once execution is not promised. After a crash, jobs whose executor can
//! resume from a checkpoint continue; jobs with possibly-incomplete external effects
//! stay `interrupted` for review instead of being blindly repeated.

pub mod journal;
pub mod manager;
pub mod model;

pub use journal::Journal;
pub use manager::{
    Executor, InterruptPolicy, JobContext, JobError, JobFailure, JobLimits, JobManager,
    ShutdownMode,
};
pub use model::{JobRecord, JobState};

#[cfg(test)]
mod tests;
