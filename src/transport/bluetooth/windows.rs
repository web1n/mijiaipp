use std::collections::VecDeque;
use std::io;
use std::mem::{size_of, zeroed};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};
use std::thread;

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;
use windows::Win32::Devices::Bluetooth::{
    AF_BTH, BLUETOOTH_DEVICE_INFO, BLUETOOTH_DEVICE_SEARCH_PARAMS, BTHPROTO_RFCOMM,
    BluetoothFindDeviceClose, BluetoothFindFirstDevice, BluetoothFindNextDevice, SOCKADDR_BTH,
};
use windows::Win32::Networking::WinSock::{
    SOCK_STREAM, SOCKET, SOCKET_ERROR, WSADATA, WSAStartup, closesocket, connect, recv, send,
    socket,
};
use windows::core::GUID;

use super::{MacAddress, PairedDevice, SppStream};

pub(super) async fn paired_devices() -> io::Result<Vec<PairedDevice>> {
    tokio::task::spawn_blocking(paired_devices_sync)
        .await
        .map_err(io::Error::other)?
}

fn paired_devices_sync() -> io::Result<Vec<PairedDevice>> {
    let params = BLUETOOTH_DEVICE_SEARCH_PARAMS {
        dwSize: size_of::<BLUETOOTH_DEVICE_SEARCH_PARAMS>() as u32,
        fReturnAuthenticated: true.into(),
        fReturnRemembered: true.into(),
        fReturnUnknown: false.into(),
        fReturnConnected: true.into(),
        fIssueInquiry: false.into(),
        cTimeoutMultiplier: 0,
        hRadio: Default::default(),
    };
    let mut info: BLUETOOTH_DEVICE_INFO = unsafe { zeroed() };
    info.dwSize = size_of::<BLUETOOTH_DEVICE_INFO>() as u32;

    let mut result = Vec::new();
    let handle = unsafe { BluetoothFindFirstDevice(&params, &mut info) };
    let Ok(handle) = handle else {
        return Ok(result);
    };
    loop {
        if info.fAuthenticated.as_bool() {
            let mac = MacAddress::from_u64(unsafe { info.Address.Anonymous.ullLong });
            let end = info
                .szName
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(info.szName.len());
            let name = String::from_utf16_lossy(&info.szName[..end]);
            let name = (!name.is_empty()).then_some(name);
            result.push(PairedDevice { mac, name });
        }
        if unsafe { BluetoothFindNextDevice(handle, &mut info) }.is_err() {
            break;
        }
    }
    let _ = unsafe { BluetoothFindDeviceClose(handle) };
    Ok(result)
}

pub(super) async fn connect_spp(mac: MacAddress, spp_uuid: Uuid) -> io::Result<SppStream> {
    let paired = paired_devices().await?;
    if !paired.iter().any(|d| d.mac == mac) {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("Bluetooth device {mac} is not paired"),
        ));
    }
    let sock = tokio::task::spawn_blocking(move || connect_rfcomm_sync(mac, spp_uuid))
        .await
        .map_err(io::Error::other)??;
    Ok(SppStream::new(WindowsSppStream::new(sock)))
}

fn connect_rfcomm_sync(mac: MacAddress, spp_uuid: Uuid) -> io::Result<SOCKET> {
    let mut wsa: WSADATA = unsafe { zeroed() };
    let rc = unsafe { WSAStartup(0x0202, &mut wsa) };
    if rc != 0 {
        return Err(io::Error::other(format!("WSAStartup failed with {rc}")));
    }
    let sock = unsafe { socket(i32::from(AF_BTH), SOCK_STREAM, BTHPROTO_RFCOMM as i32) }
        .map_err(io::Error::other)?;
    let (d1, d2, d3, d4) = spp_uuid.as_fields();
    let addr = SOCKADDR_BTH {
        addressFamily: AF_BTH,
        btAddr: mac.to_u64(),
        serviceClassId: GUID::from_values(d1, d2, d3, *d4),
        port: 0,
    };
    let rc = unsafe {
        connect(
            sock,
            &addr as *const SOCKADDR_BTH as *const _,
            size_of::<SOCKADDR_BTH>() as i32,
        )
    };
    if rc == SOCKET_ERROR {
        let err = io::Error::last_os_error();
        unsafe {
            closesocket(sock);
        }
        return Err(err);
    }
    Ok(sock)
}

struct WindowsSppStream {
    sock: SOCKET,
    closed: Arc<AtomicBool>,
    rx: mpsc::UnboundedReceiver<io::Result<Vec<u8>>>,
    read_buf: VecDeque<u8>,
    pending_write: Option<(usize, oneshot::Receiver<io::Result<()>>)>,
}

impl WindowsSppStream {
    fn new(sock: SOCKET) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let closed = Arc::new(AtomicBool::new(false));
        let closed_reader = closed.clone();
        thread::spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                let n = unsafe { recv(sock, &mut buf, Default::default()) };
                if n > 0 {
                    if tx.send(Ok(buf[..n as usize].to_vec())).is_err() {
                        break;
                    }
                } else if n == 0 || closed_reader.load(Ordering::Relaxed) {
                    break;
                } else {
                    let _ = tx.send(Err(io::Error::last_os_error()));
                    break;
                }
            }
        });
        Self {
            sock,
            closed,
            rx,
            read_buf: VecDeque::new(),
            pending_write: None,
        }
    }

    fn close_socket(&self) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            unsafe {
                closesocket(self.sock);
            }
        }
    }
}

impl Drop for WindowsSppStream {
    fn drop(&mut self) {
        self.close_socket();
    }
}

impl AsyncRead for WindowsSppStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.read_buf.is_empty() {
            match self.rx.poll_recv(cx) {
                Poll::Ready(Some(Ok(chunk))) => self.read_buf.extend(chunk),
                Poll::Ready(Some(Err(err))) => return Poll::Ready(Err(err)),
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

impl AsyncWrite for WindowsSppStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.closed.load(Ordering::Relaxed) {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "RFCOMM socket is closed",
            )));
        }
        if self.pending_write.is_none() {
            let sock = self.sock;
            let data = buf.to_vec();
            let len = data.len();
            let (tx, rx) = oneshot::channel();
            tokio::task::spawn_blocking(move || {
                let mut sent = 0;
                while sent < data.len() {
                    let n = unsafe { send(sock, &data[sent..], Default::default()) };
                    if n <= 0 {
                        let _ = tx.send(Err(io::Error::last_os_error()));
                        return;
                    }
                    sent += n as usize;
                }
                let _ = tx.send(Ok(()));
            });
            self.pending_write = Some((len, rx));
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
                    "RFCOMM writer task stopped",
                )))
            }
            Poll::Pending => Poll::Pending,
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.close_socket();
        Poll::Ready(Ok(()))
    }
}
