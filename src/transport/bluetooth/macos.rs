mod device;
mod rfcomm;
mod sdp;
mod stream;

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, mpsc as std_mpsc};
use std::thread;

use objc2::MainThreadMarker;
use objc2_foundation::{NSDate, NSRunLoop};
use tokio::sync::{mpsc, oneshot};
use tracing::debug;
use uuid::Uuid;

use super::{MacAddress, PairedDevice, SppStream};
use device::list_paired_sync;
use rfcomm::{ActiveChannel, OpeningChannel, start_spp_query, write_channel};
use stream::MacOsSppStream;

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
}

static MAIN_LOOP_TX: OnceLock<std_mpsc::Sender<Command>> = OnceLock::new();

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

pub(super) struct MacOsBluetooth;

impl MacOsBluetooth {
    pub(super) fn new() -> Self {
        Self
    }

    fn sender(&self) -> io::Result<std_mpsc::Sender<Command>> {
        MAIN_LOOP_TX
            .get()
            .cloned()
            .ok_or_else(|| io::Error::other("macOS Bluetooth loop is not installed"))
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

thread_local! {
    static DESKTOP_WORKER: RefCell<Option<Worker>> = const { RefCell::new(None) };
}

pub fn run_main_thread_loop<F, R>(f: F) -> R
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    install_desktop_loop().expect("Install Bluetooth on the macOS main thread");
    let done = Arc::new(AtomicBool::new(false));
    let worker_done = done.clone();
    let handle = thread::Builder::new()
        .name("rustipp-runtime".into())
        .spawn(move || {
            let result = f();
            worker_done.store(true, Ordering::Release);
            result
        })
        .expect("Failed to spawn runtime thread");
    let run_loop = NSRunLoop::currentRunLoop();
    while !done.load(Ordering::Acquire) {
        tick_desktop_loop();
        let until = NSDate::dateWithTimeIntervalSinceNow(0.025);
        run_loop.runUntilDate(&until);
    }
    handle.join().expect("Runtime thread panicked")
}

pub fn install_desktop_loop() -> io::Result<()> {
    MainThreadMarker::new()
        .ok_or_else(|| io::Error::other("Install Bluetooth on the macOS main thread"))?;
    let (tx, rx) = std_mpsc::channel();
    MAIN_LOOP_TX
        .set(tx)
        .map_err(|_| io::Error::other("Bluetooth loop already installed"))?;
    DESKTOP_WORKER.with(|slot| *slot.borrow_mut() = Some(Worker::new(rx)));
    Ok(())
}

pub fn tick_desktop_loop() {
    DESKTOP_WORKER.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(worker) = slot.as_mut() else {
            return;
        };
        worker.process_commands();
        worker.poll_connections();
    })
}

struct Worker {
    commands: std_mpsc::Receiver<Command>,
    channels: HashMap<u64, ActiveChannel>,
    pending_spp: VecDeque<PendingSpp>,
    opening: VecDeque<(PendingReply, OpeningChannel)>,
    next_handle: u64,
}

type PendingReply = oneshot::Sender<io::Result<OpenResult>>;

impl Worker {
    fn new(commands: std_mpsc::Receiver<Command>) -> Self {
        Self {
            commands,
            channels: HashMap::new(),
            pending_spp: VecDeque::new(),
            opening: VecDeque::new(),
            next_handle: 1,
        }
    }

    fn process_commands(&mut self) {
        while let Ok(command) = self.commands.try_recv() {
            match command {
                Command::ListPaired { reply } => {
                    let _ = reply.send(list_paired_sync());
                }
                Command::OpenSpp { mac, uuid16, reply } => {
                    if !reply.is_closed() {
                        match start_spp_query(mac) {
                            Ok(query) => {
                                self.pending_spp.push_back(PendingSpp {
                                    mac,
                                    uuid16,
                                    query,
                                    reply,
                                });
                            }
                            Err(error) => {
                                let _ = reply.send(Err(error));
                            }
                        }
                    }
                }
                Command::Write {
                    handle,
                    data,
                    reply,
                } => {
                    if let Some(active) = self.channels.get(&handle) {
                        write_channel(&active.channel, data, reply);
                    } else {
                        let _ = reply.send(Err(io::Error::new(
                            io::ErrorKind::BrokenPipe,
                            "RFCOMM channel is closed",
                        )));
                    }
                }
                Command::Close { handle } => {
                    if let Some(active) = self.channels.remove(&handle) {
                        unsafe {
                            let _ = active.channel.closeChannel();
                        }
                    }
                }
            }
        }
    }

    fn poll_connections(&mut self) {
        for _ in 0..self.pending_spp.len() {
            let pending = self.pending_spp.pop_front().unwrap();
            if pending.reply.is_closed() {
                continue;
            }
            let Some(result) = pending.query.result() else {
                self.pending_spp.push_back(pending);
                continue;
            };
            match result {
                Ok(()) => {
                    debug!(mac = %pending.mac, "Completed macOS SDP query");
                }
                Err(error) => {
                    let _ = pending.reply.send(Err(error));
                    continue;
                }
            }
            match OpeningChannel::start(pending.mac, pending.uuid16, pending.query.device) {
                Ok(opening) => self.opening.push_back((pending.reply, opening)),
                Err(error) => {
                    let _ = pending.reply.send(Err(error));
                }
            }
        }
        for _ in 0..self.opening.len() {
            let (reply, mut opening) = self.opening.pop_front().unwrap();
            if reply.is_closed() {
                continue;
            }
            if let Some(result) = opening.poll() {
                self.finish_open(reply, result);
            } else {
                self.opening.push_back((reply, opening));
            }
        }
    }

    fn finish_open(
        &mut self,
        reply: PendingReply,
        result: io::Result<(ActiveChannel, mpsc::UnboundedReceiver<Vec<u8>>)>,
    ) {
        match result {
            Ok((active, rx)) => {
                let handle = self.next_handle;
                self.next_handle += 1;
                if reply.send(Ok(OpenResult { handle, rx })).is_ok() {
                    self.channels.insert(handle, active);
                } else {
                    unsafe { active.channel.closeChannel() };
                }
            }
            Err(error) => {
                let _ = reply.send(Err(error));
            }
        }
    }
}
