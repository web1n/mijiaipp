use std::io;
use std::mem::{size_of, zeroed};

use windows::Win32::Devices::Bluetooth::{
    BLUETOOTH_DEVICE_INFO, BLUETOOTH_DEVICE_SEARCH_PARAMS, BluetoothFindDeviceClose,
    BluetoothFindFirstDevice, BluetoothFindNextDevice,
};

use super::super::{MacAddress, PairedDevice};

pub(in crate::transport::bluetooth) async fn paired_devices() -> io::Result<Vec<PairedDevice>> {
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
