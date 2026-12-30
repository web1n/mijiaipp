use super::{MacAddress, PairedDevice};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_io_bluetooth::IOBluetoothDevice;
use std::io;

pub(super) fn list_paired_sync() -> io::Result<Vec<PairedDevice>> {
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

pub(super) fn find_paired_device(mac: MacAddress) -> Option<Retained<IOBluetoothDevice>> {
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
