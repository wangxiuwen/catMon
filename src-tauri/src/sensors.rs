//! 复用主采样器的快照。设备查询在独立线程执行，避免慢驱动阻塞网速和托盘动画。
use crate::metrics::Snapshot;
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::sync::{atomic::Ordering, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager, State};

#[cfg(all(windows, target_arch = "x86_64"))]
mod adl;
#[cfg(windows)]
mod gpu;
#[cfg(windows)]
mod nvme;
#[cfg(windows)]
mod wmi;

#[derive(Serialize, Clone)]
struct Metric {
    id: String,
    name: String,
    #[serde(rename = "type")]
    kind: String,
    value: f64,
}

#[derive(Serialize, Clone)]
struct Group {
    id: String,
    name: String,
    #[serde(rename = "type")]
    kind: String,
    items: Vec<Metric>,
}
impl Group {
    fn new(id: &str, name: &str, kind: &str) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            kind: kind.into(),
            items: vec![],
        }
    }

    fn add(&mut self, key: &str, kind: &str, name: &str, value: f64) {
        if value.is_finite() {
            self.items.push(Metric {
                id: format!("{}/{}", self.id, key),
                name: name.into(),
                kind: kind.into(),
                value,
            });
        }
    }
}

#[derive(Serialize, Clone)]
struct Data {
    groups: Vec<Group>,
}

impl Data {
    fn system(snap: &Snapshot) -> Self {
        let mut cpu = Group::new("cpu", "CPU", "Cpu");
        cpu.add("total", "Load", "CPU 总使用率", snap.cpu as f64);
        for (i, v) in snap.cores.iter().enumerate() {
            cpu.add(
                &format!("load/{i}"),
                "Load",
                &format!("逻辑处理器 {} · 负载", i + 1),
                *v as f64,
            );
            if let Some(&mhz) = snap.core_mhz.get(i).filter(|&&x| x > 0) {
                cpu.add(
                    &format!("clock/{i}"),
                    "Clock",
                    &format!("逻辑处理器 {} · 频率", i + 1),
                    mhz as f64,
                );
            }
        }
        let mut groups = vec![cpu];
        for (id, name, used, total) in [
            ("ram", "物理内存", snap.mem_used, snap.mem_total),
            ("swap", "交换空间", snap.swap_used, snap.swap_total),
        ] {
            if total == 0 {
                continue;
            }
            let mut g = Group::new(id, name, "Memory");
            g.add("load", "Load", "使用率", 100. * used as f64 / total as f64);
            g.add("used", "Data", "已用容量", used as f64 / 1073741824.);
            g.add(
                "free",
                "Data",
                "可用容量",
                total.saturating_sub(used) as f64 / 1073741824.,
            );
            groups.push(g);
        }
        let mut net = Group::new("net", "网络", "Network");
        net.add("rx", "Throughput", "下载", snap.rx);
        net.add("tx", "Throughput", "上传", snap.tx);
        groups.push(net);
        // An ACPI thermal zone is not necessarily a CPU or package sensor.
        let mut thermal = Group::new("thermal", "系统热区", "Thermal");
        for (i, t) in snap.temps.iter().enumerate() {
            thermal.add(
                &format!("{i}/{}", t.label),
                "Temperature",
                &t.label,
                t.celsius as f64,
            );
        }
        if !thermal.items.is_empty() {
            groups.push(thermal)
        }
        Self { groups }
    }
}

#[derive(Serialize, Clone)]
pub struct Frame {
    data: Data,
    ts: u64,
    source: String,
}
#[derive(Serialize, Clone)]
struct Point {
    ts: u64,
    v: f64,
}
#[derive(Serialize, Clone)]
struct Series {
    lo: f64,
    hi: f64,
    total: f64,
    count: u64,
    points: VecDeque<Point>,
}
impl Series {
    fn new(value: f64) -> Self {
        Self {
            lo: value,
            hi: value,
            total: 0.,
            count: 0,
            points: VecDeque::with_capacity(64),
        }
    }
    fn push(&mut self, ts: u64, v: f64) {
        self.lo = self.lo.min(v);
        self.hi = self.hi.max(v);
        self.total += v;
        self.count += 1;
        while self.points.front().is_some_and(|p| {
            ts.saturating_sub(p.ts) > 120_000 || self.points.len() >= 64 || p.ts > ts
        }) {
            self.points.pop_front();
        }
        self.points.push_back(Point { ts, v });
    }
}
#[derive(Serialize, Clone)]
pub struct Archive {
    frame: Frame,
    history: HashMap<String, Series>,
}
#[derive(Serialize, Clone)]
pub struct GraphSample {
    cpu: f32,
    mem: f32,
    rx: f64,
    tx: f64,
    ts: u64,
}
#[derive(Default)]
struct Store {
    latest: Option<(Instant, Frame)>,
    history: HashMap<String, Series>,
    graph: VecDeque<GraphSample>,
}
#[derive(Default)]
pub struct Feed(Mutex<Store>);
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
impl Store {
    fn archive(&self) -> Option<Archive> {
        let (at, frame) = self.latest.as_ref()?;
        if at.elapsed() >= Duration::from_secs(12) {
            return None;
        }
        Some(Archive {
            frame: frame.clone(),
            history: self.history.clone(),
        })
    }
    fn record(&mut self, frame: Frame) {
        // Drop disconnected devices. Reusing a device slot must not resurrect
        // an unrelated sensor's statistics.
        let mut history = HashMap::with_capacity(self.history.len());
        for item in frame.data.groups.iter().flat_map(|g| &g.items) {
            let mut series = self
                .history
                .remove(&item.id)
                .unwrap_or_else(|| Series::new(item.value));
            series.push(frame.ts, item.value);
            history.insert(item.id.clone(), series);
        }
        self.history = history;
        self.latest = Some((Instant::now(), frame));
    }
}

#[cfg(windows)]
#[derive(Clone, Copy, Default, PartialEq)]
pub struct Overview {
    pub cpu: Option<i32>,
    pub gpu: Option<i32>,
    pub gpu_load: Option<u8>,
    pub dimm: Option<i32>,
    pub disks: [Option<i32>; 2],
    pub drive_numbers: [Option<u32>; 2],
    pub fans: [Option<i32>; 2],
    pub cpu_points: [u16; 24],
    pub gpu_points: [u16; 24],
}

#[cfg(windows)]
impl Store {
    fn overview(&self) -> Overview {
        let mut out = Overview::default();
        let Some((at, frame)) = &self.latest else {
            return out;
        };
        if at.elapsed() >= Duration::from_secs(10) {
            return out;
        }
        let groups = &frame.data.groups;
        let mut cpu = None;
        let mut gpu = None;
        let mut disks = out.disks.iter_mut().zip(out.drive_numbers.iter_mut());
        let mut fans = out.fans.iter_mut();
        for group in groups {
            let temps = || {
                group.items.iter().filter(|i| {
                    i.kind == "Temperature"
                        && i.value > 0.
                        && i.value < 150.
                        && ![
                            "Warning",
                            "Critical",
                            "Threshold",
                            "Limit",
                            "Maximum",
                            "Minimum",
                        ]
                        .iter()
                        .any(|k| i.name.contains(k))
                })
            };
            let hottest = || temps().max_by(|a, b| a.value.total_cmp(&b.value));
            match group.kind.as_str() {
                "Cpu" if cpu.is_none() => {
                    cpu = temps()
                        .find(|m| {
                            matches!(
                                m.name.as_str(),
                                "CPU Package" | "Core (Tctl/Tdie)" | "CPU Temperature"
                            )
                        })
                        .or_else(hottest);
                }
                "Gpu" if gpu.is_none() && out.gpu_load.is_none() => {
                    gpu = temps().next();
                    out.gpu_load = group
                        .items
                        .iter()
                        .find(|m| {
                            m.kind == "Load"
                                && matches!(m.name.as_str(), "GPU Core" | "GPU 负载" | "D3D 3D")
                        })
                        .map(|i| i.value.round().clamp(0., 100.) as u8);
                }
                "Memory" => {
                    out.dimm = out.dimm.max(hottest().map(|m| m.value.round() as i32));
                }
                "Storage" => {
                    if let Some(t) = temps().next() {
                        if let Some((slot, number)) = disks.next() {
                            *number = group.id.strip_prefix("nvme/").and_then(|s| s.parse().ok());
                            *slot = Some(t.value.round() as i32);
                        }
                    }
                }
                _ => {}
            }
            for f in group
                .items
                .iter()
                .filter(|i| i.kind == "Fan" && i.value >= 0.)
            {
                if let Some(slot) = fans.next() {
                    *slot = Some(f.value.round() as i32);
                }
            }
        }
        out.cpu = cpu.map(|m| m.value.round() as i32);
        out.gpu = gpu.map(|m| m.value.round() as i32);
        for (metric, points) in [(cpu, &mut out.cpu_points), (gpu, &mut out.gpu_points)] {
            if let Some(series) = metric.and_then(|m| self.history.get(&m.id)) {
                for (p, pt) in series.points.iter().rev().zip(points.iter_mut().rev()) {
                    if frame.ts.saturating_sub(p.ts) > 50_000 {
                        break;
                    }
                    *pt = (p.v * 10.).round() as u16;
                }
            }
        }
        out
    }
}
#[cfg(windows)]
pub fn overview(app: &AppHandle) -> Overview {
    app.state::<Feed>()
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .overview()
}

pub fn add_graph(app: &AppHandle, snap: &Snapshot) {
    let feed = app.state::<Feed>();
    let mut s = feed.0.lock().unwrap_or_else(|e| e.into_inner());
    let ts = now();
    let mem = snap.mem_used as f32 / snap.mem_total.max(1) as f32 * 100.;
    if s.graph
        .back()
        .is_some_and(|p| ts.saturating_sub(p.ts) > 10_000 || p.ts > ts)
    {
        s.graph.clear();
    }
    while s.graph.len() >= 120
        || s.graph
            .front()
            .is_some_and(|p| ts.saturating_sub(p.ts) > 120_000)
    {
        s.graph.pop_front();
    }
    s.graph.push_back(GraphSample {
        ts,
        cpu: snap.cpu,
        mem,
        rx: snap.rx,
        tx: snap.tx,
    });
}
#[tauri::command]
pub fn get_graphs(feed: State<'_, Feed>) -> VecDeque<GraphSample> {
    let mut recent = feed
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .graph
        .clone();
    recent.pop_back(); // current point is returned by get_snapshot
    recent
}
#[tauri::command]
pub fn get_sensor_feed(feed: State<'_, Feed>) -> Option<Archive> {
    feed.0.lock().unwrap_or_else(|e| e.into_inner()).archive()
}
#[tauri::command]
pub fn reset_sensor_history(feed: State<'_, Feed>) -> Option<Archive> {
    let mut s = feed.0.lock().unwrap_or_else(|e| e.into_inner());
    s.history.clear();
    if let Some((_, f)) = s.latest.as_ref() {
        let f = f.clone();
        for i in f.data.groups.iter().flat_map(|g| &g.items) {
            let mut series = Series::new(i.value);
            series.push(f.ts, i.value);
            s.history.insert(i.id.clone(), series);
        }
    }
    s.archive()
}

#[derive(Default)]
struct Reader {
    #[cfg(all(windows, target_arch = "x86_64"))]
    adl: std::cell::OnceCell<Option<adl::Reader>>,
    #[cfg(windows)]
    gpu: gpu::Reader,
    #[cfg(windows)]
    nvme: nvme::Reader,
    #[cfg(windows)]
    wmi: wmi::Reader,
}
impl Reader {
    fn sample(&mut self, data: Data) -> Frame {
        let frame = Frame {
            ts: now(),
            source: "系统计数器".into(),
            data,
        };
        #[cfg(windows)]
        let mut frame = frame;
        #[cfg(windows)]
        {
            let groups = &mut frame.data.groups;
            let mut append = |name: &str, mut extra: Vec<Group>| {
                if !extra.is_empty() {
                    frame.source.push_str(" · ");
                    frame.source.push_str(name);
                    groups.append(&mut extra);
                }
            };
            append("WDDM", self.gpu.sample());
            append("NVMe", self.nvme.sample());
            #[cfg(target_arch = "x86_64")]
            {
                self.adl.get_or_init(adl::Reader::open);
                if let Some(Some(adl)) = self.adl.get_mut() {
                    append("AMD ADL", adl.sample());
                }
            }
            append("WMI", self.wmi.sample());
        }
        frame
    }
}

pub fn start(app: AppHandle) {
    std::thread::spawn(move || {
        #[cfg(windows)]
        let _com = wmi::Apartment::init();
        let mut reader = None;
        let interval = Duration::from_secs(2);
        loop {
            let tick = Instant::now();
            let state = app.state::<crate::AppState>();
            let visible = || {
                state.main_visible.load(Ordering::Relaxed)
                    || (cfg!(windows) && state.ball_visible.load(Ordering::Relaxed))
            };
            if visible() {
                let data = state
                    .latest
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .as_ref()
                    .map(Data::system);
                if let Some(data) = data {
                    let frame = reader.get_or_insert_with(Reader::default).sample(data);
                    let for_ui = state
                        .main_visible
                        .load(Ordering::Relaxed)
                        .then(|| frame.clone());
                    app.state::<Feed>()
                        .0
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .record(frame);
                    if let Some(payload) = for_ui {
                        let _ = app.emit_to("main", "sensor-frame", payload);
                    }
                }
            } else {
                reader = None;
            }
            std::thread::sleep(
                interval
                    .saturating_sub(tick.elapsed())
                    .max(Duration::from_millis(200)),
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_points_but_full_session_stats() {
        let mut h = Series::new(0.);
        for i in 0..5000 {
            h.push(i * 2_000, i as f64);
        }
        assert_eq!((h.lo, h.hi, h.count), (0., 4999., 5000));
        assert_eq!(h.points.len(), 61);
        assert_eq!(h.total / h.count as f64, 2499.5);
        h.push(20_000_000, 5.);
        assert_eq!(h.points.len(), 1);
    }
    #[test]
    fn baseline_without_hardware_still_has_per_core_load_and_network() {
        let snap = Snapshot {
            cores: vec![23., 32.],
            core_mhz: vec![2600, 0],
            rx: 256.,
            tx: 10.,
            ..Default::default()
        };
        let mut store = Store::default();
        store.record(Frame {
            data: Data::system(&snap),
            ts: now(),
            source: String::new(),
        });
        let h = &store.history;
        assert_eq!(h["cpu/load/1"].hi, 32.);
        assert_eq!(h["cpu/clock/0"].lo, 2600.);
        assert!(!h.contains_key("cpu/clock/1"));
        assert_eq!((h["net/rx"].lo, h["net/tx"].hi), (256., 10.));
        assert!(!h.contains_key("ram/load"));
    }

    #[cfg(windows)]
    #[test]
    fn thermal_zone_is_not_cpu_and_detached_devices_expire() {
        let snap = Snapshot {
            temps: vec![crate::metrics::TempInfo {
                label: "Zone".into(),
                celsius: 31.,
            }],
            ..Default::default()
        };
        let mut store = Store::default();
        let mut data = Data::system(&snap);
        data.groups[0].add("package", "Temperature", "CPU Package", 63.);
        store.record(Frame {
            data,
            ts: now(),
            source: String::new(),
        });
        assert_eq!(store.overview().cpu, Some(63));
        store.record(Frame {
            data: Data::system(&snap),
            ts: now(),
            source: String::new(),
        });
        assert!(store.overview().cpu.is_none());
        assert!(!store.history.contains_key("cpu/package"));
        assert_eq!(store.history["thermal/0/Zone"].count, 2);
    }

    #[cfg(windows)]
    #[test]
    fn storage_overview_skips_thresholds_and_keeps_device_numbers() {
        let mut disk = Group::new("nvme/4", "NVMe", "Storage");
        disk.add("limit", "Temperature", "Warning Temperature", 85.);
        disk.add("composite", "Temperature", "Composite Temperature", 38.);
        let mut store = Store::default();
        store.record(Frame {
            data: Data { groups: vec![disk] },
            ts: now(),
            source: String::new(),
        });
        let overview = store.overview();
        assert_eq!(overview.disks, [Some(38), None]);
        assert_eq!(overview.drive_numbers, [Some(4), None]);
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "queries optional hardware on this computer"]
    fn sample_hardware() {
        let _com = wmi::Apartment::init();
        let mut reader = Reader::default();
        for _ in 0..2 {
            let frame = reader.sample(Data::system(&Snapshot::default()));
            println!("Active sources: {}", frame.source);
            let mut ids = std::collections::HashSet::new();
            for group in frame.data.groups {
                assert!(
                    group.items.iter().all(|m| ids.insert(m.id.clone())),
                    "duplicate sensor"
                );
                println!(
                    "{}: {} readings, {} temperatures",
                    group.kind,
                    group.items.len(),
                    group
                        .items
                        .iter()
                        .filter(|m| m.kind == "Temperature")
                        .count()
                );
                assert!(group.items.iter().all(|i| i.value.is_finite()));
            }
            std::thread::sleep(Duration::from_millis(300));
        }
    }
}
