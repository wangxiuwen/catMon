//! NVMe SMART / Health Information (log 02h). Only issue storage property
//! queries with zero desired file access. Never keep a removable drive open.
use super::Group;
use std::{
    fs::File,
    mem::size_of,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    ptr::{null, null_mut},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Storage::FileSystem::QueryDosDeviceW,
    System::{Ioctl::*, IO::DeviceIoControl},
};

#[derive(Default)]
pub(super) struct Reader {
    drives: Vec<u32>,
    scanned: Option<Instant>,
}
impl Reader {
    pub(super) fn sample(&mut self) -> Vec<Group> {
        // Don't probe unsupported drives on every refresh.
        let scanning = self
            .scanned
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(60));
        if scanning {
            self.drives = indices();
            self.scanned = Some(Instant::now());
        }
        let mut groups = vec![];
        self.drives.retain(|&index| {
            if let Some(log) = read_log(index) {
                groups.push(decode(index, &log));
                true
            } else {
                false
            }
        });
        groups
    }
}

fn indices() -> Vec<u32> {
    let mut names = vec![0u16; 32768];
    let len = unsafe { QueryDosDeviceW(null(), names.as_mut_ptr(), names.len() as u32) };
    let mut indices: Vec<_> = names[..len as usize]
        .split(|&u| u == 0)
        .filter_map(|s| {
            String::from_utf16_lossy(s)
                .strip_prefix("PhysicalDrive")?
                .parse::<u32>()
                .ok()
        })
        .collect();
    indices.sort_unstable();
    indices.dedup();
    indices
}

// STORAGE_PROPERTY_QUERY.AdditionalParameters starts at byte 8. On return
// the same buffer begins with STORAGE_PROTOCOL_DATA_DESCRIPTOR.
#[repr(C)]
struct Query {
    property: u32,
    query_type: u32,
    protocol: STORAGE_PROTOCOL_SPECIFIC_DATA,
    log: [u8; 512],
}
fn read_log(index: u32) -> Option<[u8; 512]> {
    let drive = File::options()
        .access_mode(0)
        .share_mode(3)
        .open(format!(r"\\.\PhysicalDrive{index}"))
        .ok()?;
    let offset = size_of::<STORAGE_PROTOCOL_SPECIFIC_DATA>() as u32;
    let mut query = Query {
        property: StorageDeviceProtocolSpecificProperty as u32,
        query_type: PropertyStandardQuery as u32,
        protocol: STORAGE_PROTOCOL_SPECIFIC_DATA {
            ProtocolType: ProtocolTypeNvme,
            DataType: NVMeDataTypeLogPage as u32,
            ProtocolDataRequestValue: 2,
            ProtocolDataOffset: offset,
            ProtocolDataLength: 512,
            ..Default::default()
        },
        log: [0; 512],
    };
    let mut got = 0;
    let size = size_of::<Query>() as u32;
    let ptr = (&raw mut query).cast();
    let ok = unsafe {
        DeviceIoControl(
            drive.as_raw_handle(),
            IOCTL_STORAGE_QUERY_PROPERTY,
            ptr,
            size,
            ptr,
            size,
            &mut got,
            null_mut(),
        )
    };
    let p = query.protocol;
    if ok == 0
        || got != size
        || p.ProtocolType != ProtocolTypeNvme
        || p.DataType != NVMeDataTypeLogPage as u32
        || p.ProtocolDataOffset != offset
        || p.ProtocolDataLength < 512
        || query.log.iter().all(|&x| x == 0)
    {
        return None;
    }
    Some(query.log)
}

fn decode(index: u32, log: &[u8; 512]) -> Group {
    let mut g = Group::new(
        &format!("nvme/{index}"),
        &format!("NVMe · 磁盘 {index}"),
        "Storage",
    );
    // Skip missing optional temperature channels independently.
    for (i, pos) in std::iter::once(1).chain((200..216).step_by(2)).enumerate() {
        let kelvin = u16::from_le_bytes([log[pos], log[pos + 1]]);
        let c = kelvin as f64 - 273.15;
        if (-40.0..150.).contains(&c) {
            let name = if i == 0 {
                "Composite Temperature".into()
            } else {
                format!("Temperature #{i}")
            };
            g.add(&format!("temp/{i}"), "Temperature", &name, c);
        }
    }
    if log[3] <= 100 {
        g.add("spare", "Level", "Available Spare", log[3] as f64);
    }
    g.add("wear", "Level", "Percentage Used", log[5] as f64);
    for (key, name, pos) in [
        ("read", "Data Read", 32),
        ("write", "Data Written", 48),
        ("cycles", "Power On Count", 112),
        ("hours", "Power On Hours", 128),
    ] {
        let n = u128::from_le_bytes(log[pos..pos + 16].try_into().unwrap()) as f64;
        if pos < 64 {
            g.add(key, "Data", name, n * 512000. / 1073741824.);
        } else {
            g.add(key, "Factor", name, n);
        }
    }
    g
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn partial_health_log_keeps_valid_channels_and_uses_binary_units() {
        let mut log = [0; 512];
        log[1..3].copy_from_slice(&300u16.to_le_bytes());
        log[202..204].copy_from_slice(&320u16.to_le_bytes());
        log[32..48].copy_from_slice(&2097152u128.to_le_bytes());
        let group = decode(12, &log);
        assert_eq!(
            group
                .items
                .iter()
                .filter(|m| m.kind == "Temperature")
                .count(),
            2
        );
        assert!((group.items[0].value - 26.85).abs() < 0.001);
        assert_eq!(
            group
                .items
                .iter()
                .find(|m| m.name == "Data Read")
                .unwrap()
                .value,
            1000.
        );
    }
}
