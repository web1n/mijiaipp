mod document;
mod id;
mod page;
mod queue;

use std::net::IpAddr;
use std::ops::RangeInclusive;
use std::time::Instant;

use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::printer::{ColorMode, PrintQuality, Resolution, Sides};

pub(crate) use document::{Compression, UploadError, text_pages};
pub use document::{Document, TEXT};
pub use page::PageOverride;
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
    pub orientation: Option<Orientation>,
    pub scaling: Option<PrintScaling>,
    pub copies: u16,
    pub page_ranges: Vec<RangeInclusive<u32>>,
    pub overrides: Vec<PageOverride>,
    pub media: Option<String>,
    pub resolution: Option<Resolution>,
    pub color: Option<ColorMode>,
    pub quality: Option<PrintQuality>,
    pub output_bin: Option<String>,
    pub sides: Option<Sides>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PrintScaling {
    Auto,
    AutoFit,
    Fill,
    Fit,
}

impl PrintScaling {
    pub(crate) const SUPPORTED: [(&'static str, Self); 4] = [
        ("auto", Self::Auto),
        ("auto-fit", Self::AutoFit),
        ("fill", Self::Fill),
        ("fit", Self::Fit),
    ];

    pub(crate) fn from_ipp(keyword: &str) -> Option<Self> {
        Self::SUPPORTED
            .into_iter()
            .find(|(name, _)| *name == keyword)
            .map(|(_, scaling)| scaling)
    }

    pub(crate) fn as_ipp(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::AutoFit => "auto-fit",
            Self::Fill => "fill",
            Self::Fit => "fit",
        }
    }
}

impl PrintSettings {
    pub(crate) fn includes_page(&self, page: u32) -> bool {
        self.page_ranges.is_empty() || self.page_ranges.iter().any(|range| range.contains(&page))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(i32)]
pub enum Orientation {
    Portrait = 3,
    Landscape = 4,
    ReverseLandscape = 5,
    ReversePortrait = 6,
}

impl Orientation {
    pub(crate) const VALUES: [Self; 4] = [
        Self::Portrait,
        Self::Landscape,
        Self::ReverseLandscape,
        Self::ReversePortrait,
    ];

    pub(crate) fn from_ipp(value: i32) -> Option<Self> {
        Self::VALUES
            .into_iter()
            .find(|orientation| *orientation as i32 == value)
    }
}

#[derive(Clone, Debug)]
pub struct Job {
    pub id: i32,
    pub uuid: Uuid,
    pub printer: Uuid,
    pub name: String,
    pub owner: JobOwner,
    pub settings: PrintSettings,
    pub state: JobState,
    pub reason: &'static str,
    pub error: Option<String>,
    pub created: Instant,
    pub processing: Option<Instant>,
    pub completed: Option<Instant>,
    pub pages: Option<u32>,
    pub impressions: Option<u32>,
    pub progress: Option<u8>,
    pub stage: Option<String>,
    pub document_bytes: Option<u64>,
    pub document_format: Option<String>,
}

#[derive(Clone)]
pub struct JobProgress {
    jobs: Jobs,
    job_id: i32,
}

impl JobProgress {
    pub(crate) fn new(jobs: Jobs, job_id: i32) -> Self {
        Self { jobs, job_id }
    }

    pub fn report(&self, percent: u8) {
        self.jobs.update_progress(self.job_id, percent.min(100));
    }

    pub fn report_stage(&self, percent: u8, stage: &str) {
        self.jobs
            .update_progress_stage(self.job_id, percent.min(100), stage);
    }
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
