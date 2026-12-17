// Count at the physical adapters. A download forwarded to a guest (e.g.
// WSL or Docker) also increments OutOctets on the host's virtual NIC.
// Adding both layers makes received traffic look like a matching upload.
use std::collections::HashMap;
use std::time::Instant;
use windows::Win32::NetworkManagement::{
    IpHelper::{
        FreeMibTable, GetIfTable2, IF_TYPE_SOFTWARE_LOOPBACK, IF_TYPE_TUNNEL, MIB_IF_ROW2,
        MIB_IF_TABLE2,
    },
    Ndis::{IfOperStatusUp, MediaConnectStateDisconnected},
};

// MIB_IF_ROW2.InterfaceAndOperStatusFlags in the Windows SDK (netioapi.h).
const HARDWARE: u8 = 1 << 0;
const FILTER: u8 = 1 << 1;
const ENDPOINT: u8 = 1 << 7;

fn is_physical(row: &MIB_IF_ROW2) -> bool {
    row.InterfaceAndOperStatusFlags._bitfield & (HARDWARE | FILTER | ENDPOINT) == HARDWARE
        && !matches!(row.Type, IF_TYPE_SOFTWARE_LOOPBACK | IF_TYPE_TUNNEL)
}

fn eligible(row: &MIB_IF_ROW2, physical_only: bool) -> bool {
    let flags = row.InterfaceAndOperStatusFlags._bitfield;
    flags & (FILTER | ENDPOINT) == 0
        && (!physical_only || flags & HARDWARE != 0)
        && row.OperStatus == IfOperStatusUp
        && row.MediaConnectState != MediaConnectStateDisconnected
        && !matches!(row.Type, IF_TYPE_SOFTWARE_LOOPBACK | IF_TYPE_TUNNEL)
}

struct Table(*mut MIB_IF_TABLE2);
impl Drop for Table {
    fn drop(&mut self) {
        unsafe { FreeMibTable(self.0.cast()) }
    }
}
impl Table {
    fn get() -> Option<Self> {
        let mut raw = std::ptr::null_mut();
        if unsafe { GetIfTable2(&mut raw) }.is_err() || raw.is_null() {
            return None;
        }
        Some(Self(raw))
    }

    fn rows(&self) -> &[MIB_IF_ROW2] {
        // Windows owns the variable-length array until FreeMibTable.
        unsafe {
            let first = std::ptr::addr_of!((*self.0).Table).cast::<MIB_IF_ROW2>();
            std::slice::from_raw_parts(first, (*self.0).NumEntries as usize)
        }
    }
}

#[derive(Default)]
pub struct Counters {
    past: HashMap<u128, (u64, u64)>,
    current: HashMap<u128, (u64, u64)>,
    totals: (u64, u64),
    last: Option<Instant>,
    pub source: String,
}
impl Counters {
    pub fn new() -> Self {
        let mut net = Self::default();
        net.read();
        net
    }

    pub fn read(&mut self) -> (f64, f64, u64, u64) {
        let Some(table) = Table::get() else {
            self.source.clear();
            self.source.push_str("网卡计数器暂不可用");
            return (0., 0., self.totals.0, self.totals.1);
        };
        let now = Instant::now();
        let dt = self
            .last
            .replace(now)
            .map_or(1., |t| now.duration_since(t).as_secs_f64())
            .max(0.05);
        self.rates(table.rows(), dt)
    }

    fn rates(&mut self, rows: &[MIB_IF_ROW2], dt: f64) -> (f64, f64, u64, u64) {
        let (mut down, mut up) = (0u64, 0u64);
        self.totals = (0, 0);
        self.current.clear();
        self.source.clear();
        // Guests may only expose synthetic NICs. Never switch to a virtual
        // switch merely because a real adapter has lost its connection.
        let physical_only = rows.iter().any(is_physical);
        for row in rows.iter().filter(|r| eligible(r, physical_only)) {
            // Each physical interface has its own counter history. Do not
            // subtract totals across adapters when the active set changes.
            let id = row.InterfaceGuid.to_u128();
            if self.current.contains_key(&id) {
                continue;
            }
            let (rx, tx) = (row.InOctets, row.OutOctets);
            if let Some(&(old_rx, old_tx)) = self.past.get(&id) {
                down = down.saturating_add(rx.saturating_sub(old_rx));
                up = up.saturating_add(tx.saturating_sub(old_tx));
            }
            self.current.insert(id, (rx, tx));
            self.totals.0 = self.totals.0.saturating_add(rx);
            self.totals.1 = self.totals.1.saturating_add(tx);

            if !self.source.is_empty() {
                self.source.push_str("、");
            }
            let n = row
                .Alias
                .iter()
                .position(|&u| u == 0)
                .unwrap_or(row.Alias.len());
            if n == 0 {
                self.source
                    .push_str(&format!("网卡 #{}", row.InterfaceIndex));
            } else {
                self.source.extend(
                    char::decode_utf16(row.Alias[..n].iter().copied())
                        .map(|ch| ch.unwrap_or(char::REPLACEMENT_CHARACTER))
                        .filter(|ch| !ch.is_control()),
                );
            }
        }
        if self.current.is_empty() {
            // A virtual switch can stay up after Wi-Fi is disconnected.
            self.source.push_str("网卡未连接");
        } else if !physical_only {
            self.source.push_str("（虚拟）");
        }
        std::mem::swap(&mut self.current, &mut self.past);
        (
            down as f64 / dt,
            up as f64 / dt,
            self.totals.0,
            self.totals.1,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::NetworkManagement::Ndis::{IfOperStatusDown, MediaConnectStateConnected};

    fn nic(index: u32, alias: &str, flags: u8, rx: u64, tx: u64) -> MIB_IF_ROW2 {
        let mut row = MIB_IF_ROW2 {
            InterfaceIndex: index,
            Type: 6,
            OperStatus: IfOperStatusUp,
            MediaConnectState: MediaConnectStateConnected,
            PhysicalAddressLength: 6,
            ReceiveLinkSpeed: 1_000_000_000,
            TransmitLinkSpeed: 1_000_000_000,
            InOctets: rx,
            OutOctets: tx,
            ..Default::default()
        };
        row.InterfaceAndOperStatusFlags._bitfield = flags;
        row.InterfaceGuid.data1 = index;
        for (slot, code) in row.Alias.iter_mut().zip(alias.encode_utf16()) {
            *slot = code;
        }
        row
    }

    #[test]
    fn guest_download_is_not_host_upload_and_real_upload_is_preserved() {
        let mut c = Counters::default();
        let mut wifi = nic(19, "Wi-Fi", HARDWARE | 4, 300, 100);
        let mut guest = nic(38, "vEthernet (WSL)", 0, 2000, 3000);
        assert_eq!(c.rates(&[wifi, guest], 1.), (0., 0., 300, 100));
        // The host forwards the download to a guest over a virtual switch.
        wifi.InOctets += 50_000_000;
        wifi.OutOctets += 200_000;
        guest.InOctets += 150_000;
        guest.OutOctets += 49_000_000;
        let (down, up, rx, tx) = c.rates(&[guest, wifi], 2.);
        assert_eq!((down, up), (25_000_000., 100_000.));
        assert_eq!((rx, tx), (wifi.InOctets, wifi.OutOctets));
        assert_eq!(c.source, "Wi-Fi");
        // A genuine symmetric transfer on the physical link must remain symmetric.
        wifi.InOctets += 30_000_000;
        wifi.OutOctets += 30_000_000;
        guest.InOctets += 30_000_000;
        let (down, up, _, _) = c.rates(&[wifi, guest], 1.);
        assert_eq!((down, up), (30_000_000., 30_000_000.));
    }

    #[test]
    fn disconnected_physical_link_does_not_fall_back_to_virtual_traffic() {
        let mut c = Counters::default();
        let mut wifi = nic(19, "Wi-Fi", HARDWARE, 42, 68);
        let mut host_only = nic(13, "Ethernet", 0, 9000, 600);
        c.rates(&[wifi, host_only], 1.);
        host_only.OutOctets += 35_000_000;
        wifi.MediaConnectState = MediaConnectStateDisconnected;
        assert_eq!(c.rates(&[wifi, host_only], 1.), (0., 0., 0, 0));
        wifi.MediaConnectState = MediaConnectStateConnected;
        wifi.OutOctets += 8_000_000;
        assert_eq!(c.rates(&[wifi], 1.), (0., 0., 42, 8_000_068));
        wifi.OutOctets = 10;
        wifi.InOctets += 12;
        assert_eq!(c.rates(&[wifi], 1.), (12., 0., 54, 10));
        wifi.OperStatus = IfOperStatusDown;
        assert_eq!(c.rates(&[wifi], 1.), (0., 0., 0, 0));
    }

    #[test]
    fn switch_and_combine_links_without_double_counting() {
        let mut c = Counters::default();
        let mut a = nic(19, "Wi-Fi", HARDWARE, 2000, 1200);
        let mut b = nic(5, "以太网", HARDWARE, 20_000_000, 10_000_000);
        c.rates(&[a], 1.);
        a.InOctets += 1024;
        assert_eq!(c.rates(&[a, b, a], 1.), (1024., 0., 20_003_024, 10_001_200));
        assert_eq!(c.source, "Wi-Fi、以太网");
        b.OutOctets += 512;
        a.InOctets += 1024;
        assert_eq!(c.rates(&[b, a], 2.), (512., 256., 20_004_048, 10_001_712));
        b.OutOctets += 20;
        assert_eq!(c.rates(&[b], 1.), (0., 20., 20_000_000, 10_000_532));
    }

    #[test]
    fn guest_with_only_virtual_adapters_can_still_measure_traffic() {
        let mut c = Counters::default();
        let mut virtual_nic = nic(5, "Ethernet", 0, 0, 0);
        c.rates(&[virtual_nic], 1.);
        virtual_nic.InOctets += 42;
        assert_eq!(c.rates(&[virtual_nic], 1.), (42., 0., 42, 0));
        assert_eq!(c.source, "Ethernet（虚拟）");
    }

    #[test]
    fn exclude_filter_endpoint_loopback_and_tunnel_rows() {
        let mut a = nic(1, "x", HARDWARE | FILTER, 1, 2);
        assert!(!eligible(&a, true));
        a.InterfaceAndOperStatusFlags._bitfield = HARDWARE | ENDPOINT;
        assert!(!eligible(&a, true));
        a.InterfaceAndOperStatusFlags._bitfield = HARDWARE;
        a.Type = IF_TYPE_SOFTWARE_LOOPBACK;
        assert!(!eligible(&a, true));
        a.Type = IF_TYPE_TUNNEL;
        assert!(!eligible(&a, true));
    }

    #[test]
    #[ignore = "requires live Windows IP Helper counters"]
    fn live_adapter_counters_match_the_selected_rows() {
        let table = Table::get().expect("network counters");
        let mut c = Counters::default();
        let (_, _, rx, tx) = c.rates(table.rows(), 1.);
        let physical_only = table.rows().iter().any(is_physical);
        let included: Vec<_> = table
            .rows()
            .iter()
            .filter(|r| eligible(r, physical_only))
            .collect();
        assert_eq!(c.past.len(), included.len());
        assert_eq!(rx, included.iter().map(|r| r.InOctets).sum::<u64>());
        assert_eq!(tx, included.iter().map(|r| r.OutOctets).sum::<u64>());
    }
}
