//! Graphics load from the kernel's per-engine running times, as Task Manager counts it: the
//! busiest engine of any adapter. The performance counter library gives the same figure but holds
//! several megabytes for it.

use std::time::Instant;

use windows::Wdk::Graphics::Direct3D::{
    D3DKMT_ADAPTERINFO, D3DKMT_CLOSEADAPTER, D3DKMT_ENUMADAPTERS2,
    D3DKMT_MEMORY_SEGMENT_GROUP_LOCAL, D3DKMT_QUERYSTATISTICS, D3DKMT_QUERYSTATISTICS_0,
    D3DKMT_QUERYSTATISTICS_ADAPTER, D3DKMT_QUERYSTATISTICS_NODE,
    D3DKMT_QUERYSTATISTICS_PROCESS_NODE, D3DKMT_QUERYSTATISTICS_PROCESS_SEGMENT_GROUP,
    D3DKMT_QUERYSTATISTICS_QUERY_NODE, D3DKMTCloseAdapter, D3DKMTEnumAdapters2,
    D3DKMTQueryStatistics,
};
use windows::Win32::Foundation::{HANDLE, LUID};

/// Engines read per adapter; real ones have a few dozen at most.
const MAX_NODES: u32 = 64;

/// One engine and its running time, in 100 ns units, when last read.
struct Node {
    adapter: LUID,
    id: u32,
    ran: i64,
}

pub struct Gpu {
    nodes: Vec<Node>,
    read: Instant,
    listed: Instant,
    samples: u32,
}

fn query(adapter: LUID) -> D3DKMT_QUERYSTATISTICS {
    D3DKMT_QUERYSTATISTICS {
        AdapterLuid: adapter,
        ..Default::default()
    }
}

fn running_time(adapter: LUID, id: u32) -> Option<i64> {
    let mut statistics = query(adapter);
    statistics.Type = D3DKMT_QUERYSTATISTICS_NODE;
    statistics.Anonymous = D3DKMT_QUERYSTATISTICS_0 {
        QueryNode: D3DKMT_QUERYSTATISTICS_QUERY_NODE { NodeId: id },
    };
    // SAFETY: a filled-in query; on success the node member of the result union is written.
    unsafe {
        if D3DKMTQueryStatistics(&statistics).is_err() {
            return None;
        }
        Some(
            statistics
                .QueryResult
                .NodeInformation
                .GlobalInformation
                .RunningTime,
        )
    }
}

/// Every engine of every adapter.
fn nodes() -> Vec<Node> {
    let mut list = D3DKMT_ENUMADAPTERS2::default();
    let mut adapters = [D3DKMT_ADAPTERINFO::default(); 16];
    list.NumAdapters = adapters.len() as u32;
    list.pAdapters = adapters.as_mut_ptr();
    // SAFETY: `pAdapters` holds `NumAdapters` entries, and each opened handle is closed below.
    if unsafe { D3DKMTEnumAdapters2(&mut list) }.is_err() {
        return Vec::new();
    }
    let mut found = Vec::new();
    for info in &adapters[..(list.NumAdapters as usize).min(adapters.len())] {
        let close = D3DKMT_CLOSEADAPTER {
            hAdapter: info.hAdapter,
        };
        let mut statistics = query(info.AdapterLuid);
        statistics.Type = D3DKMT_QUERYSTATISTICS_ADAPTER;
        // SAFETY: a filled-in query; on success the adapter member of the result union is
        // written. The handle was opened by the enumeration.
        let count = unsafe {
            let count = if D3DKMTQueryStatistics(&statistics).is_ok() {
                statistics.QueryResult.AdapterInformation.NodeCount
            } else {
                0
            };
            let _ = D3DKMTCloseAdapter(&close);
            count
        };
        for id in 0..count.min(MAX_NODES) {
            if let Some(ran) = running_time(info.AdapterLuid, id) {
                found.push(Node {
                    adapter: info.AdapterLuid,
                    id,
                    ran,
                });
            }
        }
    }
    found
}

impl Gpu {
    #[must_use]
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            nodes: nodes(),
            read: now,
            listed: now,
            samples: 0,
        }
    }

    /// Load since the last call, 0 to 100.
    pub fn sample(&mut self) -> Option<f64> {
        let now = Instant::now();
        // In 100 ns units, like the running times.
        let span = (now - self.read).as_secs_f64() * 1e7;
        self.read = now;
        // Adapters come and go with docks and driver updates.
        if (now - self.listed).as_secs() >= 60 || self.nodes.is_empty() {
            self.listed = now;
            self.nodes = nodes();
            return None;
        }
        self.samples = self.samples.wrapping_add(1);
        let mut busiest: f64 = 0.0;
        for node in &mut self.nodes {
            // Half of a card's engines are never used, and each costs a call: those are
            // looked at now and then only.
            if node.ran == 0 && !self.samples.is_multiple_of(8) {
                continue;
            }
            let ran = running_time(node.adapter, node.id)?;
            // An engine seen running for the first time has no earlier reading to compare.
            if node.ran != 0 {
                busiest = busiest.max(ran.saturating_sub(node.ran) as f64 / span.max(1.0));
            }
            node.ran = ran;
        }
        Some((busiest * 100.0).clamp(0.0, 100.0))
    }
}

impl Default for Gpu {
    fn default() -> Self {
        Self::new()
    }
}

/// One engine, and how long some processes have kept it running, in 100 ns units.
struct Engine {
    adapter: LUID,
    id: u32,
    ran: Option<i64>,
}

/// Graphics load and memory of single processes, as Task Manager shows them for each.
pub struct ProcessGpu {
    engines: Vec<Engine>,
    read: Instant,
}

fn process_running_time(adapter: LUID, id: u32, process: HANDLE) -> Option<i64> {
    let mut statistics = query(adapter);
    statistics.Type = D3DKMT_QUERYSTATISTICS_PROCESS_NODE;
    statistics.hProcess = process;
    statistics.Anonymous = D3DKMT_QUERYSTATISTICS_0 {
        QueryProcessNode: D3DKMT_QUERYSTATISTICS_QUERY_NODE { NodeId: id },
    };
    // SAFETY: a filled-in query; on success the process node member of the result union is
    // written. A handle that is no process makes the call fail.
    unsafe {
        if D3DKMTQueryStatistics(&statistics).is_err() {
            return None;
        }
        Some(statistics.QueryResult.ProcessNodeInformation.RunningTime)
    }
}

/// Bytes of the adapter's own memory that the process uses.
fn process_memory(adapter: LUID, process: HANDLE) -> Option<u64> {
    let mut statistics = query(adapter);
    statistics.Type = D3DKMT_QUERYSTATISTICS_PROCESS_SEGMENT_GROUP;
    statistics.hProcess = process;
    statistics.Anonymous = D3DKMT_QUERYSTATISTICS_0 {
        QueryProcessSegmentGroup: D3DKMT_MEMORY_SEGMENT_GROUP_LOCAL,
    };
    // SAFETY: a filled-in query; on success the process segment group member of the result union
    // is written. A handle that is no process makes the call fail.
    unsafe {
        if D3DKMTQueryStatistics(&statistics).is_err() {
            return None;
        }
        Some(statistics.QueryResult.ProcessSegmentGroupInformation.Usage)
    }
}

impl ProcessGpu {
    /// Starts to count for `processes`, whose handles must allow querying them.
    #[must_use]
    pub fn new(processes: &[HANDLE]) -> Self {
        let engines = nodes()
            .into_iter()
            .map(|node| Engine {
                adapter: node.adapter,
                id: node.id,
                ran: None,
            })
            .collect();
        let mut gpu = Self {
            engines,
            read: Instant::now(),
        };
        let _ = gpu.sample(processes);
        gpu
    }

    /// Load of the engine that `processes` keep busiest since the last call, 0 to 100. `None`
    /// when there is nothing to compare with, as after one of them has ended.
    pub fn sample(&mut self, processes: &[HANDLE]) -> Option<f32> {
        let now = Instant::now();
        // In 100 ns units, like the running times.
        let span = ((now - self.read).as_secs_f64() * 1e7).max(1.0);
        self.read = now;
        let mut busiest: f64 = 0.0;
        let mut known = !self.engines.is_empty() && !processes.is_empty();
        for engine in &mut self.engines {
            let times = processes
                .iter()
                .map(|process| process_running_time(engine.adapter, engine.id, *process));
            let before = std::mem::replace(&mut engine.ran, times.sum());
            match (before, engine.ran) {
                (Some(before), Some(ran)) if ran >= before => {
                    busiest = busiest.max((ran - before) as f64 / span);
                }
                _ => known = false,
            }
        }
        known.then_some((busiest * 100.0).min(100.0) as f32)
    }

    /// Graphics memory that `processes` use now, in MiB.
    #[must_use]
    pub fn memory_mb(&self, processes: &[HANDLE]) -> Option<f32> {
        if self.engines.is_empty() || processes.is_empty() {
            return None;
        }
        let mut adapters: Vec<LUID> = self.engines.iter().map(|e| e.adapter).collect();
        // The engines of an adapter stand together.
        adapters.dedup();
        let mut bytes = 0;
        for adapter in adapters {
            for process in processes {
                bytes += process_memory(adapter, *process)?;
            }
        }
        Some(bytes as f32 / (1024.0 * 1024.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_is_read_and_nothing_is_said_of_none() {
        // SAFETY: a constant that stands for this process.
        let own = [unsafe { windows::Win32::System::Threading::GetCurrentProcess() }];
        let mut gpu = ProcessGpu::new(&own);
        std::thread::sleep(std::time::Duration::from_millis(50));
        let (load, memory) = (gpu.sample(&own), gpu.memory_mb(&own));
        println!("{} engines: {load:?} %, {memory:?} MB", gpu.engines.len());
        assert!(load.is_none_or(|l| (0.0..=100.0).contains(&l)));
        assert!(memory.is_none_or(|m| m >= 0.0));

        assert_eq!(gpu.sample(&[]), None);
        assert_eq!(gpu.memory_mb(&[]), None);
        // Nothing to compare with after a reading without processes.
        assert_eq!(gpu.sample(&own), None);
    }

    #[test]
    fn engines_are_listed_and_read() {
        let started = Instant::now();
        let mut gpu = Gpu::new();
        let listing = started.elapsed();
        std::thread::sleep(std::time::Duration::from_millis(200));
        let started = Instant::now();
        let load = gpu.sample();
        println!(
            "{} engines, listed in {listing:?}, read in {:?}: {load:?}",
            gpu.nodes.len(),
            started.elapsed()
        );
        assert!(load.is_none_or(|l| (0.0..=100.0).contains(&l)));
    }
}
