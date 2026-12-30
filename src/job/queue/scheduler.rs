use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::io::AsyncSeekExt;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::warn;

use crate::backend::Backend;
use crate::job::{Document, Job, JobProgress, JobState, TEXT, text_pages};
use crate::printer::{Printer, PrinterRegistry, PrinterState, RegistrySnapshot};

use super::{HELD_TIMEOUT, Jobs, PrinterActivity, State};

const MAX_HISTORY: usize = 32;
const QUEUE_TIMEOUT: Duration = Duration::from_secs(300);
const PRINT_TIMEOUT: Duration = Duration::from_secs(300);

impl Jobs {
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
                let jobs = self.clone();
                workers.spawn(run_job(work, jobs, backend));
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

    pub(super) fn schedule(&self, snapshot: &RegistrySnapshot) -> Vec<Work> {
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
                    if !printer.status.accepting_jobs
                        && matches!(printer.status.state, PrinterState::Stopped(_)) =>
                {
                    entry.transition(JobState::Aborted, "aborted-by-system");
                }
                JobState::Pending
                    if (printer.status.state == PrinterState::Idle
                        || printer.status.accepting_jobs)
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

    pub(super) fn finish(&self, job: Job, outcome: io::Result<u32>) {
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
                    entry.job.pages = Some(impressions);
                    entry.job.impressions = Some(impressions);
                    entry.job.error = None;
                    entry.transition(JobState::Completed, "job-completed-successfully");
                }
                Err(error) => {
                    warn!(job_id = job.id, %error, "Print job failed");
                    entry.job.error = Some(error.to_string());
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

pub(super) struct Work {
    printer: Printer,
    pub(super) job: Job,
    document: Document,
    pub(super) cancellation: CancellationToken,
}

async fn run_job(mut work: Work, jobs: Jobs, backend: Arc<dyn Backend>) -> (Job, io::Result<u32>) {
    let progress = JobProgress::new(jobs.clone(), work.job.id);
    let operation = async {
        let selected = if work.document.format == TEXT {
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
        let total_pages = selected.saturating_mul(u32::from(work.job.settings.copies));
        jobs.update_pages(work.job.id, total_pages);
        progress.report_stage(10, "preparing");
        work.document.file.rewind().await?;
        backend
            .print(&work.printer, &work.job, &mut work.document, &progress)
            .await?;
        Ok(total_pages)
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
