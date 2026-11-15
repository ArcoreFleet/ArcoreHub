use serde::{Deserialize, Serialize};
use std::fmt;

/// Lifecycle (ARCHITECTURE.md, Jobs and execution):
///
/// ```text
/// queued -> running -> succeeded / failed / cancelled
///                   -> interrupted -> queued (resumed) / failed / cancelled
///           running -> queued (retry after a retryable failure)
/// queued -> cancelled
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
    Interrupted,
}

impl JobState {
    pub const ALL: [JobState; 6] = [
        JobState::Queued,
        JobState::Running,
        JobState::Succeeded,
        JobState::Failed,
        JobState::Cancelled,
        JobState::Interrupted,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            JobState::Queued => "queued",
            JobState::Running => "running",
            JobState::Succeeded => "succeeded",
            JobState::Failed => "failed",
            JobState::Cancelled => "cancelled",
            JobState::Interrupted => "interrupted",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|st| st.as_str() == s)
    }

    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            JobState::Succeeded | JobState::Failed | JobState::Cancelled
        )
    }

    /// Whether the job still needs the runtime (keeps it alive, counts as active).
    pub fn is_active(self) -> bool {
        matches!(self, JobState::Queued | JobState::Running)
    }

    pub fn can_transition_to(self, to: JobState) -> bool {
        use JobState::*;
        matches!(
            (self, to),
            (Queued, Running)
                | (Queued, Cancelled)
                // A queued job whose type this version no longer provides can never run.
                | (Queued, Failed)
                | (Running, Succeeded)
                | (Running, Failed)
                | (Running, Cancelled)
                | (Running, Interrupted)
                | (Running, Queued)
                | (Interrupted, Queued)
                | (Interrupted, Failed)
                | (Interrupted, Cancelled)
        )
    }
}

impl fmt::Display for JobState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The persisted job, as returned to the owning spoke.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobRecord {
    pub id: String,
    pub app_id: String,
    pub job_type: String,
    pub params: serde_json::Value,
    pub idempotency_key: Option<String>,
    pub state: JobState,
    /// Number of times execution has started (1 on the first run).
    pub attempt: u32,
    /// 0.0 to 1.0.
    pub progress: f64,
    pub message: Option<String>,
    pub result: Option<serde_json::Value>,
    pub error: Option<String>,
    #[serde(skip_serializing)]
    pub checkpoint: Option<serde_json::Value>,
    pub created_at: i64,
    pub updated_at: i64,
}
