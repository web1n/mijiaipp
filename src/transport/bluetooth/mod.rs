#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::pin::Pin;
use std::str::FromStr;
use std::sync::{Arc, Mutex as StdMutex};
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{Mutex, OwnedMutexGuard};
use uuid::Uuid;

#[cfg(target_os = "macos")]
pub use macos::{install_desktop_loop, tick_desktop_loop};

pub const SPP_UUID: Uuid = Uuid::from_u128(0x00001101_0000_1000_8000_00805f9b34fb);

#[derive(Clone, Copy, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct MacAddress(pub [u8; 6]);

impl MacAddress {
    pub fn from_le_bytes(bytes: [u8; 6]) -> Self {
        Self([bytes[5], bytes[4], bytes[3], bytes[2], bytes[1], bytes[0]])
    }

    pub fn to_key(self) -> String {
        format!(
            "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
            self.0[0], self.0[1], self.0[2], self.0[3], self.0[4], self.0[5]
        )
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn to_dash_string(self) -> String {
        format!(
            "{:02x}-{:02x}-{:02x}-{:02x}-{:02x}-{:02x}",
            self.0[0], self.0[1], self.0[2], self.0[3], self.0[4], self.0[5]
        )
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn to_u64(self) -> u64 {
        u64::from(self.0[0]) << 40
            | u64::from(self.0[1]) << 32
            | u64::from(self.0[2]) << 24
            | u64::from(self.0[3]) << 16
            | u64::from(self.0[4]) << 8
            | u64::from(self.0[5])
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn from_u64(value: u64) -> Self {
        Self([
            ((value >> 40) & 0xFF) as u8,
            ((value >> 32) & 0xFF) as u8,
            ((value >> 24) & 0xFF) as u8,
            ((value >> 16) & 0xFF) as u8,
            ((value >> 8) & 0xFF) as u8,
            (value & 0xFF) as u8,
        ])
    }
}

impl fmt::Display for MacAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
            self.0[0], self.0[1], self.0[2], self.0[3], self.0[4], self.0[5]
        )
    }
}

impl fmt::Debug for MacAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl FromStr for MacAddress {
    type Err = io::Error;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let parts: Vec<&str> = text.trim().split([':', '-']).collect();
        if parts.len() != 6 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Invalid Bluetooth MAC address",
            ));
        }
        let mut bytes = [0u8; 6];
        for (dst, part) in bytes.iter_mut().zip(parts) {
            if part.len() != 2 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Invalid Bluetooth MAC address",
                ));
            }
            *dst = u8::from_str_radix(part, 16).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidInput, "Invalid Bluetooth MAC address")
            })?;
        }
        Ok(Self(bytes))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PairedDevice {
    pub mac: MacAddress,
    pub name: Option<String>,
}

pub trait SppIo: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> SppIo for T {}

pub struct SppStream {
    inner: Box<dyn SppIo>,
}

impl SppStream {
    pub(crate) fn new<T: SppIo + 'static>(inner: T) -> Self {
        Self {
            inner: Box::new(inner),
        }
    }
}

impl AsyncRead for SppStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for SppStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut *self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.inner).poll_shutdown(cx)
    }
}

pub struct BluetoothHub {
    device_locks: StdMutex<HashMap<MacAddress, Arc<Mutex<()>>>>,
    #[cfg(target_os = "macos")]
    platform: macos::MacOsBluetooth,
}

impl Default for BluetoothHub {
    fn default() -> Self {
        Self::new()
    }
}

impl BluetoothHub {
    pub fn new() -> Self {
        Self {
            device_locks: StdMutex::new(HashMap::new()),
            #[cfg(target_os = "macos")]
            platform: macos::MacOsBluetooth::new(),
        }
    }

    pub fn try_lock_device(&self, mac: MacAddress) -> Option<OwnedMutexGuard<()>> {
        let lock = {
            let mut map = self.device_locks.lock().unwrap();
            map.entry(mac)
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone()
        };
        lock.try_lock_owned().ok()
    }

    pub async fn lock_device(&self, mac: MacAddress) -> OwnedMutexGuard<()> {
        let lock = {
            let mut map = self.device_locks.lock().unwrap();
            map.entry(mac)
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone()
        };
        lock.lock_owned().await
    }

    pub async fn paired_devices(&self) -> io::Result<Vec<PairedDevice>> {
        #[cfg(target_os = "macos")]
        {
            self.platform.paired_devices().await
        }
        #[cfg(target_os = "linux")]
        {
            linux::paired_devices().await
        }
        #[cfg(target_os = "windows")]
        {
            windows::paired_devices().await
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Classic Bluetooth is not supported on this platform",
            ))
        }
    }

    pub async fn connect_spp(&self, mac: MacAddress, spp_uuid: Uuid) -> io::Result<SppStream> {
        #[cfg(target_os = "macos")]
        {
            self.platform.connect_spp(mac, spp_uuid).await
        }
        #[cfg(target_os = "linux")]
        {
            linux::connect_spp(mac, spp_uuid).await
        }
        #[cfg(target_os = "windows")]
        {
            windows::connect_spp(mac, spp_uuid).await
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            let _ = (mac, spp_uuid);
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Classic Bluetooth SPP is not supported on this platform",
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_formats_mac_addresses() {
        let mac: MacAddress = "f0-13-c1-7c-7f-47".parse().unwrap();
        assert_eq!(mac.to_string(), "F0:13:C1:7C:7F:47");
        assert_eq!(mac.to_key(), "f0:13:c1:7c:7f:47");
        assert_eq!(
            MacAddress::from_le_bytes([0x47, 0x7f, 0x7c, 0xc1, 0x13, 0xf0]),
            mac
        );
        assert!("not-a-mac".parse::<MacAddress>().is_err());
    }
}
