mod crypto;
mod frame;
mod protocol;
mod render;

use std::collections::BTreeMap;
use std::io;
use std::num::NonZeroU16;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use super::{Backend, DeviceKey, Discovery, DiscoveryEvent};
use crate::job::{Document, Job, JobProgress};
use crate::printer::{
    ColorMode, DeviceTelemetry, InputTray, Margins, Media, PrintQuality, Printer,
    PrinterCapabilities, PrinterDescription, PrinterSite, PrinterState, PrinterStatus, Resolution,
    Sides, StopReason,
};
use crate::transport::bluetooth::{BluetoothHub, MacAddress, PairedDevice, SPP_UUID};

use protocol::{MijiaClient, MixedStatus, PrinterDeviceInfo};

const NAME_PREFIX: &str = "米家口袋打印机Pro";
const MODEL_RICOTT: &str = "xiaomi.printer.ricott";
const PAIRED_POLL_INTERVAL: Duration = Duration::from_secs(12);

pub struct MijiaBackend {
    bluetooth: Arc<BluetoothHub>,
    site: PrinterSite,
    status_tx: StdMutex<Option<mpsc::UnboundedSender<(MacAddress, PrinterStatus)>>>,
}

impl MijiaBackend {
    pub fn new(bluetooth: Arc<BluetoothHub>) -> Self {
        Self {
            bluetooth,
            site: PrinterSite::default(),
            status_tx: StdMutex::new(None),
        }
    }

    pub fn with_site(mut self, site: PrinterSite) -> Self {
        self.site = site;
        self
    }

    fn description_for(&self, name: String) -> PrinterDescription {
        PrinterDescription {
            name,
            make_and_model: "Xiaomi Portable Photo Printer Pro".into(),
            site: self.site.clone(),
            capabilities: photo_capabilities(),
        }
    }

    fn publish_status(&self, mac: MacAddress, status: PrinterStatus) {
        if let Some(tx) = self.status_tx.lock().unwrap().as_ref() {
            let _ = tx.send((mac, status));
        }
    }

    async fn probe_device(&self, mac: MacAddress) -> io::Result<(PrinterDeviceInfo, MixedStatus)> {
        let _guard = self.bluetooth.lock_device(mac).await;
        let mut client = self.connect_and_handshake(mac).await?;
        let info = client.device_info().await?;
        let status = client.mixed_status().await?;
        Ok((info, status))
    }

    async fn connect_and_handshake(
        &self,
        mac: MacAddress,
    ) -> io::Result<MijiaClient<crate::transport::bluetooth::SppStream>> {
        const MAX_ATTEMPTS: usize = 3;
        let mut last_error = None;
        for attempt in 1..=MAX_ATTEMPTS {
            match self.bluetooth.connect_spp(mac, SPP_UUID).await {
                Ok(stream) => {
                    let mut client = MijiaClient::new(stream);
                    match client.handshake().await {
                        Ok(()) => return Ok(client),
                        Err(error) => {
                            warn!(%mac, attempt, %error, "Mijia SPP handshake attempt failed");
                            last_error = Some(error);
                        }
                    }
                }
                Err(error) => {
                    warn!(%mac, attempt, %error, "Mijia SPP connect attempt failed");
                    last_error = Some(error);
                }
            }
            if attempt < MAX_ATTEMPTS {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
        Err(last_error.unwrap_or_else(|| io::Error::other("Unable to connect to Mijia printer")))
    }
}

#[async_trait]
impl Backend for MijiaBackend {
    fn name(&self) -> &'static str {
        "mijia"
    }

    async fn print(
        &self,
        printer: &Printer,
        job: &Job,
        document: &mut Document,
        progress: &JobProgress,
    ) -> io::Result<()> {
        let DeviceKey::Named(mac_str) = &printer.device_key else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Mijia printer key must be a Bluetooth MAC address",
            ));
        };
        let mac: MacAddress = mac_str.parse()?;

        progress.report_stage(15, "rendering");
        // Render pages to images (using 520 dpi for PDF/JPEG to match native 1040x1560 canvas)
        let mut render_caps = printer.description.capabilities.clone();
        if matches!(
            document.format.as_str(),
            crate::document::PDF | crate::document::JPEG
        ) {
            let native_dpi = NonZeroU16::new(520).unwrap();
            render_caps.resolutions = vec![Resolution {
                x_dpi: native_dpi,
                y_dpi: native_dpi,
            }];
        }
        let cancel = CancellationToken::new();
        debug!(
            %mac,
            format = %document.format,
            orientation = ?job.settings.orientation,
            scaling = ?job.settings.scaling,
            "Rendering document pages for Mijia printer"
        );
        let pages = crate::document::render_pages(document, job, &render_caps, &cancel).await?;
        let mut jpegs = Vec::with_capacity(pages.len());
        for page in &pages {
            jpegs.push(render::encode_photo_jpeg(page)?);
        }
        if jpegs.is_empty() {
            return Ok(());
        }
        progress.report_stage(20, "connecting");

        let _guard = self.bluetooth.lock_device(mac).await;
        let mut client = match self.connect_and_handshake(mac).await {
            Ok(client) => client,
            Err(error) => {
                self.publish_status(mac, mijia_offline_status());
                return Err(error);
            }
        };
        progress.report_stage(22, "checking");
        let info = client.device_info().await?;
        let mixed = client.mixed_status().await?;
        info!(
            %mac,
            category = %mixed.category,
            sub_category = %mixed.sub_category,
            error = mixed.error,
            sensor = mixed.sensor,
            battery = ?mixed.battery_level,
            "Checked live Mijia printer status before printing"
        );
        self.publish_status(
            mac,
            map_mixed_status(&mixed, Some(telemetry_from(&info, &mixed))),
        );
        if mixed.error != 0 {
            return Err(io::Error::other(format!(
                "Mijia printer reported error code {}",
                mixed.error
            )));
        }
        progress.report_stage(25, "transferring");

        let copies = job.settings.copies.max(1);
        let total_pages = usize::from(copies) * jpegs.len();
        let mut page_cursor = 0usize;
        let print_result: io::Result<()> = async {
            for copy in 0..copies {
                for (page_idx, jpeg) in jpegs.iter().enumerate() {
                    let page_start = 25 + (page_cursor * 73) / total_pages;
                    let page_end = 25 + ((page_cursor + 1) * 73) / total_pages;
                    let transfer_end = page_start + ((page_end - page_start) * 45) / 100;
                    info!(
                        %mac,
                        copy = copy + 1,
                        copies,
                        page = page_idx + 1,
                        pages = jpegs.len(),
                        bytes = jpeg.len(),
                        "Submitting Mijia photo print job"
                    );
                    let device_job_id = client.start_photo_job(jpeg.len()).await?;
                    progress.report_stage(page_start as u8, "transferring");
                    client
                        .send_jpeg(device_job_id, jpeg, &cancel, |sent, total| {
                            let span = transfer_end.saturating_sub(page_start);
                            let pct = page_start + (sent * span) / total.max(1);
                            progress.report_stage(pct as u8, "transferring");
                        })
                        .await?;
                    progress.report_stage(transfer_end as u8, "waiting");
                    let mut print_pct = transfer_end;
                    let final_state = client
                        .wait_for_job(device_job_id, &cancel, |state| {
                            let cap = page_end.saturating_sub(2).max(transfer_end);
                            let stage = match state {
                                "downloading" => "transferring",
                                "printing" => {
                                    print_pct = (print_pct + 2).min(cap);
                                    "printing"
                                }
                                _ => {
                                    print_pct = print_pct.max(transfer_end + 1).min(cap);
                                    "waiting"
                                }
                            };
                            progress.report_stage(print_pct as u8, stage);
                        })
                        .await?;
                    progress.report_stage(page_end as u8, "printing");
                    page_cursor += 1;
                    info!(%mac, device_job_id, %final_state, "Mijia photo page completed");
                }
            }
            Ok(())
        }
        .await;

        if let Err(error) = print_result {
            if let Ok(Ok(refreshed)) =
                tokio::time::timeout(Duration::from_secs(2), client.mixed_status()).await
            {
                self.publish_status(
                    mac,
                    map_mixed_status(&refreshed, Some(telemetry_from(&info, &refreshed))),
                );
            }
            return Err(error);
        }

        let status_tx = self.status_tx.lock().unwrap().clone();
        if let Some(tx) = status_tx {
            // Keep the link open briefly without delaying job completion
            tokio::spawn(async move {
                let _guard = _guard;
                let refreshed = tokio::time::timeout(Duration::from_secs(2), async {
                    let info = client.device_info().await?;
                    let mixed = client.mixed_status().await?;
                    Ok::<_, io::Error>(map_mixed_status(
                        &mixed,
                        Some(telemetry_from(&info, &mixed)),
                    ))
                })
                .await;
                if let Ok(Ok(status)) = refreshed {
                    let _ = tx.send((mac, status));
                }
            });
        }
        Ok(())
    }

    fn supports_refresh(&self) -> bool {
        true
    }

    async fn discover(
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
                match backend.probe_device(mac).await {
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

fn telemetry_from(info: &PrinterDeviceInfo, mixed: &MixedStatus) -> DeviceTelemetry {
    let mut details = BTreeMap::new();
    if !info.sku.is_empty() {
        details.insert("sku".into(), info.sku.clone());
    }
    if !mixed.category.is_empty() {
        details.insert("category".into(), mixed.category.clone());
    }
    DeviceTelemetry {
        firmware_version: Some(info.fw_ver.clone()),
        hardware_version: (!info.hw_ver.is_empty()).then(|| info.hw_ver.clone()),
        model_id: Some(info.model.clone()),
        serial_number: (!info.sn_all.is_empty()).then(|| info.sn_all.clone()),
        battery_level: mixed.battery_level,
        details,
        updated_at: Some(SystemTime::now()),
    }
}

fn mijia_offline_status() -> PrinterStatus {
    PrinterStatus {
        state: PrinterState::Stopped(StopReason::Offline),
        accepting_jobs: true,
        ready_media: vec!["photo-2x3".into()],
        telemetry: None,
    }
}

fn map_mixed_status(mixed: &MixedStatus, telemetry: Option<DeviceTelemetry>) -> PrinterStatus {
    // Only report the physical 2x3 sheet as loaded so AirPrint defaults to 2x3 while Android falls back to media-supported
    let media_ready = vec!["photo-2x3".into()];
    if mixed.error != 0 {
        return PrinterStatus {
            state: PrinterState::Stopped(StopReason::DeviceError),
            accepting_jobs: true,
            ready_media: media_ready,
            telemetry,
        };
    }
    PrinterStatus {
        state: PrinterState::Idle,
        accepting_jobs: true,
        ready_media: media_ready,
        telemetry,
    }
}

fn photo_capabilities() -> PrinterCapabilities {
    let dpi = NonZeroU16::new(300).unwrap();
    PrinterCapabilities {
        media: vec![
            Media {
                key: "photo-2x3".into(),
                width: 5_080,
                height: 7_620,
                margins: Margins::default(),
                source: Some("main".into()),
                media_type: Some("photographic-glossy".into()),
            },
            // Standard 2:3 photo size for clients (such as Android BuiltInPrintService) that ignore custom_* media names
            Media {
                key: "na_index-4x6_4x6in".into(),
                width: 10_160,
                height: 15_240,
                margins: Margins::default(),
                source: Some("main".into()),
                media_type: Some("photographic-glossy".into()),
            },
        ],
        input_trays: vec![InputTray {
            name: "main".into(),
            tray_type: "sheetFeedAutoNonRemovableTray",
            media_feed: Some(7_620),
            media_xfeed: Some(5_080),
            max_capacity: 10,
            level: -3,
        }],
        resolutions: vec![Resolution {
            x_dpi: dpi,
            y_dpi: dpi,
        }],
        color_modes: vec![ColorMode::Color, ColorMode::Monochrome],
        qualities: vec![PrintQuality::Normal],
        output_bins: vec!["auto".into()],
        sides: vec![Sides::OneSided],
        document_formats: vec![
            crate::document::AUTO.into(),
            crate::document::PDF.into(),
            crate::document::JPEG.into(),
            crate::document::PWG_RASTER.into(),
            crate::document::URF.into(),
        ],
        copies: NonZeroU16::MIN..=NonZeroU16::new(99).unwrap(),
        pages_per_minute: Some(1),
        color_pages_per_minute: Some(1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensor_bit_3_alone_does_not_report_media_empty() {
        let mixed = MixedStatus {
            category: "idle".into(),
            sub_category: "idle".into(),
            error: 0,
            battery_level: Some(80),
            sensor: 12,
        };
        let status = map_mixed_status(&mixed, None);
        assert_eq!(status.state, PrinterState::Idle);
        assert!(status.accepting_jobs);
    }

    #[test]
    fn device_error_and_offline_still_accept_jobs_for_live_recheck() {
        let mixed = MixedStatus {
            category: "error".into(),
            sub_category: "idle".into(),
            error: 42,
            battery_level: Some(50),
            sensor: 4,
        };
        let errored = map_mixed_status(&mixed, None);
        assert_eq!(
            errored.state,
            PrinterState::Stopped(StopReason::DeviceError)
        );
        assert!(errored.accepting_jobs);

        let offline = mijia_offline_status();
        assert_eq!(offline.state, PrinterState::Stopped(StopReason::Offline));
        assert!(offline.accepting_jobs);
    }
}
