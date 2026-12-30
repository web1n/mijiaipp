use std::num::{NonZeroU8, NonZeroU16};

use super::*;
use crate::backend::VirtualBackend;
use crate::job::TEXT;
use crate::printer::PrinterRegistry;

#[tokio::test]
async fn serializes_each_printer_and_preserves_cancellation_when_a_worker_exits() {
    let directory = tempfile::tempdir().unwrap();
    let jobs = Jobs::new(directory.path());
    let registry = PrinterRegistry::new(Uuid::new_v4());
    let mut snapshots = registry.subscribe();
    let shutdown = CancellationToken::new();
    let backend = VirtualBackend::new(NonZeroU16::new(300).unwrap(), NonZeroU8::new(2).unwrap());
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
            .spool(
                &mut b"page".as_slice(),
                TEXT.into(),
                &shutdown,
                Compression::None,
            )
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
                    overrides: Vec::new(),
                    orientation: None,
                    scaling: None,
                    media: None,
                    resolution: None,
                    color: None,
                    quality: None,
                    output_bin: None,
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
