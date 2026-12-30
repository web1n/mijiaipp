use std::ffi::c_void;
use std::io;
use std::sync::{Mutex as StdMutex, mpsc as std_mpsc};
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_foundation::{NSObject, NSObjectProtocol};
use objc2_io_bluetooth::{
    BluetoothRFCOMMChannelID, IOBluetoothDevice, IOBluetoothRFCOMMChannel,
    IOBluetoothRFCOMMChannelDelegate, IOBluetoothSDPServiceRecord, IOBluetoothSDPUUID,
};
use tokio::sync::{mpsc, oneshot};
use tracing::debug;

use super::device::find_paired_device;
use super::{MacAddress, sdp};

struct DelegateIvars {
    tx: StdMutex<Option<mpsc::UnboundedSender<Vec<u8>>>>,
    opened: StdMutex<Option<std_mpsc::Sender<i32>>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "RustIppRfcommDelegate"]
    #[ivars = DelegateIvars]
    struct RfcommDelegate;

    unsafe impl NSObjectProtocol for RfcommDelegate {}

    unsafe impl IOBluetoothRFCOMMChannelDelegate for RfcommDelegate {
        #[unsafe(method(rfcommChannelOpenComplete:status:))]
        unsafe fn rfcomm_channel_open_complete(
            &self,
            _channel: Option<&IOBluetoothRFCOMMChannel>,
            status: i32,
        ) {
            if let Some(tx) = self.ivars().opened.lock().unwrap().take() {
                let _ = tx.send(status);
            }
        }

        #[unsafe(method(rfcommChannelWriteComplete:refcon:status:))]
        unsafe fn rfcomm_channel_write_complete(
            &self,
            channel: Option<&IOBluetoothRFCOMMChannel>,
            context: *mut c_void,
            status: i32,
        ) {
            if context.is_null() {
                return;
            }
            // Each successful writeAsync call transfers the pending buffer to its callback
            let write = unsafe { Box::from_raw(context.cast::<PendingWrite>()) };
            if let Some(channel) = channel.filter(|_| status == 0) {
                write.submit(channel);
            } else {
                let _ = write.reply.send(Err(io::Error::other(format!(
                    "IOBluetooth RFCOMM write failed (0x{status:08x})"
                ))));
            }
        }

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
    fn new(
        tx: mpsc::UnboundedSender<Vec<u8>>,
        opened: Option<std_mpsc::Sender<i32>>,
    ) -> Retained<Self> {
        let this = Self::alloc().set_ivars(DelegateIvars {
            tx: StdMutex::new(Some(tx)),
            opened: StdMutex::new(opened),
        });
        unsafe { msg_send![super(this), init] }
    }
}

pub(super) struct ActiveChannel {
    _device: Retained<IOBluetoothDevice>,
    pub(super) channel: Retained<IOBluetoothRFCOMMChannel>,
    _delegate: Retained<RfcommDelegate>,
}

pub(super) fn start_spp_query(mac: MacAddress) -> io::Result<sdp::Query> {
    let device = find_paired_device(mac).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("Bluetooth device {mac} is not paired"),
        )
    })?;

    // SDP establishes the baseband link asynchronously when needed
    sdp::Query::start(device)
}

pub(super) struct OpeningChannel {
    active: Option<ActiveChannel>,
    input: Option<mpsc::UnboundedReceiver<Vec<u8>>>,
    opened: std_mpsc::Receiver<i32>,
    deadline: Instant,
}

impl OpeningChannel {
    pub(super) fn start(
        mac: MacAddress,
        uuid16: u16,
        device: Retained<IOBluetoothDevice>,
    ) -> io::Result<Self> {
        let channel_id = spp_channel_id(&device, mac, uuid16)?;
        let (tx, input) = mpsc::unbounded_channel();
        let (ready, opened) = std_mpsc::channel();
        let delegate = RfcommDelegate::new(tx, Some(ready));
        let mut channel_out = None;
        let status = unsafe {
            device.openRFCOMMChannelAsync_withChannelID_delegate(
                Some(&mut channel_out),
                channel_id,
                Some(delegate.as_ref()),
            )
        };
        if status != 0 {
            return Err(io::Error::other(format!(
                "IOBluetooth could not open RFCOMM channel (0x{status:08x})"
            )));
        }
        let channel = channel_out
            .ok_or_else(|| io::Error::other("IOBluetooth returned no RFCOMM channel"))?;
        Ok(Self {
            active: Some(ActiveChannel {
                _device: device,
                channel,
                _delegate: delegate,
            }),
            input: Some(input),
            opened,
            deadline: Instant::now() + Duration::from_secs(10),
        })
    }

    pub(super) fn poll(
        &mut self,
    ) -> Option<io::Result<(ActiveChannel, mpsc::UnboundedReceiver<Vec<u8>>)>> {
        match self.opened.try_recv() {
            Ok(0) => Some(Ok((
                self.active.take().unwrap(),
                self.input.take().unwrap(),
            ))),
            Ok(status) => Some(Err(io::Error::other(format!(
                "IOBluetooth RFCOMM open failed (0x{status:08x})"
            )))),
            Err(std_mpsc::TryRecvError::Empty) if Instant::now() < self.deadline => None,
            Err(_) => Some(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "IOBluetooth RFCOMM open timed out",
            ))),
        }
    }
}

impl Drop for OpeningChannel {
    fn drop(&mut self) {
        if let Some(active) = self.active.take() {
            unsafe {
                let _ = active.channel.setDelegate(None);
                let _ = active.channel.closeChannel();
            }
        }
    }
}

fn spp_channel_id(
    device: &IOBluetoothDevice,
    mac: MacAddress,
    uuid16: u16,
) -> io::Result<BluetoothRFCOMMChannelID> {
    resolve_rfcomm_channel(device, uuid16).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("Bluetooth device {mac} has no RFCOMM service for UUID 0x{uuid16:04x}"),
        )
    })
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

struct PendingWrite {
    data: Vec<u8>,
    offset: usize,
    reply: oneshot::Sender<io::Result<()>>,
}

impl PendingWrite {
    fn submit(mut self: Box<Self>, channel: &IOBluetoothRFCOMMChannel) {
        if self.reply.is_closed() {
            return;
        }
        if self.offset == self.data.len() {
            let _ = self.reply.send(Ok(()));
            return;
        }
        let mtu = usize::from(unsafe { channel.getMTU() });
        let length = (self.data.len() - self.offset).min(if mtu == 0 { 127 } else { mtu });
        let data = self.data[self.offset..].as_mut_ptr().cast::<c_void>();
        self.offset += length;
        let context = Box::into_raw(self).cast::<c_void>();
        let status = unsafe { channel.writeAsync_length_refcon(data, length as u16, context) };
        if status != 0 {
            let write = unsafe { Box::from_raw(context.cast::<Self>()) };
            let _ = write.reply.send(Err(io::Error::other(format!(
                "IOBluetooth could not write RFCOMM data (0x{status:08x})"
            ))));
        }
    }
}

pub(super) fn write_channel(
    channel: &IOBluetoothRFCOMMChannel,
    data: Vec<u8>,
    reply: oneshot::Sender<io::Result<()>>,
) {
    Box::new(PendingWrite {
        data,
        offset: 0,
        reply,
    })
    .submit(channel);
}
