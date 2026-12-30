use std::io;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_foundation::{NSObject, NSObjectProtocol};
use objc2_io_bluetooth::IOBluetoothDevice;

const TIMEOUT: Duration = Duration::from_secs(10);

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "RustIppSdpDelegate"]
    #[ivars = mpsc::Sender<i32>]
    struct SdpDelegate;

    unsafe impl NSObjectProtocol for SdpDelegate {}

    impl SdpDelegate {
        #[unsafe(method(sdpQueryComplete:status:))]
        fn sdp_query_complete(&self, _device: Option<&IOBluetoothDevice>, status: i32) {
            // IOBluetooth can call back after Rust has stopped waiting
            let _callback_owner = unsafe { Retained::from_raw(std::ptr::from_ref(self).cast_mut()) };
            let _ = self.ivars().send(status);
        }
    }
);

pub(super) struct Query {
    pub(super) device: Retained<IOBluetoothDevice>,
    result: mpsc::Receiver<i32>,
    deadline: Instant,
}

impl Query {
    pub(super) fn start(device: Retained<IOBluetoothDevice>) -> io::Result<Self> {
        let (sender, result) = mpsc::channel();
        let delegate: Retained<SdpDelegate> =
            unsafe { msg_send![super(SdpDelegate::alloc().set_ivars(sender)), init] };
        // The framework stores the callback target unretained
        let callback_owner = Retained::into_raw(delegate.clone());
        let target: &AnyObject = delegate.as_ref();
        let status = unsafe { device.performSDPQuery(Some(target)) };
        if status != 0 {
            drop(unsafe { Retained::from_raw(callback_owner) });
            return Err(io::Error::other(format!(
                "IOBluetooth could not start SDP query (0x{status:08x})"
            )));
        }
        Ok(Self {
            device,
            result,
            deadline: Instant::now() + TIMEOUT,
        })
    }

    pub(super) fn result(&self) -> Option<io::Result<()>> {
        match self.result.try_recv() {
            Ok(0) => Some(Ok(())),
            Ok(status) => Some(Err(io::Error::other(format!(
                "IOBluetooth SDP query failed (0x{status:08x})"
            )))),
            Err(mpsc::TryRecvError::Empty) if Instant::now() < self.deadline => None,
            Err(_) => Some(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "IOBluetooth SDP query timed out",
            ))),
        }
    }
}
