use std::sync::Arc;
use std::sync::atomic::Ordering;

use rustipp::backend::DeviceKey;
use serde::Serialize;
use tauri::State;

use crate::Desktop;

#[derive(Serialize)]
pub(crate) struct DiscoverySnapshot {
    ready: bool,
    error: Option<String>,
    devices: Vec<DeviceRow>,
    jobs: Vec<JobRow>,
}

#[derive(Serialize)]
struct DeviceRow {
    key: String,
    backend: String,
    name: String,
    ipp_path: Option<String>,
    address: Option<String>,
    online: bool,
    verified: bool,
    state: Option<String>,
    firmware: Option<String>,
    serial_number: Option<String>,
    battery: Option<u8>,
}

#[derive(Serialize)]
struct JobRow {
    id: i32,
    name: String,
    printer: Option<String>,
    state: String,
    pages: Option<u32>,
    progress: Option<u8>,
    stage: Option<String>,
    reason: String,
    detail: Option<String>,
}

fn device_key(backend: &str, key: &DeviceKey) -> String {
    match key {
        DeviceKey::Primary => format!("{backend}/"),
        DeviceKey::Named(key) => format!("{backend}/{key}"),
    }
}

#[tauri::command]
pub(crate) fn discovery_snapshot(desktop: State<'_, Arc<Desktop>>) -> DiscoverySnapshot {
    let receiver = desktop.registry.subscribe();
    let snapshot = receiver.borrow();
    let mut result = DiscoverySnapshot {
        ready: desktop.ready.load(Ordering::Relaxed),
        error: desktop.error.lock().unwrap().clone(),
        jobs: desktop
            .jobs
            .snapshot()
            .into_iter()
            .map(|job| JobRow {
                id: job.id,
                name: job.name,
                printer: snapshot
                    .printers
                    .get(&job.printer)
                    .map(|printer| printer.description.name.clone()),
                state: format!("{:?}", job.state),
                pages: job.pages.or(job.impressions),
                progress: job.progress,
                stage: job.stage,
                reason: job.reason.to_owned(),
                detail: job.error,
            })
            .collect(),
        devices: snapshot
            .devices
            .values()
            .map(|device| {
                let printer = device.printer_id.and_then(|id| snapshot.printers.get(&id));
                let telemetry = device.telemetry.as_ref();
                DeviceRow {
                    key: device_key(device.backend, &device.device_key),
                    backend: device.backend.to_owned(),
                    ipp_path: printer.map(|printer| printer.resource_path.clone()),
                    name: device.name.clone(),
                    address: device.address.clone(),
                    online: device.online,
                    verified: printer.is_some(),
                    state: printer.map(|printer| match printer.status.state {
                        rustipp::printer::PrinterState::Stopped(reason) => format!("{reason:?}"),
                        state => format!("{state:?}"),
                    }),
                    firmware: telemetry.and_then(|value| value.firmware_version.clone()),
                    serial_number: telemetry.and_then(|value| value.serial_number.clone()),
                    battery: telemetry.and_then(|value| value.battery_level),
                }
            })
            .collect(),
    };
    result
        .devices
        .sort_by_key(|device| device.backend != "virtual");
    result
}

#[tauri::command]
pub(crate) async fn refresh_devices(desktop: State<'_, Arc<Desktop>>) -> Result<(), String> {
    tokio::select! {
        () = desktop.shutdown.cancelled() => Err("MijiaIPP 正在退出".into()),
        result = desktop.manager.refresh_and_wait() => result.map_err(|error| error.to_string()),
    }
}
