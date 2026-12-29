mod document;
mod id;
mod queue;

use std::net::IpAddr;
use std::ops::RangeInclusive;
use std::time::Instant;

use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::printer::{ColorMode, Resolution, Sides};

pub use document::{Document, TEXT};
pub(crate) use document::{UploadError, text_pages};
pub use queue::Jobs;
pub(crate) const HELD_TIMEOUT_SECS: u64 = 60;
pub(crate) use queue::QueueError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum JobState {
    Pending = 3,
    Held = 4,
    Processing = 5,
    Canceled = 7,
    Aborted = 8,
    Completed = 9,
}

impl JobState {
    pub fn terminal(self) -> bool {
        matches!(self, Self::Canceled | Self::Aborted | Self::Completed)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobOwner {
    pub address: IpAddr,
    pub name: String,
}

#[derive(Clone, Debug)]
pub struct PrintSettings {
    pub copies: u16,
    pub page_ranges: Vec<RangeInclusive<u32>>,
    pub media: Option<String>,
    pub resolution: Option<Resolution>,
    pub color: Option<ColorMode>,
    pub sides: Option<Sides>,
}

#[derive(Clone, Debug)]
pub struct Job {
    pub id: i32,
    pub printer: Uuid,
    pub name: String,
    pub owner: JobOwner,
    pub settings: PrintSettings,
    pub state: JobState,
    pub reason: &'static str,
    pub created: Instant,
    pub processing: Option<Instant>,
    pub completed: Option<Instant>,
    pub impressions: Option<u32>,
    pub document_bytes: Option<u64>,
    pub document_format: Option<String>,
}

pub(crate) struct Upload {
    jobs: Jobs,
    id: i32,
    pub cancellation: CancellationToken,
}

impl Drop for Upload {
    fn drop(&mut self) {
        self.jobs.release_upload(self.id);
    }
}
