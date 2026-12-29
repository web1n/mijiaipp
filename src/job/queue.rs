use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncSeekExt};
use tokio::sync::{Notify, Semaphore};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use uuid::Uuid;

use super::document::{UploadError, spool};
use super::id::JobIds;
use super::{Document, Job, JobOwner, JobState, PrintSettings, Upload, text_pages};
use crate::backend::Backend;
use crate::printer::{Printer, PrinterRegistry, PrinterState, RegistrySnapshot};

const MAX_ACTIVE: usize = 128;
const MAX_HISTORY: usize = 256;
const SPOOL_SLOTS: usize = 16;
const HELD_TIMEOUT: Duration = Duration::from_secs(super::HELD_TIMEOUT_SECS);
const QUEUE_TIMEOUT: Duration = Duration::from_secs(300);
const PRINT_TIMEOUT: Duration = Duration::from_secs(120);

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
    ) -> Result<Option<Document>, UploadError> {
        spool(
            &self.0.directory,
            self.0.spool.clone(),
            reader,
            format,
            cancellation,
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
            created: now,
            processing: None,
            completed: None,
            impressions: None,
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

    pub async fn run(
        &self,
        registry: &PrinterRegistry,
        backend: Arc<dyn Backend>,
        shutdown: CancellationToken,
    ) {
        let mut snapshots = registry.subscribe();
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        let mut workers = JoinSet::new();
        while !shutdown.is_cancelled() {
            let snapshot = snapshots.borrow_and_update().clone();
            for work in self.schedule(&snapshot) {
                let backend = backend.clone();
                workers.spawn(run_job(work, backend));
            }
            tokio::select! {
                biased;
                () = shutdown.cancelled() => break,
                result = workers.join_next(), if !workers.is_empty() => {
                    if let Some(Ok((job, outcome))) = result {
                        self.finish(job, outcome);
                    }
                }
                result = snapshots.changed() => if result.is_err() { break },
                () = self.0.wake.notified() => {},
                _ = tick.tick() => {},
            }
        }
        {
            let mut state = self.0.state.lock().unwrap();
            state.stopping = true;
            for entry in state.entries.values_mut() {
                if !entry.job.state.terminal() {
                    entry.transition(JobState::Aborted, "aborted-by-system");
                }
            }
        }
        workers.shutdown().await;
    }

    fn schedule(&self, snapshot: &RegistrySnapshot) -> Vec<Work> {
        let mut state = self.0.state.lock().unwrap();
        let State {
            entries, printers, ..
        } = &mut *state;
        printers.retain(|id, activity| {
            activity.active_job.is_some() || snapshot.printers.contains_key(id)
        });
        let mut ready = Vec::new();
        for entry in entries.values_mut() {
            if entry.job.state.terminal() {
                continue;
            }
            let Some(printer) = snapshot.printers.get(&entry.job.printer) else {
                entry.transition(JobState::Aborted, "aborted-by-system");
                continue;
            };
            match entry.job.state {
                JobState::Held if !entry.receiving && entry.updated.elapsed() >= HELD_TIMEOUT => {
                    entry.transition(JobState::Aborted, "aborted-by-system");
                }
                JobState::Pending if entry.updated.elapsed() >= QUEUE_TIMEOUT => {
                    entry.transition(JobState::Aborted, "aborted-by-system");
                }
                JobState::Processing
                    if matches!(printer.status.state, PrinterState::Stopped(_)) =>
                {
                    entry.transition(JobState::Aborted, "aborted-by-system");
                }
                JobState::Pending
                    if printer.status.state == PrinterState::Idle
                        && printers
                            .get(&printer.id)
                            .is_none_or(|activity| activity.active_job.is_none()) =>
                {
                    entry.transition(JobState::Processing, "job-printing");
                    printers.insert(
                        printer.id,
                        PrinterActivity {
                            active_job: Some(entry.job.id),
                            changed_at: entry.updated,
                        },
                    );
                    ready.push(Work {
                        printer: printer.clone(),
                        job: entry.job.clone(),
                        document: entry.document.take().expect("Pending job has a document"),
                        cancellation: entry.cancellation.clone(),
                    });
                }
                _ => {}
            }
        }
        let expired: Vec<_> = entries
            .values()
            .rev()
            .filter(|entry| {
                entry.job.state.terminal()
                    && printers
                        .get(&entry.job.printer)
                        .and_then(|activity| activity.active_job)
                        != Some(entry.job.id)
            })
            .skip(MAX_HISTORY)
            .map(|entry| entry.job.id)
            .collect();
        for id in expired {
            entries.remove(&id);
        }
        ready
    }

    fn finish(&self, job: Job, outcome: io::Result<u32>) {
        let mut state = self.0.state.lock().unwrap();
        if let Some(activity) = state.printers.get_mut(&job.printer) {
            activity.active_job = None;
            activity.changed_at = Instant::now();
        }
        if let Some(entry) = state.entries.get_mut(&job.id)
            && entry.job.state == JobState::Processing
        {
            match outcome {
                Ok(impressions) => {
                    entry.job.impressions = Some(impressions);
                    entry.transition(JobState::Completed, "job-completed-successfully");
                }
                Err(error) => {
                    warn!(job_id = job.id, %error, "Print job failed");
                    let reason = if error.kind() == io::ErrorKind::InvalidData {
                        "document-format-error"
                    } else {
                        "aborted-by-system"
                    };
                    entry.transition(JobState::Aborted, reason);
                }
            }
        }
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
        } else if state.terminal() {
            self.job.completed = Some(self.updated);
            self.document = None;
            self.cancellation.cancel();
        }
        info!(job_id = self.job.id, ?state, "Print job state changed");
    }
}

struct Work {
    printer: Printer,
    job: Job,
    document: Document,
    cancellation: CancellationToken,
}

async fn run_job(mut work: Work, backend: Arc<dyn Backend>) -> (Job, io::Result<u32>) {
    let operation = async {
        let selected = if work.document.format == super::TEXT {
            let pages = text_pages(&mut work.document.file).await?;
            if work.job.settings.page_ranges.is_empty() {
                pages
            } else {
                work.job
                    .settings
                    .page_ranges
                    .iter()
                    .filter(|range| *range.start() <= pages)
                    .map(|range| (*range.end()).min(pages) - range.start() + 1)
                    .sum()
            }
        } else {
            crate::document::prepare(
                &mut work.document,
                &work.job,
                &work.printer.description.capabilities,
                &work.cancellation,
            )
            .await?
        };
        work.document.file.rewind().await?;
        backend
            .print(&work.printer, &work.job, &mut work.document)
            .await?;
        Ok(selected.saturating_mul(u32::from(work.job.settings.copies)))
    };
    let result = tokio::select! {
        biased;
        () = work.cancellation.cancelled() => Err(io::Error::new(io::ErrorKind::Interrupted, "Print job canceled")),
        result = tokio::time::timeout(PRINT_TIMEOUT, operation) => {
            result.unwrap_or_else(|_| Err(io::Error::new(io::ErrorKind::TimedOut, "Print job timed out")))
        }
    };
    (work.job, result)
}

#[cfg(test)]
mod tests {
    use std::num::{NonZeroU8, NonZeroU16};

    use super::*;
    use crate::backend::VirtualBackend;
    use crate::job::TEXT;

    #[tokio::test]
    async fn serializes_each_printer_and_preserves_cancellation_when_a_worker_exits() {
        let directory = tempfile::tempdir().unwrap();
        let jobs = Jobs::new(directory.path());
        let registry = PrinterRegistry::new(Uuid::new_v4());
        let mut snapshots = registry.subscribe();
        let shutdown = CancellationToken::new();
        let backend =
            VirtualBackend::new(NonZeroU16::new(300).unwrap(), NonZeroU8::new(2).unwrap());
        let discovery = registry.discover(&backend, shutdown.clone());
        tokio::pin!(discovery);
        tokio::select! {
            result = &mut discovery => panic!("Discovery ended: {result:?}"),
            result = snapshots.changed() => result.unwrap(),
        }
        let snapshot = snapshots.borrow().clone();
        let mut ids = snapshot.printers.keys().copied();
        let first = ids.next().unwrap();
        let second = ids.next().unwrap();
        let printer = &snapshot.printers[&first];
        let initial_status = jobs.printer_status(printer);
        assert_eq!(initial_status.0, PrinterState::Idle);
        let owner = JobOwner {
            address: "127.0.0.1".parse().unwrap(),
            name: "test".into(),
        };
        let mut submitted = Vec::new();
        for printer in [first, first, second] {
            let document = jobs
                .spool(&mut b"page".as_slice(), TEXT.into(), &shutdown)
                .await
                .unwrap();
            submitted.push(
                jobs.create(
                    printer,
                    "Test".into(),
                    owner.clone(),
                    PrintSettings {
                        copies: 1,
                        page_ranges: Vec::new(),
                        orientation: None,
                        media: None,
                        resolution: None,
                        color: None,
                        quality: None,
                        sides: None,
                    },
                    document,
                )
                .unwrap(),
            );
        }
        let active = jobs.schedule(&snapshot);
        let processing_status = jobs.printer_status(printer);
        assert_eq!(processing_status.0, PrinterState::Processing);
        assert!(processing_status.1 >= initial_status.1);
        assert_eq!(
            active.iter().map(|work| work.job.id).collect::<Vec<_>>(),
            [submitted[0].id, submitted[2].id]
        );
        assert_eq!(
            jobs.get(first, submitted[1].id).unwrap().state,
            JobState::Pending
        );
        jobs.cancel(first, submitted[0].id, &owner).unwrap();
        assert!(active[0].cancellation.is_cancelled());
        assert!(jobs.schedule(&snapshot).is_empty());
        assert_eq!(jobs.printer_status(printer).1, processing_status.1);

        jobs.finish(active[0].job.clone(), Ok(1));
        let idle_status = jobs.printer_status(printer);
        assert_eq!(idle_status.0, PrinterState::Idle);
        assert!(idle_status.1 >= processing_status.1);
        let next = jobs.schedule(&snapshot);
        assert_eq!(
            next.iter().map(|work| work.job.id).collect::<Vec<_>>(),
            [submitted[1].id]
        );
        assert_eq!(
            jobs.get(first, submitted[0].id).unwrap().state,
            JobState::Canceled
        );
        let held = jobs
            .create(
                first,
                "Unclosed job".into(),
                owner,
                submitted[0].settings.clone(),
                None,
            )
            .unwrap();
        jobs.0
            .state
            .lock()
            .unwrap()
            .entries
            .get_mut(&held.id)
            .unwrap()
            .updated -= HELD_TIMEOUT;
        assert!(jobs.schedule(&snapshot).is_empty());
        let timed_out = jobs.get(first, held.id).unwrap();
        assert_eq!(timed_out.state, JobState::Aborted);
        assert_eq!(timed_out.reason, "aborted-by-system");
        shutdown.cancel();
        discovery.await.unwrap();
    }
}
