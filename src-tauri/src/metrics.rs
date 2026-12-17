use serde::Serialize;
#[cfg(not(windows))]
use sysinfo::Networks;
use sysinfo::{Components, Disks, ProcessRefreshKind, ProcessesToUpdate, System};

#[cfg(windows)]
mod traffic;

#[derive(Clone, Serialize)]
pub struct DiskInfo {
    pub mount: String,
    pub total: u64,
    pub avail: u64,
}

#[derive(Clone, Serialize)]
pub struct ProcInfo {
    pub pid: u32,
    pub name: String,
    pub cpu: f32,
    pub mem: u64,
}

#[derive(Clone, Serialize)]
pub struct TempInfo {
    pub label: String,
    pub celsius: f32,
}

#[derive(Clone, Default, Serialize)]
pub struct Snapshot {
    pub cpu: f32,
    pub cores: Vec<f32>,
    /// 每逻辑核实时频率（MHz）；平台不支持则为空
    pub core_mhz: Vec<u32>,
    pub mem_used: u64,
    pub mem_total: u64,
    pub swap_used: u64,
    pub swap_total: u64,
    /// 字节/秒
    pub rx: f64,
    pub tx: f64,
    pub rx_total: u64,
    pub tx_total: u64,
    #[cfg(windows)]
    pub net_source: String,
    pub disks: Vec<DiskInfo>,
    pub procs_cpu: Vec<ProcInfo>,
    pub procs_mem: Vec<ProcInfo>,
    pub temps: Vec<TempInfo>,
    /// 开机至今秒数
    pub uptime: u64,
}

pub struct Sampler {
    sys: System,
    tasks: Option<System>,
    #[cfg(windows)]
    counters: traffic::Counters,
    #[cfg(not(windows))]
    nets: Networks,
    disks: Disks,
    comps: Components,
    #[cfg(windows)]
    clocks: Option<crate::clocks::CoreClocks>,
    tick: u64,
    #[cfg(not(windows))]
    last: std::time::Instant,
}

impl Sampler {
    pub fn new() -> Self {
        let mut sys = System::new();
        sys.refresh_cpu_usage();
        #[cfg(windows)]
        let clocks = crate::clocks::CoreClocks::new(sys.cpus().len());
        Self {
            sys,
            tasks: None,
            #[cfg(windows)]
            counters: traffic::Counters::new(),
            #[cfg(not(windows))]
            nets: Networks::new_with_refreshed_list(),
            disks: Disks::new(),
            comps: Components::new(),
            #[cfg(windows)]
            clocks,
            tick: 0,
            #[cfg(not(windows))]
            last: std::time::Instant::now(),
        }
    }

    pub fn sample(&mut self, detailed: bool) -> Snapshot {
        self.tick += 1;

        self.sys.refresh_cpu_usage();
        self.sys.refresh_memory();
        #[cfg(windows)]
        let (rx, tx, rx_total, tx_total) = self.counters.read();
        // 只在面板可见时保留进程表，避免托盘和胶囊模式遍历所有进程。
        let entering = detailed && self.tasks.is_none();
        if !detailed {
            self.tasks = None;
        } else if entering || self.tick.is_multiple_of(3) {
            self.tasks
                .get_or_insert_with(System::new)
                .refresh_processes_specifics(
                    ProcessesToUpdate::All,
                    true,
                    ProcessRefreshKind::nothing().with_cpu().with_memory(),
                );
        }
        if detailed && (entering || self.tick.is_multiple_of(5)) {
            self.disks.refresh(true);
            self.comps.refresh(true);
        }

        #[cfg(not(windows))]
        let (rx, tx, rx_total, tx_total) = {
            let dt = self.last.elapsed().as_secs_f64().max(0.05);
            self.last = std::time::Instant::now();
            self.nets.refresh(true);
            let mut rx = 0f64;
            let mut tx = 0f64;
            let mut rx_total = 0u64;
            let mut tx_total = 0u64;
            for (_name, data) in &self.nets {
                rx += data.received() as f64 / dt;
                tx += data.transmitted() as f64 / dt;
                rx_total += data.total_received();
                tx_total += data.total_transmitted();
            }
            (rx, tx, rx_total, tx_total)
        };

        // PDH 启动失败（服务未就绪等）则每分钟重试创建
        #[cfg(windows)]
        if self.clocks.is_none() && self.tick.is_multiple_of(60) {
            let ncpu = self.sys.cpus().len();
            self.clocks = crate::clocks::CoreClocks::new(ncpu);
        }

        let disks: Vec<DiskInfo> = self
            .disks
            .list()
            .iter()
            .map(|d| DiskInfo {
                mount: d.mount_point().to_string_lossy().to_string(),
                total: d.total_space(),
                avail: d.available_space(),
            })
            .filter(|d| d.total > 512 * 1024 * 1024)
            .collect();

        // sysinfo 以一个逻辑核为 100%。进程表和总览均以整机为 100%。
        let logical_cpus = self.sys.cpus().len().max(1) as f32;
        let mut procs: Vec<ProcInfo> = self
            .tasks
            .iter()
            .flat_map(|sys| sys.processes().values())
            .filter(|p| p.pid().as_u32() != 0)
            .map(|p| ProcInfo {
                pid: p.pid().as_u32(),
                name: p.name().to_string_lossy().to_string(),
                cpu: (p.cpu_usage() / logical_cpus).clamp(0.0, 100.0),
                mem: p.memory(),
            })
            .collect();
        procs.sort_by(|a, b| {
            b.cpu
                .partial_cmp(&a.cpu)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let procs_cpu: Vec<ProcInfo> = procs.iter().take(10).cloned().collect();
        procs.sort_by_key(|p| std::cmp::Reverse(p.mem));
        let procs_mem: Vec<ProcInfo> = procs.iter().take(10).cloned().collect();

        let components = if detailed { self.comps.list() } else { &[] };
        let temps: Vec<TempInfo> = components
            .iter()
            .filter_map(|c| {
                let t = c.temperature()?;
                (t > 0.0 && t < 150.0).then(|| TempInfo {
                    label: c.label().to_string(),
                    celsius: t,
                })
            })
            .collect();

        Snapshot {
            cpu: self.sys.global_cpu_usage(),
            cores: self.sys.cpus().iter().map(|c| c.cpu_usage()).collect(),
            #[cfg(not(windows))]
            core_mhz: crate::clocks::core_mhz(self.sys.cpus().len()),
            #[cfg(windows)]
            core_mhz: match self.clocks.as_mut() {
                Some(c) => c.read(self.sys.cpus().len()),
                None => crate::clocks::core_mhz(self.sys.cpus().len()),
            },
            mem_used: self.sys.used_memory(),
            mem_total: self.sys.total_memory(),
            swap_used: self.sys.used_swap(),
            swap_total: self.sys.total_swap(),
            rx,
            tx,
            rx_total,
            tx_total,
            #[cfg(windows)]
            net_source: self.counters.source.clone(),
            disks,
            procs_cpu,
            procs_mem,
            temps,
            uptime: System::uptime(),
        }
    }
}

/// `catmon --selftest`：采样三次输出 JSON 后退出，用于验证指标链路
pub fn selftest() {
    let mut s = Sampler::new();
    for _ in 0..3 {
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let snap = s.sample(true);
        println!("{}", serde_json::to_string_pretty(&snap).unwrap());
    }
}
