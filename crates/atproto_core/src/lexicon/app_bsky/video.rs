//! `app.bsky.video.*` video transcode job status and upload limit schemas.

use serde::{Deserialize, Serialize};

use crate::error::{AtprotoError, Result};
use crate::lexicon::Validate;
use crate::repo::BlobRef;
use crate::syntax::Did;

/// Video processing job status (`app.bsky.video.defs#jobStatus`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobStatus {
    pub job_id: String,
    pub did: Did,
    /// E.g. `"JOB_STATE_COMPLETED"`, `"JOB_STATE_FAILED"`, `"JOB_STATE_CREATED"`, `"JOB_STATE_ENCODING"`.
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob: Option<BlobRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl JobStatus {
    pub fn validate(&self) -> Result<()> {
        const SCHEMA: &str = "app.bsky.video.defs#jobStatus";
        if self.job_id.is_empty() {
            return Err(AtprotoError::lexicon(SCHEMA, "jobId must not be empty"));
        }
        if let Some(p) = self.progress
            && p > 100
        {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!("progress {p} must be in 0..=100"),
            ));
        }
        Ok(())
    }
}

impl Validate for JobStatus {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Output of `app.bsky.video.getUploadLimits`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadLimits {
    pub can_upload: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_daily_videos: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_daily_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Output of `app.bsky.video.getJobStatus`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetJobStatusOutput {
    pub job_status: JobStatus,
}
