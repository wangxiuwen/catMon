//! Optional local sensors from programs that already publish the Hardware
//! Monitor WMI schema. No service, provider or driver is installed by CatMon.
use super::Group;
use std::time::{Duration, Instant};
use windows::{
    core::{w, BSTR, PCWSTR},
    Win32::System::{
        Com::*,
        Variant::{VARIANT, VT_BSTR, VT_R4, VT_R8},
        Wmi::*,
    },
};

pub(super) struct Apartment;
impl Apartment {
    pub(super) fn init() -> Option<Self> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .ok()
            .map(|_| Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

#[derive(Default)]
pub(super) struct Reader {
    service: Option<IWbemServices>,
    retry: Option<Instant>,
}

fn connect() -> Option<IWbemServices> {
    let locator: IWbemLocator =
        unsafe { CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER) }.ok()?;
    let empty = BSTR::new();
    for namespace in [r"ROOT\LibreHardwareMonitor", r"ROOT\OpenHardwareMonitor"] {
        if let Ok(service) = unsafe {
            locator.ConnectServer(
                &BSTR::from(namespace),
                &empty,
                &empty,
                &empty,
                WBEM_FLAG_CONNECT_USE_MAX_WAIT.0,
                &empty,
                None,
            )
        } {
            return Some(service);
        }
    }
    None
}
fn field(row: &IWbemClassObject, key: PCWSTR) -> Option<VARIANT> {
    let mut v = VARIANT::default();
    unsafe { row.Get(key, 0, &mut v, None, None) }.ok()?;
    Some(v)
}
fn string(row: &IWbemClassObject, key: PCWSTR) -> Option<String> {
    let v = field(row, key)?;
    if v.vt() != VT_BSTR {
        return None;
    }
    let s = BSTR::try_from(&v).ok()?.to_string();
    (!s.is_empty() && s.len() <= 256).then_some(s)
}

fn category(parent: &str) -> &'static str {
    let device = parent
        .trim_start_matches('/')
        .split('/')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if device.ends_with("cpu") {
        "Cpu"
    } else if device.starts_with("gpu") {
        "Gpu"
    } else if matches!(device.as_str(), "hdd" | "ssd" | "nvme" | "storage") {
        "Storage"
    } else if matches!(device.as_str(), "ram" | "memory") {
        "Memory"
    } else {
        "Other"
    }
}

fn collect(service: &IWbemServices) -> Option<Vec<Group>> {
    let fields = BSTR::from("SELECT Identifier,Parent,SensorType,Name,Value FROM Sensor");
    let rows = unsafe {
        service.ExecQuery(
            &BSTR::from("WQL"),
            &fields,
            WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
            None,
        )
    }
    .ok()?;
    let mut groups = std::collections::BTreeMap::new();
    let deadline = Instant::now() + Duration::from_millis(700);
    for _ in 0..1024 {
        if Instant::now() >= deadline {
            return None;
        }
        let mut slot = [None];
        let mut n = 0;
        let status = unsafe { rows.Next(150, &mut slot, &mut n) };
        if status.is_err() || status.0 == WBEM_S_TIMEDOUT.0 {
            return None;
        }
        if n == 0 {
            break;
        }
        let row = slot[0].as_ref()?;
        let Some(value) = field(row, w!("Value")) else {
            continue;
        };
        // Null, unavailable readings must never become zero through COM coercion.
        if !matches!(value.vt(), VT_R4 | VT_R8) {
            continue;
        }
        let Ok(value) = f64::try_from(&value) else {
            continue;
        };
        let (Some(parent), Some(id), Some(kind), Some(name)) = (
            string(row, w!("Parent")),
            string(row, w!("Identifier")),
            string(row, w!("SensorType")),
            string(row, w!("Name")),
        ) else {
            continue;
        };
        if !value.is_finite() || (kind == "Temperature" && !(-80.0..150.0).contains(&value)) {
            continue;
        }
        let group = groups.entry(parent.clone()).or_insert_with(|| {
            Group::new(
                &format!("wmi{parent}"),
                &format!("WMI · {}", parent.trim_start_matches('/')),
                category(&parent),
            )
        });
        group.add(&id, &kind, &name, value);
    }
    Some(groups.into_values().collect())
}

impl Reader {
    pub(super) fn sample(&mut self) -> Vec<Group> {
        if self.retry.is_some_and(|t| Instant::now() < t) {
            return vec![];
        }
        if self.service.is_none() {
            self.service = connect();
        }
        if let Some(groups) = self
            .service
            .as_ref()
            .and_then(collect)
            .filter(|g| !g.is_empty())
        {
            return groups;
        }
        self.service = None;
        self.retry = Some(Instant::now() + Duration::from_secs(60));
        vec![]
    }
}
#[cfg(test)]
mod tests {
    use super::category;
    #[test]
    fn classify_by_hardware_parent_instead_of_user_editable_sensor_names() {
        assert_eq!(category("/intelcpu/0"), "Cpu");
        assert_eq!(category("/gpu-nvidia/0"), "Gpu");
        assert_eq!(category("/mainboard/0/cpu"), "Other");
    }
}
