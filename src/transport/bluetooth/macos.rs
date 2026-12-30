mod device;
mod rfcomm;
mod sdp;

use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::{Mutex as StdMutex, OnceLock, mpsc as std_mpsc};
use std::thread;

use objc2::MainThreadMarker;
use objc2_foundation::{NSDate, NSRunLoop};
use tokio::sync::{mpsc, oneshot};
use tracing::debug;
use uuid::Uuid;

use super::{MacAddress, PairedDevice, SppStream};
use device::list_paired_sync;
use rfcomm::{
    ActiveChannel, MacOsSppStream, open_spp_channel, start_spp_query, write_channel_sync,
};

enum Command {
    ListPaired {
        reply: oneshot::Sender<io::Result<Vec<PairedDevice>>>,
    },
    OpenSpp {
        mac: MacAddress,
        uuid16: u16,
        reply: oneshot::Sender<io::Result<OpenResult>>,
    },
    Write {
        handle: u64,
        data: Vec<u8>,
        reply: oneshot::Sender<io::Result<()>>,
    },
    Close {
        handle: u64,
    },
    Shutdown,
}

static MAIN_LOOP_TX: OnceLock<std_mpsc::Sender<Command>> = OnceLock::new();

pub fn run_main_thread_loop<F, R>(f: F) -> R
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    let (tx, rx) = std_mpsc::channel();
    let _ = MAIN_LOOP_TX.set(tx.clone());
    let handle = thread::Builder::new()
        .name("rustipp-runtime".into())
        .spawn(move || {
            let result = f();
            let _ = tx.send(Command::Shutdown);
            result
        })
        .expect("Failed to spawn runtime thread");

    run_worker(rx);
    handle.join().expect("Runtime thread panicked")
}

struct OpenResult {
    handle: u64,
    rx: mpsc::UnboundedReceiver<Vec<u8>>,
}

struct PendingSpp {
    mac: MacAddress,
    uuid16: u16,
    query: sdp::Query,
    reply: oneshot::Sender<io::Result<OpenResult>>,
}

pub(super) struct MacOsBluetooth {
    cmd_tx: StdMutex<Option<std_mpsc::Sender<Command>>>,
}

impl MacOsBluetooth {
    pub(super) fn new() -> Self {
        Self {
            cmd_tx: StdMutex::new(None),
        }
    }

    fn sender(&self) -> io::Result<std_mpsc::Sender<Command>> {
        if let Some(tx) = MAIN_LOOP_TX.get() {
            return Ok(tx.clone());
        }
        let mut guard = self.cmd_tx.lock().unwrap();
        if let Some(tx) = guard.as_ref() {
            return Ok(tx.clone());
        }
        let (tx, rx) = std_mpsc::channel();
        thread::Builder::new()
            .name("rustipp-iobluetooth".into())
            .spawn(move || run_worker(rx))
            .map_err(io::Error::other)?;
        *guard = Some(tx.clone());
        Ok(tx)
    }

    pub(super) async fn paired_devices(&self) -> io::Result<Vec<PairedDevice>> {
        let tx = self.sender()?;
        let (reply_tx, reply_rx) = oneshot::channel();
        tx.send(Command::ListPaired { reply: reply_tx })
            .map_err(|_| io::Error::other("IOBluetooth worker stopped"))?;
        reply_rx
            .await
            .map_err(|_| io::Error::other("IOBluetooth worker dropped reply"))?
    }

    pub(super) async fn connect_spp(
        &self,
        mac: MacAddress,
        spp_uuid: Uuid,
    ) -> io::Result<SppStream> {
        let tx = self.sender()?;
        let uuid16 = ((spp_uuid.as_u128() >> 96) & 0xFFFF) as u16;
        let (reply_tx, reply_rx) = oneshot::channel();
        tx.send(Command::OpenSpp {
            mac,
            uuid16,
            reply: reply_tx,
        })
        .map_err(|_| io::Error::other("IOBluetooth worker stopped"))?;
        let opened = reply_rx
            .await
            .map_err(|_| io::Error::other("IOBluetooth worker dropped reply"))??;
        Ok(SppStream::new(MacOsSppStream {
            handle: opened.handle,
            cmd_tx: tx,
            rx: opened.rx,
            read_buf: VecDeque::new(),
            pending_write: None,
            closed: false,
        }))
    }
}

fn run_worker(cmd_rx: std_mpsc::Receiver<Command>) {
    let _ = MainThreadMarker::new();
    let mut channels: HashMap<u64, ActiveChannel> = HashMap::new();
    let mut pending_spp = VecDeque::<PendingSpp>::new();
    let mut next_handle: u64 = 1;

    loop {
        while let Ok(command) = cmd_rx.try_recv() {
            match command {
                Command::ListPaired { reply } => {
                    let _ = reply.send(list_paired_sync());
                }
                Command::OpenSpp { mac, uuid16, reply } => {
                    if !reply.is_closed() {
                        match start_spp_query(mac) {
                            Ok(query) => pending_spp.push_back(PendingSpp {
                                mac,
                                uuid16,
                                query,
                                reply,
                            }),
                            Err(error) => {
                                let _ = reply.send(Err(error));
                            }
                        }
                    }
                }
                Command::Write {
                    handle,
                    mut data,
                    reply,
                } => {
                    let result = match channels.get(&handle) {
                        Some(active) => write_channel_sync(&active.channel, &mut data),
                        None => Err(io::Error::new(
                            io::ErrorKind::BrokenPipe,
                            "RFCOMM channel is closed",
                        )),
                    };
                    let _ = reply.send(result);
                }
                Command::Close { handle } => {
                    if let Some(active) = channels.remove(&handle) {
                        unsafe {
                            let _ = active.channel.closeChannel();
                            let _ = active.device.closeConnection();
                        }
                    }
                }
                Command::Shutdown => {
                    for (_, active) in channels.drain() {
                        unsafe {
                            let _ = active.channel.closeChannel();
                            let _ = active.device.closeConnection();
                        }
                    }
                    return;
                }
            }
        }

        // Pump NSRunLoop so IOBluetooth delegate callbacks and main-queue blocks are delivered
        let run_loop = NSRunLoop::currentRunLoop();
        let until = NSDate::dateWithTimeIntervalSinceNow(0.015);
        run_loop.runUntilDate(&until);
        for _ in 0..pending_spp.len() {
            let pending = pending_spp.pop_front().unwrap();
            if pending.reply.is_closed() {
                continue;
            }
            let Some(result) = pending.query.result() else {
                pending_spp.push_back(pending);
                continue;
            };
            let opened = result.and_then(|()| {
                debug!(mac = %pending.mac, "Completed macOS SDP query");
                open_spp_channel(pending.mac, pending.uuid16, pending.query.device)
            });
            match opened {
                Ok((active, rx)) => {
                    let handle = next_handle;
                    next_handle += 1;
                    if pending.reply.send(Ok(OpenResult { handle, rx })).is_ok() {
                        channels.insert(handle, active);
                    } else {
                        unsafe { active.channel.closeChannel() };
                    }
                }
                Err(error) => {
                    let _ = pending.reply.send(Err(error));
                }
            }
        }
    }
}
