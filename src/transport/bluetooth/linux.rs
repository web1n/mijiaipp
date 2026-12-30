use std::io;

use bluer::rfcomm::{SocketAddr, Stream};
use bluer::{Address, Session};
use uuid::Uuid;

use super::{MacAddress, PairedDevice, SppStream};

pub(super) async fn paired_devices() -> io::Result<Vec<PairedDevice>> {
    let session = Session::new().await.map_err(io::Error::other)?;
    let adapter = session.default_adapter().await.map_err(io::Error::other)?;
    let addresses = adapter.device_addresses().await.map_err(io::Error::other)?;
    let mut paired = Vec::new();
    for address in addresses {
        let Ok(device) = adapter.device(address) else {
            continue;
        };
        if !device.is_paired().await.unwrap_or(false) {
            continue;
        }
        let name = device.name().await.ok().flatten().filter(|s| !s.is_empty());
        paired.push(PairedDevice {
            mac: MacAddress(address.0),
            name,
        });
    }
    Ok(paired)
}

pub(super) async fn connect_spp(mac: MacAddress, _spp_uuid: Uuid) -> io::Result<SppStream> {
    let session = Session::new().await.map_err(io::Error::other)?;
    let adapter = session.default_adapter().await.map_err(io::Error::other)?;
    let address = Address(mac.0);
    let device = adapter.device(address).map_err(io::Error::other)?;
    if !device.is_paired().await.unwrap_or(false) {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("Bluetooth device {mac} is not paired"),
        ));
    }
    let stream = Stream::connect(SocketAddr::new(address, 1))
        .await
        .map_err(io::Error::other)?;
    Ok(SppStream::new(stream))
}
