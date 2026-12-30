use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;
use std::time::Instant;

use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tracing::info;
use uuid::Uuid;

use super::{ObservedDevice, Printer, PrinterState, PrinterStatus, StopReason};
use crate::backend::{Backend, DeviceKey, Discovery, DiscoveryEvent, validate_backend_name};

#[derive(Clone)]
pub struct PrinterRegistry {
    namespace: Uuid,
    snapshots: watch::Sender<Arc<RegistrySnapshot>>,
}

#[derive(Clone, Debug, Default)]
pub struct RegistrySnapshot {
    pub revision: u64,
    pub printers: BTreeMap<Uuid, Printer>,
    pub devices: BTreeMap<(&'static str, DeviceKey), ObservedDevice>,
}

impl PrinterRegistry {
    pub fn new(namespace: Uuid) -> Self {
        let (snapshots, _) = watch::channel(Arc::new(RegistrySnapshot::default()));
        Self {
            namespace,
            snapshots,
        }
    }

    pub fn subscribe(&self) -> watch::Receiver<Arc<RegistrySnapshot>> {
        self.snapshots.subscribe()
    }

    pub fn devices(&self) -> Vec<ObservedDevice> {
        self.snapshots.borrow().devices.values().cloned().collect()
    }

    pub async fn discover(
        &self,
        backend: &dyn Backend,
        shutdown: CancellationToken,
    ) -> io::Result<()> {
        let (_tx, refresh) = watch::channel(0);
        self.discover_with_options(backend, refresh, None, None, shutdown)
            .await
    }

    pub(crate) async fn discover_with_options(
        &self,
        backend: &dyn Backend,
        refresh: watch::Receiver<u64>,
        refresh_completed: Option<watch::Sender<u64>>,
        ready: Option<tokio::sync::oneshot::Sender<()>>,
        shutdown: CancellationToken,
    ) -> io::Result<()> {
        let name = backend.name();
        validate_backend_name(name)?;

        let discovery = Discovery {
            registry: self.clone(),
            backend: name,
            refresh,
            refresh_completed,
            ready,
        };
        let result = backend.discover(discovery, shutdown.clone()).await;
        if !shutdown.is_cancelled() {
            self.mark_backend_offline(name);
        }
        result
    }

    pub(crate) fn apply(&self, backend: &'static str, event: DiscoveryEvent) {
        let backend_namespace = Uuid::new_v5(&self.namespace, backend.as_bytes());
        let key = match &event {
            DiscoveryEvent::Observed { key, .. }
            | DiscoveryEvent::DeviceGone { key }
            | DiscoveryEvent::Upsert { key, .. }
            | DiscoveryEvent::Status { key, .. }
            | DiscoveryEvent::Removed { key } => key,
        };
        let id = match key {
            DeviceKey::Primary => Uuid::new_v5(&backend_namespace, b""),
            DeviceKey::Named(key) => {
                Uuid::new_v5(&backend_namespace, format!("device:{key}").as_bytes())
            }
        };
        let mut change_summary: Option<String> = None;
        let changed = self.snapshots.send_if_modified(|snapshot| {
            match event {
                DiscoveryEvent::Observed {
                    key,
                    name,
                    address,
                    online,
                } => {
                    let device_id = (backend, key.clone());
                    let existing_printer = snapshot.printers.contains_key(&id);
                    let printer_id = existing_printer.then_some(id);
                    let telemetry = if online {
                        snapshot
                            .devices
                            .get(&device_id)
                            .and_then(|device| device.telemetry.clone())
                    } else {
                        None
                    };
                    let observed = ObservedDevice {
                        backend,
                        device_key: key,
                        name: name.clone(),
                        address,
                        online,
                        printer_id,
                        telemetry,
                    };
                    if snapshot.devices.get(&device_id) == Some(&observed) {
                        return false;
                    }
                    let snapshot = Arc::make_mut(snapshot);
                    snapshot.devices.insert(device_id, observed);
                    change_summary = Some(format!(
                        "Observed device updated name={name:?} online={online}"
                    ));
                }
                DiscoveryEvent::DeviceGone { key } => {
                    let device_id = (backend, key);
                    let had_device = snapshot.devices.contains_key(&device_id);
                    let had_printer = snapshot.printers.contains_key(&id);
                    if !had_device && !had_printer {
                        return false;
                    }
                    let snapshot = Arc::make_mut(snapshot);
                    snapshot.devices.remove(&device_id);
                    snapshot.printers.remove(&id);
                    change_summary = Some("Device removed from catalog and printers".into());
                }
                DiscoveryEvent::Upsert {
                    key,
                    description,
                    mut status,
                } => {
                    let device_id = (backend, key.clone());
                    let online = status.state != PrinterState::Stopped(StopReason::Offline);
                    if !online {
                        status.telemetry = None;
                    }
                    let previous = snapshot.printers.get(&id);
                    let configured_at = previous
                        .filter(|printer| printer.description == *description)
                        .map_or_else(Instant::now, |printer| printer.configured_at);
                    let state_changed_at = previous
                        .filter(|printer| printer.status.same_state(&status))
                        .map_or_else(Instant::now, |printer| printer.state_changed_at);
                    let queue_name = match &key {
                        DeviceKey::Primary => backend.into(),
                        DeviceKey::Named(_) => format!("{backend}/{id}"),
                    };
                    let existing_address = snapshot
                        .devices
                        .get(&device_id)
                        .and_then(|device| device.address.clone());
                    let observed = ObservedDevice {
                        backend,
                        device_key: key.clone(),
                        name: description.name.clone(),
                        address: existing_address,
                        online,
                        printer_id: Some(id),
                        telemetry: status.telemetry.clone(),
                    };
                    let state_desc = status.state;
                    let accepting_jobs = status.accepting_jobs;
                    let printer_name = description.name.clone();
                    let printer = Printer {
                        id,
                        backend,
                        device_key: key,
                        resource_path: format!("/ipp/{queue_name}"),
                        discovery_path: format!("/ipp/print/{queue_name}"),
                        description: *description,
                        configured_at,
                        state_changed_at,
                        status,
                    };
                    if previous == Some(&printer)
                        && snapshot.devices.get(&device_id) == Some(&observed)
                    {
                        return false;
                    }
                    let snapshot = Arc::make_mut(snapshot);
                    snapshot.printers.insert(id, printer);
                    snapshot.devices.insert(device_id, observed);
                    change_summary = Some(format!(
                        "Printer updated name={printer_name:?} state={state_desc:?} accepting_jobs={accepting_jobs}"
                    ));
                }
                DiscoveryEvent::Status { key, mut status } => {
                    let Some(printer) = snapshot.printers.get(&id) else {
                        return false;
                    };
                    let online = status.state != PrinterState::Stopped(StopReason::Offline);
                    if !online {
                        status.telemetry = None;
                    }
                    if printer.status == status {
                        return false;
                    }
                    let state_desc = status.state;
                    let accepting_jobs = status.accepting_jobs;
                    let telemetry = status.telemetry.clone();
                    let snapshot = Arc::make_mut(snapshot);
                    snapshot
                        .printers
                        .get_mut(&id)
                        .unwrap()
                        .update_status(status);
                    if let Some(device) = snapshot.devices.get_mut(&(backend, key)) {
                        device.online = online;
                        device.telemetry = telemetry;
                    }
                    change_summary = Some(format!(
                        "Printer status changed state={state_desc:?} accepting_jobs={accepting_jobs}"
                    ));
                }
                DiscoveryEvent::Removed { key } => {
                    let device_id = (backend, key);
                    if !snapshot.printers.contains_key(&id) {
                        return false;
                    }
                    let snapshot = Arc::make_mut(snapshot);
                    snapshot.printers.remove(&id);
                    if let Some(device) = snapshot.devices.get_mut(&device_id) {
                        device.printer_id = None;
                        device.telemetry = None;
                        if device.address.is_none() {
                            snapshot.devices.remove(&device_id);
                        }
                    }
                    change_summary = Some("Printer removed from available list".into());
                }
            }
            Arc::make_mut(snapshot).revision += 1;
            true
        });
        if changed {
            let detail = change_summary
                .as_deref()
                .unwrap_or("Printer registry updated");
            info!(backend, printer_id = %id, "{detail}");
        }
    }

    fn mark_backend_offline(&self, backend: &str) {
        let offline = PrinterStatus::offline();
        self.snapshots.send_if_modified(|snapshot| {
            let has_online_printer = snapshot
                .printers
                .values()
                .any(|printer| printer.backend == backend && printer.status != offline);
            let has_online_device = snapshot
                .devices
                .values()
                .any(|device| device.backend == backend && device.online);
            if !has_online_printer && !has_online_device {
                return false;
            }

            let snapshot = Arc::make_mut(snapshot);
            for printer in snapshot.printers.values_mut() {
                if printer.backend == backend {
                    printer.update_status(offline.clone());
                }
            }
            for device in snapshot.devices.values_mut() {
                if device.backend == backend {
                    device.online = false;
                    device.telemetry = None;
                }
            }
            snapshot.revision += 1;
            true
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::printer::{PrinterCapabilities, PrinterDescription, PrinterState};
    use std::num::NonZeroU16;

    fn device(name: &str, key: DeviceKey) -> DiscoveryEvent {
        DiscoveryEvent::Upsert {
            key,
            description: Box::new(PrinterDescription {
                name: name.into(),
                make_and_model: "Test Printer".into(),
                site: Default::default(),
                capabilities: PrinterCapabilities {
                    media: Vec::new(),
                    input_trays: Vec::new(),
                    resolutions: Vec::new(),
                    color_modes: Vec::new(),
                    qualities: Vec::new(),
                    output_bins: Vec::new(),
                    sides: Vec::new(),
                    document_formats: Vec::new(),
                    copies: NonZeroU16::MIN..=NonZeroU16::MIN,
                    pages_per_minute: None,
                    color_pages_per_minute: None,
                },
            }),
            status: PrinterStatus {
                state: PrinterState::Idle,
                accepting_jobs: true,
                ready_media: Vec::new(),
                telemetry: None,
            },
        }
    }

    #[test]
    fn keeps_identity_through_updates_disconnect_and_removal() {
        let registry = PrinterRegistry::new(Uuid::new_v4());
        let mut snapshots = registry.subscribe();

        registry.apply("example", device("Initial", DeviceKey::Primary));
        let first = snapshots
            .borrow_and_update()
            .printers
            .values()
            .next()
            .unwrap()
            .clone();
        registry.apply("example", device("Initial", DeviceKey::Primary));
        assert!(!snapshots.has_changed().unwrap());

        registry.apply(
            "example",
            DiscoveryEvent::Status {
                key: DeviceKey::Primary,
                status: PrinterStatus::offline(),
            },
        );
        assert_eq!(
            snapshots.borrow().printers[&first.id].status,
            PrinterStatus::offline()
        );
        assert_eq!(
            snapshots.borrow().printers[&first.id].configured_at,
            first.configured_at
        );

        registry.apply("example", device("Initial", DeviceKey::Primary));
        assert_eq!(
            snapshots.borrow().printers[&first.id].configured_at,
            first.configured_at
        );

        let mut renamed = device("Renamed", DeviceKey::Primary);
        if let DiscoveryEvent::Upsert { description, .. } = &mut renamed {
            description.capabilities.copies = NonZeroU16::MIN..=NonZeroU16::new(2).unwrap();
        }
        registry.apply("example", renamed);
        {
            let snapshot = snapshots.borrow();
            let printer = &snapshot.printers[&first.id];
            assert_eq!(printer.description.name, "Renamed");
            assert_eq!(printer.description.capabilities.copies.end().get(), 2);
            assert_eq!(printer.status.state, PrinterState::Idle);
            assert_eq!(printer.resource_path, first.resource_path);
            assert!(printer.configured_at >= first.configured_at);
        }

        registry.apply(
            "example",
            DiscoveryEvent::Removed {
                key: DeviceKey::Primary,
            },
        );
        assert!(snapshots.borrow().printers.is_empty());

        registry.apply("example", device("Renamed", DeviceKey::Primary));
        assert_eq!(
            snapshots.borrow().printers[&first.id].resource_path,
            first.resource_path
        );
        assert_eq!(snapshots.borrow().revision, 6);
    }

    #[test]
    fn separates_backends_and_multiple_devices_within_one_backend() {
        let registry = PrinterRegistry::new(Uuid::new_v4());
        let snapshots = registry.subscribe();

        for backend in ["first", "second"] {
            registry.apply(
                backend,
                device("A", DeviceKey::Named("same-local-key".into())),
            );
        }
        registry.apply("first", device("B", DeviceKey::Named("another-key".into())));
        registry.mark_backend_offline("first");

        let snapshot = snapshots.borrow();
        assert_eq!(snapshot.printers.len(), 3);
        for printer in snapshot.printers.values() {
            assert!(printer.resource_path.ends_with(&printer.id.to_string()));
            assert_eq!(printer.status.accepting_jobs, printer.backend == "second");
        }
    }

    #[test]
    fn registers_observed_devices_after_verification() {
        let registry = PrinterRegistry::new(Uuid::new_v4());
        let snapshots = registry.subscribe();
        let key = DeviceKey::Named("f0:13:c1:7c:7f:47".into());

        registry.apply(
            "mijia",
            DiscoveryEvent::Observed {
                key: key.clone(),
                name: "Mijia Pocket Printer Pro".into(),
                address: Some("F0:13:C1:7C:7F:47".into()),
                online: true,
            },
        );
        assert!(snapshots.borrow().printers.is_empty());
        assert_eq!(registry.devices().len(), 1);
        assert!(registry.devices()[0].printer_id.is_none());

        registry.apply("mijia", device("Mijia Pocket Printer Pro", key.clone()));
        assert_eq!(snapshots.borrow().printers.len(), 1);
        assert!(registry.devices()[0].printer_id.is_some());

        registry.apply("mijia", DiscoveryEvent::DeviceGone { key });
        assert!(snapshots.borrow().printers.is_empty());
        assert!(registry.devices().is_empty());
    }

    #[test]
    fn stores_live_telemetry_and_clears_it_when_offline() {
        use crate::printer::DeviceTelemetry;

        let registry = PrinterRegistry::new(Uuid::new_v4());
        let snapshots = registry.subscribe();
        let key = DeviceKey::Named("f0:13:c1:7c:7f:47".into());
        let telemetry = DeviceTelemetry {
            firmware_version: Some("2.1.2_0041".into()),
            battery_level: Some(85),
            ..Default::default()
        };

        let mut event = device("Mijia Pocket Printer Pro", key.clone());
        if let DiscoveryEvent::Upsert { status, .. } = &mut event {
            status.telemetry = Some(telemetry.clone());
        }
        registry.apply("mijia", event);

        let snapshot = snapshots.borrow().clone();
        let printer = snapshot.printers.values().next().unwrap();
        assert_eq!(printer.status.telemetry.as_ref(), Some(&telemetry));
        assert_eq!(registry.devices()[0].telemetry.as_ref(), Some(&telemetry));

        // Online BLE observation preserves existing telemetry
        registry.apply(
            "mijia",
            DiscoveryEvent::Observed {
                key: key.clone(),
                name: "Mijia Pocket Printer Pro".into(),
                address: Some("F0:13:C1:7C:7F:47".into()),
                online: true,
            },
        );
        assert_eq!(registry.devices()[0].telemetry.as_ref(), Some(&telemetry));

        // Going offline clears telemetry from both printer and observed device
        registry.apply(
            "mijia",
            DiscoveryEvent::Status {
                key,
                status: PrinterStatus::offline(),
            },
        );
        let snapshot = snapshots.borrow().clone();
        let printer = snapshot.printers.values().next().unwrap();
        assert!(printer.status.telemetry.is_none());
        assert!(registry.devices()[0].telemetry.is_none());
    }
}
