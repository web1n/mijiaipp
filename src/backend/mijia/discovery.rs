use std::collections::BTreeMap;
use std::io;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::backend::{DeviceKey, Discovery, DiscoveryEvent};
use crate::printer::{PrinterState, StopReason};
use crate::transport::bluetooth::{BluetoothHub, MacAddress, PairedDevice};

use super::status::{map_mixed_status, mijia_offline_status, telemetry_from};

use super::{MijiaBackend, spp};

const NAME_PREFIX: &str = "米家口袋打印机Pro";
const MODEL_RICOTT: &str = "xiaomi.printer.ricott";
const PAIRED_POLL_INTERVAL: Duration = Duration::from_secs(12);

impl MijiaBackend {
    pub(super) async fn run_discovery(
        &self,
        mut discovery: Discovery,
        shutdown: CancellationToken,
    ) -> io::Result<()> {
        let (status_tx, mut status_rx) = mpsc::unbounded_channel();
        *self.status_tx.lock().unwrap() = Some(status_tx);

        let mut state = DiscoveryState::default();

        state.refresh_paired(&self.bluetooth).await;
        state.reconcile(self, &mut discovery, true).await;
        discovery.mark_ready();

        let now = tokio::time::Instant::now();
        let mut paired_tick =
            tokio::time::interval_at(now + PAIRED_POLL_INTERVAL, PAIRED_POLL_INTERVAL);
        paired_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                _ = paired_tick.tick() => {
                    state.refresh_paired(&self.bluetooth).await;
                    state.reconcile(self, &mut discovery, false).await;
                }
                Some((mac, status)) = status_rx.recv() => {
                    if let Some(entry) = state.tracked.get_mut(&mac) {
                        let is_online =
                            status.state != PrinterState::Stopped(StopReason::Offline);
                        entry.online = is_online;
                        if is_online {
                            entry.verified = true;
                        }
                        discovery.publish(DiscoveryEvent::Status {
                            key: DeviceKey::Named(mac.to_key()),
                            status,
                        });
                    }
                }
                refreshed = discovery.wait_refresh_generation() => {
                    let Some(generation) = refreshed else { break };
                    debug!("Manual refresh requested for Mijia backend");
                    state.refresh_paired(&self.bluetooth).await;
                    state.reconcile(self, &mut discovery, true).await;
                    discovery.finish_refresh(generation);
                }
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct DiscoveryState {
    paired: BTreeMap<MacAddress, PairedDevice>,
    paired_valid: bool,
    tracked: BTreeMap<MacAddress, TrackedPrinter>,
}

struct TrackedPrinter {
    name: String,
    online: bool,
    verified: bool,
}

impl DiscoveryState {
    async fn refresh_paired(&mut self, bluetooth: &BluetoothHub) {
        match bluetooth.paired_devices().await {
            Ok(list) => {
                self.paired = list.into_iter().map(|d| (d.mac, d)).collect();
                self.paired_valid = true;
            }
            Err(error) => {
                warn!(%error, "Unable to read paired Classic Bluetooth devices");
            }
        }
    }

    async fn reconcile(
        &mut self,
        backend: &MijiaBackend,
        discovery: &mut Discovery,
        force_probe: bool,
    ) {
        let mut all_candidates: BTreeMap<MacAddress, Option<String>> = BTreeMap::new();
        for (&mac, dev) in &self.paired {
            let is_mijia_name = dev
                .name
                .as_deref()
                .is_some_and(|n| n.starts_with(NAME_PREFIX));
            let was_verified = self.tracked.get(&mac).is_some_and(|t| t.verified);
            if is_mijia_name || was_verified {
                all_candidates.insert(mac, dev.name.clone());
            }
        }

        // Remove devices no longer paired in the operating system
        let gone: Vec<MacAddress> = self
            .tracked
            .keys()
            .copied()
            .filter(|mac| self.paired_valid && !all_candidates.contains_key(mac))
            .collect();
        for mac in gone {
            self.tracked.remove(&mac);
            discovery.publish(DiscoveryEvent::DeviceGone {
                key: DeviceKey::Named(mac.to_key()),
            });
        }

        for (mac, opt_name) in all_candidates {
            let key = DeviceKey::Named(mac.to_key());
            let name = opt_name.unwrap_or_else(|| format!("Mijia Pocket Printer Pro ({mac})"));

            let is_new = !self.tracked.contains_key(&mac);
            let entry = self.tracked.entry(mac).or_insert_with(|| TrackedPrinter {
                name: name.clone(),
                online: false,
                verified: false,
            });
            entry.name = name.clone();
            let online = entry.online;

            // Ensure observed record carries the Bluetooth MAC address
            discovery.publish(DiscoveryEvent::Observed {
                key: key.clone(),
                name: name.clone(),
                address: Some(mac.to_string()),
                online,
            });

            if force_probe || is_new {
                match spp::probe(&backend.bluetooth, mac).await {
                    Ok((info, mixed)) if info.model == MODEL_RICOTT => {
                        info!(
                            %mac,
                            model = %info.model,
                            fw = %info.fw_ver,
                            battery = ?mixed.battery_level,
                            category = %mixed.category,
                            sub_category = %mixed.sub_category,
                            error = mixed.error,
                            sensor = mixed.sensor,
                            "Verified paired Mijia printer"
                        );
                        if let Some(entry) = self.tracked.get_mut(&mac) {
                            entry.online = true;
                            entry.verified = true;
                        }
                        discovery.publish(DiscoveryEvent::Upsert {
                            key,
                            description: Box::new(backend.description_for(name)),
                            status: map_mixed_status(&mixed, Some(telemetry_from(&info, &mixed))),
                        });
                    }
                    Ok((info, _)) => {
                        warn!(%mac, model = %info.model, "Ignoring unsupported printer model");
                    }
                    Err(error) => {
                        debug!(%mac, %error, "Paired Mijia printer is currently unreachable");
                        if let Some(entry) = self.tracked.get_mut(&mac) {
                            entry.online = false;
                        }
                        discovery.publish(DiscoveryEvent::Upsert {
                            key,
                            description: Box::new(backend.description_for(name)),
                            status: mijia_offline_status(),
                        });
                    }
                }
            }
        }
    }
}
