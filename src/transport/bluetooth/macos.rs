mod sdp;

use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::io;
use std::pin::Pin;
use std::sync::{Mutex as StdMutex, OnceLock, mpsc as std_mpsc};
use std::task::{Context, Poll};
use std::thread;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AnyThread, DefinedClass, MainThreadMarker, define_class, msg_send};
use objc2_foundation::{NSDate, NSObject, NSObjectProtocol, NSRunLoop};
use objc2_io_bluetooth::{
    BluetoothRFCOMMChannelID, IOBluetoothDevice, IOBluetoothRFCOMMChannel,
    IOBluetoothRFCOMMChannelDelegate, IOBluetoothSDPServiceRecord, IOBluetoothSDPUUID,
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{mpsc, oneshot};
use tracing::debug;
use uuid::Uuid;

use super::{MacAddress, PairedDevice, SppStream};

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

struct DelegateIvars {
    tx: StdMutex<Option<mpsc::UnboundedSender<Vec<u8>>>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "RustIppRfcommDelegate"]
    #[ivars = DelegateIvars]
    struct RfcommDelegate;

    unsafe impl NSObjectProtocol for RfcommDelegate {}

    unsafe impl IOBluetoothRFCOMMChannelDelegate for RfcommDelegate {
        #[unsafe(method(rfcommChannelData:data:length:))]
        unsafe fn rfcomm_channel_data(
            &self,
            _channel: Option<&IOBluetoothRFCOMMChannel>,
            data_pointer: *mut c_void,
            data_length: usize,
        ) {
            if data_pointer.is_null() || data_length == 0 {
                return;
            }
            let bytes =
                unsafe { std::slice::from_raw_parts(data_pointer as *const u8, data_length) }
                    .to_vec();
            if let Some(tx) = self.ivars().tx.lock().unwrap().as_ref() {
                let _ = tx.send(bytes);
            }
        }

        #[unsafe(method(rfcommChannelClosed:))]
        unsafe fn rfcomm_channel_closed(&self, _channel: Option<&IOBluetoothRFCOMMChannel>) {
            debug!("macOS RFCOMM channel closed by peer");
            self.ivars().tx.lock().unwrap().take();
        }
    }
);

impl RfcommDelegate {
    fn new(tx: mpsc::UnboundedSender<Vec<u8>>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(DelegateIvars {
            tx: StdMutex::new(Some(tx)),
        });
        unsafe { msg_send![super(this), init] }
    }
}

struct ActiveChannel {
    device: Retained<IOBluetoothDevice>,
    channel: Retained<IOBluetoothRFCOMMChannel>,
    _delegate: Retained<RfcommDelegate>,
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

fn list_paired_sync() -> io::Result<Vec<PairedDevice>> {
    let mut out = Vec::new();
    let Some(array) = (unsafe { IOBluetoothDevice::pairedDevices() }) else {
        return Ok(out);
    };
    let count = array.count();
    for idx in 0..count {
        let obj: Retained<AnyObject> = array.objectAtIndex(idx);
        let Ok(device) = obj.downcast::<IOBluetoothDevice>() else {
            continue;
        };
        let Some(addr_ns) = (unsafe { device.addressString() }) else {
            continue;
        };
        let Ok(mac) = addr_ns.to_string().parse::<MacAddress>() else {
            continue;
        };
        let raw_name = unsafe { device.name() }.to_string();
        let name = (!raw_name.is_empty()).then_some(raw_name);
        out.push(PairedDevice { mac, name });
    }
    Ok(out)
}

fn find_paired_device(mac: MacAddress) -> Option<Retained<IOBluetoothDevice>> {
    let array = unsafe { IOBluetoothDevice::pairedDevices() }?;
    let target = mac.to_dash_string();
    for idx in 0..array.count() {
        let obj: Retained<AnyObject> = array.objectAtIndex(idx);
        let Ok(device) = obj.downcast::<IOBluetoothDevice>() else {
            continue;
        };
        if let Some(addr_ns) = unsafe { device.addressString() }
            && addr_ns.to_string().eq_ignore_ascii_case(&target)
        {
            return Some(device);
        }
    }
    None
}

fn start_spp_query(mac: MacAddress) -> io::Result<sdp::Query> {
    let device = find_paired_device(mac).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("Bluetooth device {mac} is not paired"),
        )
    })?;

    if !unsafe { device.isConnected() } {
        let conn_status = unsafe { device.openConnection() };
        if conn_status != 0 {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionRefused,
                format!("IOBluetooth openConnection failed with 0x{conn_status:08x}"),
            ));
        }
    }

    sdp::Query::start(device)
}

fn open_spp_channel(
    mac: MacAddress,
    uuid16: u16,
    device: Retained<IOBluetoothDevice>,
) -> io::Result<(ActiveChannel, mpsc::UnboundedReceiver<Vec<u8>>)> {
    let channel_id = resolve_rfcomm_channel(&device, uuid16).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("Bluetooth device {mac} has no RFCOMM service for UUID 0x{uuid16:04x}"),
        )
    })?;
    debug!(%mac, channel_id, "Opening macOS RFCOMM channel");

    let (tx, rx) = mpsc::unbounded_channel();
    let delegate = RfcommDelegate::new(tx);
    let mut channel_out: Option<Retained<IOBluetoothRFCOMMChannel>> = None;
    let delegate_obj: &AnyObject = delegate.as_ref();
    let status = unsafe {
        device.openRFCOMMChannelSync_withChannelID_delegate(
            Some(&mut channel_out),
            channel_id,
            Some(delegate_obj),
        )
    };
    if status != 0 {
        return Err(io::Error::new(
            io::ErrorKind::ConnectionRefused,
            format!("IOBluetooth openRFCOMMChannelSync failed with 0x{status:08x}"),
        ));
    }
    let channel =
        channel_out.ok_or_else(|| io::Error::other("IOBluetooth returned no RFCOMM channel"))?;
    let mtu = unsafe { channel.getMTU() };
    debug!(%mac, channel_id, mtu, "Opened macOS RFCOMM channel");
    Ok((
        ActiveChannel {
            device,
            channel,
            _delegate: delegate,
        },
        rx,
    ))
}

fn resolve_rfcomm_channel(
    device: &IOBluetoothDevice,
    uuid16: u16,
) -> Option<BluetoothRFCOMMChannelID> {
    const ATTR_SERVICE_CLASS_ID_LIST: u16 = 0x0001;
    let sdp_uuid = unsafe { IOBluetoothSDPUUID::uuid16(uuid16) }?;
    let sdp_uuid32 = unsafe { IOBluetoothSDPUUID::uuid32(u32::from(uuid16)) };
    let mut matched = None;

    if let Some(services) = unsafe { device.services() } {
        for idx in 0..services.count() {
            let obj: Retained<AnyObject> = services.objectAtIndex(idx);
            let Ok(record) = obj.downcast::<IOBluetoothSDPServiceRecord>() else {
                continue;
            };
            let mut cid: BluetoothRFCOMMChannelID = 0;
            if unsafe { record.getRFCOMMChannelID(&mut cid) } != 0 || cid == 0 {
                continue;
            }
            let service_name = unsafe { record.getServiceName() }.map(|s| s.to_string());
            let mut matches_class = false;
            if let Some(class_list) =
                unsafe { record.getAttributeDataElement(ATTR_SERVICE_CLASS_ID_LIST) }
            {
                let uuid_obj: &NSObject = sdp_uuid.as_ref();
                matches_class = unsafe { class_list.containsValue(Some(uuid_obj)) }
                    || sdp_uuid32.as_ref().is_some_and(|u32_id| {
                        let obj32: &NSObject = u32_id.as_ref();
                        unsafe { class_list.containsValue(Some(obj32)) }
                    })
                    || unsafe { class_list.getUUIDValue() }
                        .is_some_and(|u| unsafe { u.isEqualToUUID(Some(&sdp_uuid)) });
            }
            debug!(
                cid,
                name = ?service_name,
                matches_class,
                "Inspected macOS SDP RFCOMM record"
            );
            if matches_class && matched.is_none() {
                matched = Some(cid);
            }
        }
    }
    if matched.is_some() {
        return matched;
    }
    if let Some(record) = unsafe { device.getServiceRecordForUUID(Some(&sdp_uuid)) } {
        let mut cid: BluetoothRFCOMMChannelID = 0;
        if unsafe { record.getRFCOMMChannelID(&mut cid) } == 0 && cid != 0 {
            return Some(cid);
        }
    }
    None
}

fn write_channel_sync(channel: &IOBluetoothRFCOMMChannel, data: &mut [u8]) -> io::Result<()> {
    let negotiated = usize::from(unsafe { channel.getMTU() });
    let mtu = if negotiated == 0 { 127 } else { negotiated };
    for chunk in data.chunks_mut(mtu) {
        let ptr = chunk.as_mut_ptr().cast::<c_void>();
        let status = unsafe { channel.writeSync_length(ptr, chunk.len() as u16) };
        if status != 0 {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                format!("IOBluetooth writeSync failed with 0x{status:08x}"),
            ));
        }
    }
    Ok(())
}

struct MacOsSppStream {
    handle: u64,
    cmd_tx: std_mpsc::Sender<Command>,
    rx: mpsc::UnboundedReceiver<Vec<u8>>,
    read_buf: VecDeque<u8>,
    pending_write: Option<(usize, oneshot::Receiver<io::Result<()>>)>,
    closed: bool,
}

impl Drop for MacOsSppStream {
    fn drop(&mut self) {
        if !self.closed {
            self.closed = true;
            let _ = self.cmd_tx.send(Command::Close {
                handle: self.handle,
            });
        }
    }
}

impl AsyncRead for MacOsSppStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.read_buf.is_empty() {
            match self.rx.poll_recv(cx) {
                Poll::Ready(Some(chunk)) => {
                    self.read_buf.extend(chunk);
                }
                Poll::Ready(None) => return Poll::Ready(Ok(())),
                Poll::Pending => return Poll::Pending,
            }
        }
        let max_copy = buf.remaining().min(self.read_buf.len());
        let mut temp = vec![0u8; max_copy];
        for slot in &mut temp {
            *slot = self.read_buf.pop_front().unwrap();
        }
        buf.put_slice(&temp);
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for MacOsSppStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.closed {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "RFCOMM channel is closed",
            )));
        }
        if self.pending_write.is_none() {
            let (reply_tx, reply_rx) = oneshot::channel();
            if self
                .cmd_tx
                .send(Command::Write {
                    handle: self.handle,
                    data: buf.to_vec(),
                    reply: reply_tx,
                })
                .is_err()
            {
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "IOBluetooth worker stopped",
                )));
            }
            self.pending_write = Some((buf.len(), reply_rx));
        }
        let (written, rx) = self.pending_write.as_mut().unwrap();
        match Pin::new(rx).poll(cx) {
            Poll::Ready(Ok(Ok(()))) => {
                let len = *written;
                self.pending_write = None;
                Poll::Ready(Ok(len))
            }
            Poll::Ready(Ok(Err(err))) => {
                self.pending_write = None;
                Poll::Ready(Err(err))
            }
            Poll::Ready(Err(_)) => {
                self.pending_write = None;
                Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "IOBluetooth worker dropped write reply",
                )))
            }
            Poll::Pending => Poll::Pending,
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if !self.closed {
            self.closed = true;
            let _ = self.cmd_tx.send(Command::Close {
                handle: self.handle,
            });
        }
        Poll::Ready(Ok(()))
    }
}
