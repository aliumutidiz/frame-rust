//! Graphics load from the kernel's per-engine running times, as Task Manager counts it: the
//! busiest engine of any adapter. The performance counter library gives the same figure but holds
//! several megabytes for it.

use std::collections::HashMap;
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

/// What the cards say about one process.
#[derive(Default)]
struct Reading {
    /// How long it has kept each engine running, in 100 ns units. `None` on a card it does not
    /// use: asking about that fails.
    ran: Vec<Option<i64>>,
    /// Bytes on all the cards it uses.
    memory: Option<u64>,
}

impl Reading {
    fn is_known(&self) -> bool {
        self.memory.is_some() || self.ran.iter().any(Option::is_some)
    }
}

/// By process ID.
type Readings = HashMap<u32, Reading>;

/// What some processes do with the graphics cards together.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ProcessUse {
    /// Load of the engine they keep busiest, 0 to 100. `None` until there are two readings.
    pub load: Option<f32>,
    /// Graphics memory in MiB. `None` when none of them uses a card.
    pub memory_mb: Option<f32>,
}

/// Graphics load and memory of single processes, as Task Manager shows them for each. Like there,
/// what their helper processes do is not part of it.
pub struct ProcessGpu {
    engines: Vec<(LUID, u32)>,
    last: Readings,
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

/// Load between two readings `span` apart, in 100 ns units. Only processes that are in both count,
/// so that one that comes or goes does not bring its whole past with it.
fn load_between(before: &Readings, now: &Readings, span: f64) -> Option<f32> {
    let mut added: Option<Vec<i64>> = None;
    for (id, reading) in now {
        let Some(earlier) = before.get(id).filter(|_| reading.is_known()) else {
            continue;
        };
        let added = added.get_or_insert_with(|| vec![0; reading.ran.len()]);
        for ((sum, now), before) in added.iter_mut().zip(&reading.ran).zip(&earlier.ran) {
            if let (Some(now), Some(before)) = (now, before) {
                // A total may start over when the process lets go of a card.
                *sum += (now - before).max(0);
            }
        }
    }
    let busiest = added?.into_iter().max().unwrap_or(0);
    Some((busiest as f64 / span * 100.0).min(100.0) as f32)
}

/// MiB of all processes together.
fn memory_of(readings: &Readings) -> Option<f32> {
    let known: Vec<u64> = readings.values().filter_map(|r| r.memory).collect();
    let bytes: u64 = known.iter().sum();
    (!known.is_empty()).then_some(bytes as f32 / (1024.0 * 1024.0))
}

impl ProcessGpu {
    #[must_use]
    pub fn new() -> Self {
        Self {
            engines: nodes().iter().map(|n| (n.adapter, n.id)).collect(),
            last: Readings::new(),
            read: Instant::now(),
        }
    }

    fn reading(&self, process: HANDLE) -> Reading {
        let mut adapters: Vec<LUID> = self.engines.iter().map(|e| e.0).collect();
        // The engines of an adapter stand together.
        adapters.dedup();
        let mut reading = Reading::default();
        for adapter in adapters {
            if let Some(bytes) = process_memory(adapter, process) {
                reading.memory = Some(reading.memory.unwrap_or(0) + bytes);
            }
        }
        for (adapter, id) in &self.engines {
            let ran = process_running_time(*adapter, *id, process);
            reading.ran.push(ran);
        }
        reading
    }

    /// What `processes` use now, and how busy they were since the last call. Each is given by its
    /// ID and a handle that allows querying it.
    pub fn sample(&mut self, processes: &[(u32, HANDLE)]) -> ProcessUse {
        let now: Readings = processes
            .iter()
            .map(|(id, handle)| (*id, self.reading(*handle)))
            .collect();
        let span = (self.read.elapsed().as_secs_f64() * 1e7).max(1.0);
        self.read = Instant::now();
        let used = ProcessUse {
            load: load_between(&self.last, &now, span),
            memory_mb: memory_of(&now),
        };
        self.last = now;
        used
    }
}

impl Default for ProcessGpu {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: f64 = 1e7;

    /// Process ID, running times and memory.
    type Row<'a> = (u32, &'a [Option<i64>], Option<u64>);

    fn readings<const N: usize>(all: [Row<'_>; N]) -> Readings {
        all.into_iter()
            .map(|(id, ran, memory)| {
                let ran = ran.to_vec();
                (id, Reading { ran, memory })
            })
            .collect()
    }

    #[test]
    fn a_card_that_a_process_does_not_use_hides_nothing() {
        let before = readings([(1, &[Some(5_000_000), Some(0), None], Some(1 << 20))]);
        let now = readings([(1, &[Some(6_000_000), Some(0), None], Some(3 << 20))]);
        assert_eq!(load_between(&before, &now, SECOND), Some(10.0));
        assert_eq!(memory_of(&now), Some(3.0));
    }

    #[test]
    fn processes_add_up_on_each_engine() {
        let before = readings([
            (1, &[Some(0), Some(0)], Some(1 << 20)),
            (2, &[Some(0), Some(0)], Some(1 << 20)),
            (3, &[None, None], None),
        ]);
        let now = readings([
            (1, &[Some(1_000_000), Some(1_500_000)], Some(1 << 20)),
            (2, &[Some(1_000_000), Some(0)], Some(1 << 20)),
            (3, &[None, None], None),
        ]);
        assert_eq!(load_between(&before, &now, SECOND), Some(20.0));
        assert_eq!(memory_of(&now), Some(2.0));
    }

    #[test]
    fn a_process_that_comes_brings_no_past_with_it() {
        let old = readings([(1, &[Some(0)], Some(0))]);
        let new = readings([(2, &[Some(900_000_000)], Some(0))]);
        assert_eq!(load_between(&old, &new, SECOND), None);
        let both = readings([
            (1, &[Some(1_000_000)], Some(0)),
            (2, &[Some(900_000_000)], Some(0)),
        ]);
        assert_eq!(load_between(&old, &both, SECOND), Some(10.0));
    }

    #[test]
    fn one_that_rests_is_at_nothing_and_one_that_is_unknown_is_not() {
        let playing = readings([(1, &[Some(5_000_000)], Some(1 << 20))]);
        // A paused video gives its player back: the totals are gone or start over.
        for ran in [None, Some(0), Some(5_000_000)] {
            let resting = readings([(1, &[ran], Some(0))]);
            assert_eq!(load_between(&playing, &resting, SECOND), Some(0.0));
            assert_eq!(memory_of(&resting), Some(0.0));
        }
        let unknown = readings([(1, &[None], None)]);
        assert_eq!(load_between(&unknown, &unknown, SECOND), None);
        assert_eq!(memory_of(&unknown), None);
        assert_eq!(memory_of(&Readings::new()), None);
    }

    #[test]
    fn this_process_is_read() {
        // SAFETY: a constant that stands for this process.
        let own = unsafe { windows::Win32::System::Threading::GetCurrentProcess() };
        let own = [(std::process::id(), own)];
        let mut gpu = ProcessGpu::new();
        assert_eq!(gpu.sample(&own).load, None);
        std::thread::sleep(std::time::Duration::from_millis(50));
        let used = gpu.sample(&own);
        println!("{} engines: {used:?}", gpu.engines.len());
        assert!(used.load.is_none_or(|l| (0.0..=100.0).contains(&l)));
        assert_eq!(gpu.sample(&[]), ProcessUse::default());
        assert_eq!(gpu.sample(&own).load, None);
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
