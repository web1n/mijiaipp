mod scheduler;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::AsyncRead;
use tokio::sync::{Notify, Semaphore};
use tokio_util::sync::CancellationToken;
use tracing::info;
use uuid::Uuid;

use super::document::{Compression, UploadError, spool};
use super::id::JobIds;
use super::{Document, Job, JobOwner, JobState, PrintSettings, Upload};
use crate::printer::{Printer, PrinterState};

const MAX_ACTIVE: usize = 32;
const SPOOL_SLOTS: usize = 16;
const HELD_TIMEOUT: Duration = Duration::from_secs(super::HELD_TIMEOUT_SECS);

#[derive(Debug)]
pub(crate) enum QueueError {
    Busy,
    NotFound,
    Forbidden,
    NotPossible,
    MultipleDocuments,
    Io(io::Error),
}

#[derive(Clone)]
pub struct Jobs(Arc<Queue>);

struct Queue {
    state: Mutex<State>,
    wake: Notify,
    spool: Arc<Semaphore>,
    directory: PathBuf,
}

struct State {
    ids: JobIds,
    entries: BTreeMap<i32, Entry>,
    printers: HashMap<Uuid, PrinterActivity>,
    stopping: bool,
}

struct PrinterActivity {
    active_job: Option<i32>,
    changed_at: Instant,
}

struct Entry {
    job: Job,
    document: Option<Document>,
    cancellation: CancellationToken,
    receiving: bool,
    updated: Instant,
}

impl Jobs {
    pub fn new(state_dir: &Path) -> Self {
        Self(Arc::new(Queue {
            state: Mutex::new(State {
                ids: JobIds::new(state_dir),
                entries: BTreeMap::new(),
                printers: HashMap::new(),
                stopping: false,
            }),
            wake: Notify::new(),
            spool: Arc::new(Semaphore::new(SPOOL_SLOTS)),
            directory: state_dir.to_path_buf(),
        }))
    }

    pub(crate) async fn spool(
        &self,
        reader: &mut (impl AsyncRead + Unpin),
        format: String,
        cancellation: &CancellationToken,
        compression: Compression,
    ) -> Result<Option<Document>, UploadError> {
        spool(
            &self.0.directory,
            self.0.spool.clone(),
            reader,
            format,
            cancellation,
            compression,
        )
        .await
    }

    pub(crate) fn create(
        &self,
        printer: Uuid,
        name: String,
        owner: JobOwner,
        settings: PrintSettings,
        document: Option<Document>,
    ) -> Result<Job, QueueError> {
        let mut state = self.0.state.lock().unwrap();
        if state.stopping
            || state
                .entries
                .values()
                .filter(|entry| !entry.job.state.terminal())
                .count()
                >= MAX_ACTIVE
        {
            return Err(QueueError::Busy);
        }
        let id = state.ids.next().map_err(QueueError::Io)?;
        let now = Instant::now();
        let has_document = document.is_some();
        let job = Job {
            id,
            uuid: Uuid::new_v4(),
            printer,
            name,
            owner,
            settings,
            state: if has_document {
                JobState::Pending
            } else {
                JobState::Held
            },
            reason: if has_document {
                "none"
            } else {
                "job-data-insufficient"
            },
            error: None,
            created: now,
            processing: None,
            completed: None,
            pages: None,
            impressions: None,
            progress: None,
            stage: None,
            document_bytes: document.as_ref().map(|document| document.bytes),
            document_format: document
                .as_ref()
                .map(|document| document.supplied_format.clone()),
        };
        state.entries.insert(
            id,
            Entry {
                job: job.clone(),
                document,
                cancellation: CancellationToken::new(),
                receiving: false,
                updated: now,
            },
        );
        self.0.wake.notify_one();
        Ok(job)
    }

    pub(crate) fn begin_upload(
        &self,
        printer: Uuid,
        id: i32,
        owner: &JobOwner,
    ) -> Result<Upload, QueueError> {
        let mut state = self.0.state.lock().unwrap();
        if state.stopping {
            return Err(QueueError::Busy);
        }
        let entry = state.entry(printer, id)?;
        entry.authorize(owner)?;
        if entry.job.state != JobState::Held || entry.receiving {
            return Err(QueueError::NotPossible);
        }
        entry.receiving = true;
        Ok(Upload {
            jobs: self.clone(),
            id,
            cancellation: entry.cancellation.clone(),
        })
    }

    pub(crate) fn release_upload(&self, id: i32) {
        if let Some(entry) = self.0.state.lock().unwrap().entries.get_mut(&id) {
            entry.receiving = false;
        }
    }

    pub(crate) fn attach(
        &self,
        upload: &Upload,
        document: Option<Document>,
        last: bool,
    ) -> Result<Job, QueueError> {
        let mut state = self.0.state.lock().unwrap();
        let entry = state
            .entries
            .get_mut(&upload.id)
            .ok_or(QueueError::NotFound)?;
        if entry.job.state != JobState::Held {
            return Err(QueueError::NotPossible);
        }
        if let Some(document) = document {
            if entry.document.is_some() {
                return Err(QueueError::MultipleDocuments);
            }
            entry.job.document_bytes = Some(document.bytes);
            entry.job.document_format = Some(document.supplied_format.clone());
            entry.document = Some(document);
        } else if !last {
            return Err(QueueError::NotPossible);
        }
        entry.updated = Instant::now();
        if last {
            entry.seal();
        }
        let job = entry.job.clone();
        self.0.wake.notify_one();
        Ok(job)
    }

    pub(crate) fn close(&self, printer: Uuid, id: i32, owner: &JobOwner) -> Result<(), QueueError> {
        let mut state = self.0.state.lock().unwrap();
        let entry = state.entry(printer, id)?;
        entry.authorize(owner)?;
        if entry.job.state != JobState::Held || entry.receiving {
            return Err(QueueError::NotPossible);
        }
        entry.seal();
        self.0.wake.notify_one();
        Ok(())
    }

    pub(crate) fn get(&self, printer: Uuid, id: i32) -> Result<Job, QueueError> {
        Ok(self.0.state.lock().unwrap().entry(printer, id)?.job.clone())
    }

    pub fn snapshot(&self) -> Vec<Job> {
        self.0
            .state
            .lock()
            .unwrap()
            .entries
            .values()
            .rev()
            .map(|entry| entry.job.clone())
            .collect()
    }

    pub(crate) fn list(&self, printer: Uuid) -> Vec<Job> {
        self.0
            .state
            .lock()
            .unwrap()
            .entries
            .values()
            .filter(|entry| entry.job.printer == printer)
            .map(|entry| entry.job.clone())
            .collect()
    }

    pub(crate) fn printer_status(&self, printer: &Printer) -> (PrinterState, Instant, i32) {
        let state = self.0.state.lock().unwrap();
        let queued = state
            .entries
            .values()
            .filter(|entry| entry.job.printer == printer.id && !entry.job.state.terminal())
            .count() as i32;
        let (effective, changed_at) = match state.printers.get(&printer.id) {
            Some(activity) if printer.status.state == PrinterState::Idle => (
                if activity.active_job.is_some() {
                    PrinterState::Processing
                } else {
                    PrinterState::Idle
                },
                activity.changed_at.max(printer.state_changed_at),
            ),
            _ => (printer.status.state, printer.state_changed_at),
        };
        (effective, changed_at, queued)
    }

    pub(crate) fn update_pages(&self, id: i32, pages: u32) {
        if let Some(entry) = self.0.state.lock().unwrap().entries.get_mut(&id) {
            entry.job.pages = Some(pages);
        }
    }

    pub(crate) fn update_progress(&self, id: i32, percent: u8) {
        if let Some(entry) = self.0.state.lock().unwrap().entries.get_mut(&id)
            && entry.job.state == JobState::Processing
        {
            entry.job.progress = Some(percent.min(100));
        }
    }

    pub(crate) fn update_progress_stage(&self, id: i32, percent: u8, stage: &str) {
        if let Some(entry) = self.0.state.lock().unwrap().entries.get_mut(&id)
            && entry.job.state == JobState::Processing
        {
            entry.job.progress = Some(percent.min(100));
            entry.job.stage = Some(stage.to_owned());
        }
    }

    pub(crate) fn cancel(
        &self,
        printer: Uuid,
        id: i32,
        owner: &JobOwner,
    ) -> Result<(), QueueError> {
        self.cancel_many(printer, Some(&[id]), owner)
    }

    pub(crate) fn cancel_many(
        &self,
        printer: Uuid,
        ids: Option<&[i32]>,
        owner: &JobOwner,
    ) -> Result<(), QueueError> {
        let mut state = self.0.state.lock().unwrap();
        if let Some(ids) = ids {
            for id in ids {
                let entry = state.entry(printer, *id)?;
                entry.authorize(owner)?;
                if entry.job.state.terminal() {
                    return Err(QueueError::NotPossible);
                }
            }
        }
        for entry in state.entries.values_mut().filter(|entry| {
            entry.job.printer == printer
                && &entry.job.owner == owner
                && !entry.job.state.terminal()
                && ids.is_none_or(|ids| ids.contains(&entry.job.id))
        }) {
            entry.transition(JobState::Canceled, "job-canceled-by-user");
        }
        self.0.wake.notify_one();
        Ok(())
    }
}

impl State {
    fn entry(&mut self, printer: Uuid, id: i32) -> Result<&mut Entry, QueueError> {
        self.entries
            .get_mut(&id)
            .filter(|entry| entry.job.printer == printer)
            .ok_or(QueueError::NotFound)
    }
}

impl Entry {
    fn seal(&mut self) {
        if self.document.is_some() {
            self.transition(JobState::Pending, "none");
        } else {
            self.job.impressions = Some(0);
            self.transition(JobState::Completed, "job-completed-successfully");
        }
    }

    fn authorize(&self, owner: &JobOwner) -> Result<(), QueueError> {
        if &self.job.owner == owner {
            Ok(())
        } else {
            Err(QueueError::Forbidden)
        }
    }

    fn transition(&mut self, state: JobState, reason: &'static str) {
        self.updated = Instant::now();
        self.job.state = state;
        self.job.reason = reason;
        if state == JobState::Processing {
            self.job.processing = Some(self.updated);
            self.job.progress = Some(0);
            self.job.stage = Some("preparing".into());
        } else if state.terminal() {
            self.job.completed = Some(self.updated);
            self.job.stage = None;
            if state == JobState::Completed {
                self.job.progress = Some(100);
            }
            self.document = None;
            self.cancellation.cancel();
        }
        info!(job_id = self.job.id, ?state, "Print job state changed");
    }
}
