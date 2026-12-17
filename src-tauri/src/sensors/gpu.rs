//! WDDM 只读查询。每次枚举重新获取句柄，支持显卡热插拔和驱动重置。
use super::Group;
use std::{collections::HashMap, mem::size_of, time::Instant};
use windows_sys::Wdk::Graphics::Direct3D::*;

struct Adapter(D3DKMT_ADAPTERINFO);

impl Drop for Adapter {
    fn drop(&mut self) {
        unsafe {
            D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER {
                hAdapter: self.0.hAdapter,
            });
        }
    }
}
impl Adapter {
    // Bind each query type to its output structure at the call sites below.
    unsafe fn info<T: Default>(&self, kind: i32) -> Option<T> {
        let mut data = T::default();
        let mut query = D3DKMT_QUERYADAPTERINFO {
            hAdapter: self.0.hAdapter,
            Type: kind,
            pPrivateDriverData: (&raw mut data).cast(),
            PrivateDriverDataSize: size_of::<T>() as u32,
        };
        (D3DKMTQueryAdapterInfo(&mut query) == 0).then_some(data)
    }
    fn stats(&self, node: Option<u32>) -> Option<D3DKMT_QUERYSTATISTICS_RESULT> {
        let mut q = D3DKMT_QUERYSTATISTICS {
            AdapterLuid: self.0.AdapterLuid,
            ..Default::default()
        };
        if let Some(i) = node {
            q.Type = D3DKMT_QUERYSTATISTICS_NODE;
            q.Anonymous.QueryNode = D3DKMT_QUERYSTATISTICS_QUERY_NODE { NodeId: i };
        } else {
            q.Type = D3DKMT_QUERYSTATISTICS_ADAPTER;
        }
        (unsafe { D3DKMTQueryStatistics(&raw mut q) } == 0).then_some(q.QueryResult)
    }
    fn name(&self) -> String {
        let info: Option<D3DKMT_ADAPTERREGISTRYINFO> = unsafe {
            self.info(KMTQAITYPE_ADAPTERREGISTRYINFO_RENDER)
                .or_else(|| self.info(KMTQAITYPE_ADAPTERREGISTRYINFO))
        };
        let Some(info) = info else {
            return "GPU".into();
        };
        let name = &info.AdapterString;
        String::from_utf16_lossy(&name[..name.iter().position(|&c| c == 0).unwrap_or(name.len())])
    }
}

type Node = (u64, u32);
#[derive(Default)]
pub(super) struct Reader {
    ticks: HashMap<Node, (Instant, i64)>,
}

fn utilization(previous: i64, current: i64, seconds: f64) -> Option<f64> {
    // RunningTime uses 100 ns units. Never sum parallel GPU engines.
    if seconds <= 0. || current < previous || previous < 0 {
        return None;
    }
    Some(((current - previous) as f64 / (seconds * 100_000.)).clamp(0., 100.))
}

impl Reader {
    pub(super) fn sample(&mut self) -> Vec<Group> {
        let mut list = [D3DKMT_ADAPTERINFO::default(); 32];
        let mut input = D3DKMT_ENUMADAPTERS2 {
            NumAdapters: list.len() as u32,
            pAdapters: list.as_mut_ptr(),
        };
        if unsafe { D3DKMTEnumAdapters2(&mut input) } != 0 {
            self.ticks.clear();
            return vec![];
        }
        let mut samples = vec![];
        let mut next = HashMap::new();
        let mut seen = std::collections::HashSet::new();
        let mut physical = std::collections::HashSet::new();
        for entry in list.into_iter().take(input.NumAdapters as usize) {
            let adapter = Adapter(entry);
            let luid =
                ((entry.AdapterLuid.HighPart as u64) << 32) | entry.AdapterLuid.LowPart as u64;
            if !seen.insert(luid) {
                continue;
            }
            // Indirect display drivers may expose multiple LUIDs for the same
            // PCI function. Keep independent devices even if names match.
            let addr: Option<D3DKMT_ADAPTERADDRESS> = unsafe {
                adapter
                    .info(KMTQAITYPE_ADAPTERADDRESS_RENDER)
                    .or_else(|| adapter.info(KMTQAITYPE_ADAPTERADDRESS))
            };
            if let Some(a) = addr {
                let key = (a.BusNumber, a.DeviceNumber, a.FunctionNumber);
                if key != (0, 0, 0)
                    && a.BusNumber < 256
                    && a.DeviceNumber < 32
                    && a.FunctionNumber < 8
                    && !physical.insert(key)
                {
                    continue;
                }
            }
            let mut g = Group::new(&format!("gpu/{luid}"), &adapter.name(), "Gpu");
            if let Some(perf) =
                unsafe { adapter.info::<D3DKMT_ADAPTER_PERFDATA>(KMTQAITYPE_ADAPTERPERFDATA) }
            {
                if (1..1500).contains(&perf.Temperature) {
                    g.add(
                        "temperature",
                        "Temperature",
                        "GPU Adapter",
                        perf.Temperature as f64 / 10.,
                    );
                }
                if (1..=30000).contains(&perf.FanRPM) {
                    g.add("fan", "Fan", "GPU Fan", perf.FanRPM as f64);
                }
            }
            let nodes = adapter
                .stats(None)
                .map(|s| unsafe { s.AdapterInformation.NodeCount })
                .unwrap_or_default();
            let mut busiest = None::<f64>;
            for i in 0..nodes.min(128) {
                let Some(s) = adapter.stats(Some(i)) else {
                    continue;
                };
                let ticks = unsafe { s.NodeInformation.GlobalInformation.RunningTime };
                let now = Instant::now();
                let key = (luid, i);
                next.insert(key, (now, ticks));
                if let Some((at, prev)) = self.ticks.get(&key) {
                    let Some(pct) =
                        utilization(*prev, ticks, now.duration_since(*at).as_secs_f64())
                    else {
                        continue;
                    };
                    g.add(&format!("node/{i}"), "Load", &format!("GPU 引擎 {i}"), pct);
                    busiest = Some(busiest.unwrap_or(0.).max(pct));
                }
            }
            if let Some(load) = busiest {
                g.add("load", "Load", "GPU 负载", load);
            }
            if !g.items.is_empty() {
                samples.push(g);
            }
        }
        self.ticks = next;
        samples
    }
}

#[cfg(test)]
mod tests {
    use super::utilization;
    #[test]
    fn engine_ticks_respect_elapsed_time_and_counter_reset() {
        assert_eq!(utilization(100, 5_000_100, 2.), Some(25.));
        assert_eq!(utilization(100, 1, 2.), None);
        assert_eq!(utilization(100, 100, 0.), None);
    }
}
