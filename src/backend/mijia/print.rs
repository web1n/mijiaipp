use std::io;
use std::num::NonZeroU16;
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use tracing::{debug, info};

use crate::backend::DeviceKey;
use crate::job::{Document, Job, JobProgress};
use crate::printer::{Printer, Resolution};
use crate::transport::bluetooth::MacAddress;

use super::status::{map_mixed_status, mijia_offline_status, telemetry_from};
use super::{MijiaBackend, render, spp};

impl MijiaBackend {
    pub(super) async fn print_photo_job(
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
        let mut client = match spp::connect(&self.bluetooth, mac).await {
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
}
