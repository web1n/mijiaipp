mod crypto;
mod frame;

use std::io;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::transport::bluetooth::{BluetoothHub, MacAddress, SPP_UUID, SppStream};

use crypto::DhAesSession;
use frame::{
    CHANNEL_AUTH, CHANNEL_DATA_ENCRYPT, CHANNEL_FILE_ENCRYPT, ENCODING_HEX, ENCODING_JSON, Frame,
    FrameParams, INTERACTIVE_CLIENT_CONFIRM_DH, INTERACTIVE_CLIENT_HELLO_DH, INTERACTIVE_REQUEST,
    INTERACTIVE_RESPONSE, INTERACTIVE_SERVER_CONFIRM_DH, INTERACTIVE_SERVER_HELLO_DH,
};

const READ_TIMEOUT: Duration = Duration::from_secs(10);
const JOB_TIMEOUT: Duration = Duration::from_secs(180);
const JOB_POLL_INTERVAL: Duration = Duration::from_secs(2);
const MAX_IGNORED_FRAMES: usize = 16;
const FILE_CHUNK_SIZE: usize = 988;
const FRAMES_PER_WRITE: usize = 3;
const MAX_PACKET_COUNT: usize = 0xffff;

pub(super) async fn connect(
    bluetooth: &BluetoothHub,
    mac: MacAddress,
) -> io::Result<MijiaClient<SppStream>> {
    const MAX_ATTEMPTS: usize = 3;
    let mut last_error = None;
    for attempt in 1..=MAX_ATTEMPTS {
        match bluetooth.connect_spp(mac, SPP_UUID).await {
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

pub(super) async fn probe(
    bluetooth: &BluetoothHub,
    mac: MacAddress,
) -> io::Result<(PrinterDeviceInfo, MixedStatus)> {
    let _guard = bluetooth.lock_device(mac).await;
    let mut client = connect(bluetooth, mac).await?;
    let info = client.device_info().await?;
    let status = client.mixed_status().await?;
    Ok((info, status))
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
pub(crate) struct PrinterDeviceInfo {
    pub model: String,
    pub fw_ver: String,
    #[serde(default)]
    pub hw_ver: String,
    pub sku: String,
    pub sn_all: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
pub(crate) struct MixedStatus {
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub sub_category: String,
    #[serde(default)]
    pub error: i64,
    #[serde(default, rename = "battery-level")]
    pub battery_level: Option<u8>,
    #[serde(default)]
    pub sensor: u64,
}

pub(crate) struct MijiaClient<S> {
    stream: S,
    sequence: u32,
    session: Option<DhAesSession>,
}

impl<S: AsyncRead + AsyncWrite + Unpin> MijiaClient<S> {
    pub(crate) fn new(stream: S) -> Self {
        Self {
            stream,
            sequence: 1,
            session: None,
        }
    }

    pub(crate) async fn handshake(&mut self) -> io::Result<()> {
        let hello_id = self.next_id();
        self.write_auth_frame(INTERACTIVE_CLIENT_HELLO_DH, hello_id, b"hello")
            .await?;
        let server_hello = self
            .read_until(|f| {
                f.channel_id == CHANNEL_AUTH && f.interactive == INTERACTIVE_SERVER_HELLO_DH
            })
            .await?;
        let (session, confirm_body) = DhAesSession::from_server_hello(&server_hello.body)?;
        self.session = Some(session);

        let confirm_id = self.next_id();
        self.write_auth_frame(INTERACTIVE_CLIENT_CONFIRM_DH, confirm_id, &confirm_body)
            .await?;
        let confirm = self
            .read_until(|f| {
                f.channel_id == CHANNEL_AUTH && f.interactive == INTERACTIVE_SERVER_CONFIRM_DH
            })
            .await?;
        let text = String::from_utf8_lossy(&confirm.body)
            .trim_end_matches('\0')
            .to_ascii_lowercase();
        if !text.starts_with("ok") {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Printer rejected the protocol handshake",
            ));
        }
        debug!("Mijia protocol handshake succeeded");
        Ok(())
    }

    pub(crate) async fn device_info(&mut self) -> io::Result<PrinterDeviceInfo> {
        let response = self.command("get_prop", json!(["device_info"])).await?;
        let entry = response
            .get("result")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Printer returned no device_info entry",
                )
            })?;
        let info: PrinterDeviceInfo = serde_json::from_value(entry.clone()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "Printer device_info is missing required fields",
            )
        })?;
        if info.model.is_empty()
            || info.fw_ver.is_empty()
            || info.sku.is_empty()
            || info.sn_all.is_empty()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Printer device_info contains empty fields",
            ));
        }
        Ok(info)
    }

    pub(crate) async fn mixed_status(&mut self) -> io::Result<MixedStatus> {
        let response = self.command("mixed_status", json!([])).await?;
        let result = response.get("result").ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "Printer returned no mixed_status result",
            )
        })?;
        serde_json::from_value(result.clone()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "Unable to parse printer mixed_status response",
            )
        })
    }

    pub(crate) async fn start_photo_job(&mut self, jpeg_size: usize) -> io::Result<i32> {
        let response = self
            .command(
                "print_job",
                json!({
                    "file_size": jpeg_size,
                    "copies": 1,
                    "job_type": 0,
                    "channel": 576,
                }),
            )
            .await?;
        let job_id = response
            .get("result")
            .and_then(|r| r.get("job_id"))
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok())
            .filter(|&v| v >= 0)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Printer returned an invalid print job id",
                )
            })?;
        Ok(job_id)
    }

    pub(crate) async fn send_jpeg(
        &mut self,
        job_id: i32,
        jpeg: &[u8],
        cancel: &CancellationToken,
        mut on_progress: impl FnMut(usize, usize),
    ) -> io::Result<()> {
        let packet_count = jpeg.len().div_ceil(FILE_CHUNK_SIZE);
        if packet_count == 0 || packet_count > MAX_PACKET_COUNT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "JPEG requires an unsupported number of printer packets",
            ));
        }
        debug!(
            job_id,
            packet_count,
            bytes = jpeg.len(),
            "Sending photo JPEG"
        );
        let mut batch = Vec::new();
        for packet_index in 0..packet_count {
            if cancel.is_cancelled() {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "Print job canceled",
                ));
            }
            let start = packet_index * FILE_CHUNK_SIZE;
            let end = (start + FILE_CHUNK_SIZE).min(jpeg.len());
            let mut payload = Vec::with_capacity(4 + (end - start));
            payload.extend_from_slice(&job_id.to_le_bytes());
            payload.extend_from_slice(&jpeg[start..end]);

            let encrypted = self.require_session()?.encrypt(&payload);
            let sn = self.next_id();
            let encoded = frame::encode(
                FrameParams {
                    channel_id: CHANNEL_FILE_ENCRYPT,
                    interactive: INTERACTIVE_REQUEST,
                    encoding: ENCODING_HEX,
                    arc_msg_sn: sn,
                    msg_sn: sn,
                    encrypted_attribute: true,
                    package_total: packet_count as u16,
                    package_num: (packet_index + 1) as u16,
                },
                &encrypted,
            )?;
            batch.extend_from_slice(&encoded);

            let is_last = packet_index + 1 == packet_count;
            if (packet_index + 1) % FRAMES_PER_WRITE == 0 || is_last {
                self.stream.write_all(&batch).await?;
                self.stream.flush().await?;
                batch.clear();
                on_progress(packet_index + 1, packet_count);
            }
        }
        Ok(())
    }

    pub(crate) async fn wait_for_job(
        &mut self,
        job_id: i32,
        cancel: &CancellationToken,
        mut on_state: impl FnMut(&str),
    ) -> io::Result<String> {
        let deadline = Instant::now() + JOB_TIMEOUT;
        let mut last_state = String::new();
        while Instant::now() < deadline {
            if cancel.is_cancelled() {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "Print job canceled",
                ));
            }
            let response = self
                .command("job_info", json!({ "job_id": job_id }))
                .await?;
            if let Some(state) = find_job_state(&response, job_id) {
                if state != last_state {
                    info!(job_id, state = %state, "Mijia printer job state updated");
                    last_state = state.clone();
                }
                on_state(&state);
                if let Some(terminal) = classify_job_state(&state)? {
                    return Ok(terminal.to_owned());
                }
            }
            tokio::select! {
                () = cancel.cancelled() => {
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "Print job canceled",
                    ));
                }
                () = tokio::time::sleep(JOB_POLL_INTERVAL) => {}
            }
        }
        if last_state.is_empty() {
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Timed out waiting for printer job status",
            ))
        } else {
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("Timed out waiting for printer job to finish; last state: {last_state}"),
            ))
        }
    }

    async fn command(&mut self, method: &str, params: Value) -> io::Result<Value> {
        let request_id = self.next_id();
        let body = json!({
            "method": method,
            "id": request_id,
            "params": params,
        });
        let raw = serde_json::to_vec(&body).map_err(io::Error::other)?;
        let encrypted = self.require_session()?.encrypt(&raw);
        let encoded = frame::encode(
            FrameParams {
                channel_id: CHANNEL_DATA_ENCRYPT,
                interactive: INTERACTIVE_REQUEST,
                encoding: ENCODING_JSON,
                arc_msg_sn: request_id,
                msg_sn: request_id,
                encrypted_attribute: true,
                package_total: 0,
                package_num: 0,
            },
            &encrypted,
        )?;
        debug!(
            method,
            request_id,
            payload_bytes = raw.len(),
            frame_bytes = encoded.len(),
            "Sending Mijia command"
        );
        self.stream.write_all(&encoded).await?;
        self.stream.flush().await?;

        for _ in 0..MAX_IGNORED_FRAMES {
            let reply = frame::read_frame(&mut self.stream, READ_TIMEOUT).await?;
            debug!(
                method,
                request_id,
                channel_id = reply.channel_id,
                interactive = reply.interactive,
                body_bytes = reply.body.len(),
                "Received Mijia frame"
            );
            if reply.channel_id != CHANNEL_DATA_ENCRYPT || reply.interactive != INTERACTIVE_RESPONSE
            {
                continue;
            }
            let plaintext = self.require_session()?.decrypt(&reply.body);
            let text = String::from_utf8_lossy(&plaintext);
            let trimmed = text.trim_end_matches('\0');
            let Ok(json) = serde_json::from_str::<Value>(trimmed) else {
                debug!(method, request_id, "Ignored non-JSON Mijia command frame");
                continue;
            };
            debug!(method, request_id, response = %trimmed, "Received Mijia command response");
            if let Some(id) = json.get("id").and_then(Value::as_u64)
                && id != u64::from(request_id)
            {
                continue;
            }
            if let Some(error) = json.get("error") {
                let message = error
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| error.to_string());
                return Err(io::Error::other(format!(
                    "Printer rejected {method}: {message}"
                )));
            }
            if json.get("result").is_none() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("Printer returned no result for {method}"),
                ));
            }
            return Ok(json);
        }
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("Printer did not return a response for {method}"),
        ))
    }

    async fn write_auth_frame(&mut self, interactive: u8, sn: u32, body: &[u8]) -> io::Result<()> {
        let encoded = frame::encode(
            FrameParams {
                channel_id: CHANNEL_AUTH,
                interactive,
                encoding: ENCODING_JSON,
                arc_msg_sn: sn,
                msg_sn: sn,
                encrypted_attribute: true,
                package_total: 0,
                package_num: 0,
            },
            body,
        )?;
        self.stream.write_all(&encoded).await?;
        self.stream.flush().await
    }

    async fn read_until(&mut self, predicate: impl Fn(&Frame) -> bool) -> io::Result<Frame> {
        for _ in 0..MAX_IGNORED_FRAMES {
            let frame = frame::read_frame(&mut self.stream, READ_TIMEOUT).await?;
            if predicate(&frame) {
                return Ok(frame);
            }
        }
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Printer did not return the expected protocol frame",
        ))
    }

    fn require_session(&self) -> io::Result<&DhAesSession> {
        self.session
            .as_ref()
            .ok_or_else(|| io::Error::other("Printer handshake has not completed"))
    }

    fn next_id(&mut self) -> u32 {
        let id = self.sequence;
        self.sequence = self.sequence.wrapping_add(1).max(1);
        id
    }
}

fn find_job_state(response: &Value, job_id: i32) -> Option<String> {
    let jobs = response.get("result")?.as_array()?;
    for job in jobs {
        if job.get("job_id").and_then(Value::as_i64) == Some(i64::from(job_id))
            && let Some(state) = job.get("job_state").and_then(Value::as_str)
            && !state.is_empty()
        {
            return Some(state.to_ascii_lowercase());
        }
    }
    None
}

fn classify_job_state(state: &str) -> io::Result<Option<&str>> {
    match state {
        "downloading" | "printing" | "queued" | "waiting" => Ok(None),
        "completed" | "complete" | "finished" | "finish" | "success" | "succeeded" | "printed"
        | "done" => Ok(Some(state)),
        _ if state.contains("error")
            || state.contains("fail")
            || state.contains("paper")
            || state.contains("ribbon")
            || state.contains("cancel") =>
        {
            Err(io::Error::other(format!(
                "Printer reported a failed job state: {state}"
            )))
        }
        _ => Err(io::Error::other(format!(
            "Printer returned an unknown terminal job state: {state}"
        ))),
    }
}
