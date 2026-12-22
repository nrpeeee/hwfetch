use super::*;
use windows::Win32::System::Performance::{
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhEnumObjectItemsW,
    PdhGetFormattedCounterArrayW, PdhGetFormattedCounterValue, PdhOpenQueryW, PDH_FMT_COUNTERVALUE,
    PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PERF_DETAIL_WIZARD,
};

const PDH_CSTATUS_VALID_DATA: u32 = 0x0000_0000;
const PDH_CSTATUS_NEW_DATA: u32 = 0x0000_0001;

pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub(crate) struct PdhPoller {
    query: PDH_HQUERY,
    freq_counter: PDH_HCOUNTER,
    perf_counter: PDH_HCOUNTER,
    disk_read_counter: Option<PDH_HCOUNTER>,
    disk_write_counter: Option<PDH_HCOUNTER>,
    cpu_util_counter: Option<PDH_HCOUNTER>,
    cpu_time_counter: Option<PDH_HCOUNTER>,
    procs_counter: Option<PDH_HCOUNTER>,
    net_rx_counter: Option<PDH_HCOUNTER>,
    net_tx_counter: Option<PDH_HCOUNTER>,
    rapl_counter: Option<PDH_HCOUNTER>,
    /// `\GPU Engine(*)\Utilization Percentage` (any WDDM 2.0+ GPU: AMD, Intel, NVIDIA).
    gpu_engine_counter: Option<PDH_HCOUNTER>,
    /// `\GPU Adapter Memory(*)\Dedicated Usage` (bytes of VRAM in use per adapter).
    gpu_mem_counter: Option<PDH_HCOUNTER>,
    /// `Processor Information` instances with their logical-processor id (`group * 64 + number`).
    instances: Vec<(usize, String)>,
}

#[derive(Default)]
pub(crate) struct PdhSample {
    /// Busiest-adapter GPU load in percent (only filled when GPU sampling was requested).
    pub(crate) gpu_load: Option<f64>,
    pub(crate) gpu_vram_mb: Option<f64>,
    pub(crate) cpu_power_w: Option<f64>,
    pub(crate) cores: Vec<CoreReading>,
    pub(crate) read_mbs: f64,
    pub(crate) write_mbs: f64,
    pub(crate) cpu_load: Option<f64>,
    pub(crate) processes: Option<u32>,
    pub(crate) net_rx_bps: f64,
    pub(crate) net_tx_bps: f64,
}

pub(crate) fn pdh_add(query: PDH_HQUERY, path: &str) -> Option<PDH_HCOUNTER> {
    let w = wide(path);
    let mut c = PDH_HCOUNTER::default();
    unsafe {
        (PdhAddEnglishCounterW(query, PCWSTR(w.as_ptr()), 0, &mut c) == 0).then_some(c)
    }
}

pub(crate) fn net_sum(map: &HashMap<String, f64>) -> f64 {
    map.iter()
        .filter(|(k, _)| {
            let k = k.to_lowercase();
            !["hyper-v virtual", "isatap", "teredo", "loopback", "wan miniport", "6to4"]
                .iter()
                .any(|w| k.contains(w))
        })
        .map(|(_, &v)| if v.is_finite() { v.max(0.0) } else { 0.0 })
        .sum()
}

/// Windows processor groups hold at most 64 logical processors.
pub(crate) const LOGICAL_PROCESSORS_PER_GROUP: usize = 64;

impl PdhPoller {
    pub(crate) fn new() -> Option<Self> {
        unsafe {
            let mut query = PDH_HQUERY::default();
            if PdhOpenQueryW(None, 0, &mut query) != 0 {
                return None;
            }
            let obj = wide("Processor Information");
            let mut counter_len: u32 = 0;
            let mut inst_len: u32 = 0;
            let _ = PdhEnumObjectItemsW(
                None,
                None,
                PCWSTR(obj.as_ptr()),
                None,
                &mut counter_len,
                None,
                &mut inst_len,
                PERF_DETAIL_WIZARD,
                0,
            );
            let mut instances: Vec<((u32, u32), String)> = Vec::new();
            if inst_len > 0 {
                let mut counter_buf = vec![0u16; counter_len.max(1) as usize];
                let mut inst_buf = vec![0u16; inst_len as usize];
                if PdhEnumObjectItemsW(
                    None,
                    None,
                    PCWSTR(obj.as_ptr()),
                    Some(PWSTR(counter_buf.as_mut_ptr())),
                    &mut counter_len,
                    Some(PWSTR(inst_buf.as_mut_ptr())),
                    &mut inst_len,
                    PERF_DETAIL_WIZARD,
                    0,
                ) == 0
                {
                    for chunk in inst_buf.split(|&c| c == 0) {
                        if chunk.is_empty() {
                            continue;
                        }
                        let name = String::from_utf16_lossy(chunk);
                        let mut parts = name.split(',');
                        if let (Some(a), Some(b), None) = (parts.next(), parts.next(), parts.next())
                            && let (Ok(a), Ok(b)) = (a.parse::<u32>(), b.parse::<u32>())
                        {
                            instances.push(((a, b), name));
                        }
                    }
                }
            }
            instances.sort_by_key(|(k, _)| *k);
            let instances: Vec<(usize, String)> = instances
                .into_iter()
                .map(|((group, number), name)| {
                    (group as usize * LOGICAL_PROCESSORS_PER_GROUP + number as usize, name)
                })
                .collect();
            let freq_path = wide(r"\Processor Information(*)\Processor Frequency");
            let perf_path = wide(r"\Processor Information(*)\% Processor Performance");
            let mut freq_counter = PDH_HCOUNTER::default();
            let mut perf_counter = PDH_HCOUNTER::default();
            // The per-core clocks are what this poller is for: without them it is not worth keeping.
            if PdhAddEnglishCounterW(query, PCWSTR(freq_path.as_ptr()), 0, &mut freq_counter) != 0
                || PdhAddEnglishCounterW(query, PCWSTR(perf_path.as_ptr()), 0, &mut perf_counter) != 0
            {
                let _ = PdhCloseQuery(query);
                return None;
            }
            let disk_read_counter = pdh_add(query, r"\PhysicalDisk(_Total)\Disk Read Bytes/sec");
            let disk_write_counter = pdh_add(query, r"\PhysicalDisk(_Total)\Disk Write Bytes/sec");
            let cpu_util_counter = pdh_add(query, r"\Processor Information(_Total)\% Processor Utility");
            let cpu_time_counter = pdh_add(query, r"\Processor Information(_Total)\% Processor Time");
            let procs_counter = pdh_add(query, r"\System\Processes");
            let net_rx_counter = pdh_add(query, r"\Network Interface(*)\Bytes Received/sec");
            let net_tx_counter = pdh_add(query, r"\Network Interface(*)\Bytes Sent/sec");
            let rapl_counter = pdh_add(query, r"\Energy Meter(RAPL_Package0_PKG)\Power");
            let gpu_engine_counter = pdh_add(query, r"\GPU Engine(*)\Utilization Percentage");
            let gpu_mem_counter = pdh_add(query, r"\GPU Adapter Memory(*)\Dedicated Usage");
            let _ = PdhCollectQueryData(query);
            thread::sleep(Duration::from_millis(120));
            let _ = PdhCollectQueryData(query);
            Some(Self {
                query,
                freq_counter,
                perf_counter,
                disk_read_counter,
                disk_write_counter,
                cpu_util_counter,
                cpu_time_counter,
                procs_counter,
                net_rx_counter,
                net_tx_counter,
                rapl_counter,
                gpu_engine_counter,
                gpu_mem_counter,
                instances,
            })
        }
    }
    /// `None` when the counter errored or holds no valid data, so a failure is not read as 0.
    pub(crate) fn read_scalar(counter: PDH_HCOUNTER) -> Option<f64> {
        unsafe {
            let mut val = PDH_FMT_COUNTERVALUE::default();
            if PdhGetFormattedCounterValue(counter, PDH_FMT_DOUBLE, None, &mut val) == 0
                && matches!(val.CStatus, PDH_CSTATUS_VALID_DATA | PDH_CSTATUS_NEW_DATA)
                && val.Anonymous.doubleValue.is_finite()
            {
                return Some(val.Anonymous.doubleValue);
            }
        }
        None
    }
    pub(crate) fn read_array(counter: PDH_HCOUNTER) -> HashMap<String, f64> {
        let mut map = HashMap::new();
        unsafe {
            let mut buf_size: u32 = 0;
            let mut item_count: u32 = 0;
            let _ = PdhGetFormattedCounterArrayW(
                counter,
                PDH_FMT_DOUBLE,
                &mut buf_size,
                &mut item_count,
                None,
            );
            if buf_size == 0 || item_count == 0 {
                return map;
            }
            // Pad slightly so dynamic instances (e.g. GPU Engine) created between the size query
            // and the read do not trigger PDH_MORE_DATA and drop the entire sample.
            let alloc_bytes = (buf_size as usize).saturating_add(4096);
            let mut buf = vec![0u64; alloc_bytes.div_ceil(8)];
            let mut actual_bytes = (buf.len() * 8) as u32;
            if PdhGetFormattedCounterArrayW(
                counter,
                PDH_FMT_DOUBLE,
                &mut actual_bytes,
                &mut item_count,
                Some(buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W),
            ) == 0
            {
                let buf_bytes = (buf.len() * 8).min(actual_bytes as usize);
                if (item_count as usize)
                    .saturating_mul(std::mem::size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>())
                    > buf_bytes
                {
                    return map;
                }
                let buf_start = buf.as_ptr() as usize;
                let buf_end = buf_start + buf_bytes;
                let items = std::slice::from_raw_parts(
                    buf.as_ptr() as *const PDH_FMT_COUNTERVALUE_ITEM_W,
                    item_count as usize,
                );
                for item in items {
                    if item.szName.is_null()
                        || !matches!(
                            item.FmtValue.CStatus,
                            PDH_CSTATUS_VALID_DATA | PDH_CSTATUS_NEW_DATA
                        )
                        || !item.FmtValue.Anonymous.doubleValue.is_finite()
                    {
                        continue;
                    }
                    let name_start = item.szName.0 as usize;
                    if name_start < buf_start || name_start >= buf_end || !name_start.is_multiple_of(2) {
                        continue;
                    }
                    // Bound the NUL scan to the remaining bytes of the buffer.
                    let max_units = (buf_end - name_start) / 2;
                    let mut len = 0usize;
                    while len < max_units && *item.szName.0.add(len) != 0 {
                        len += 1;
                    }
                    if len == max_units {
                        continue; // unterminated name
                    }
                    let name =
                        String::from_utf16_lossy(std::slice::from_raw_parts(item.szName.0, len));
                    map.insert(name, item.FmtValue.Anonymous.doubleValue);
                }
            }
        }
        map
    }
    /// Live GPU load / VRAM from the Windows GPU counters (vendor neutral).
    pub(crate) fn sample_gpu(&self) -> (Option<f64>, Option<f64>) {
        let read = |c: Option<PDH_HCOUNTER>| c.map(Self::read_array).unwrap_or_default();
        let (engines, memory) = (read(self.gpu_engine_counter), read(self.gpu_mem_counter));
        match aggregate_gpu(&engines, &memory) {
            Some((load, vram_mb)) => (Some(load), (vram_mb > 0.0).then_some(vram_mb)),
            None => (None, None),
        }
    }
    pub(crate) fn sample(&mut self, topo: &[CoreTopo], has_hybrid: bool, want_gpu: bool) -> PdhSample {
        unsafe {
            let _ = PdhCollectQueryData(self.query);
        }
        let freqs = Self::read_array(self.freq_counter);
        let perfs = Self::read_array(self.perf_counter);
        let read_mbs = self.disk_read_counter.and_then(Self::read_scalar).unwrap_or(0.0) / 1_048_576.0;
        let write_mbs = self.disk_write_counter.and_then(Self::read_scalar).unwrap_or(0.0) / 1_048_576.0;
        let cpu_load = self
            .cpu_util_counter
            .and_then(Self::read_scalar)
            .or_else(|| self.cpu_time_counter.and_then(Self::read_scalar))
            .map(|v| v.clamp(0.0, 100.0));
        let processes = self
            .procs_counter
            .and_then(Self::read_scalar)
            .filter(|v| *v >= 0.0)
            .map(|v| v.round() as u32);
        // "Energy Meter" reports package power in milliwatts on supported Intel/AMD systems
        let cpu_power_w = self
            .rapl_counter
            .and_then(Self::read_scalar)
            .filter(|mw| *mw > 0.0)
            .map(|mw| mw / 1000.0);
        let (gpu_load, gpu_vram_mb) = if want_gpu { self.sample_gpu() } else { (None, None) };
        let net_rx_bps = self.net_rx_counter.map(|c| net_sum(&Self::read_array(c))).unwrap_or(0.0);
        let net_tx_bps = self.net_tx_counter.map(|c| net_sum(&Self::read_array(c))).unwrap_or(0.0);
        let thread_mhz: Vec<(usize, f32)> = self
            .instances
            .iter()
            .map(|(id, inst)| {
                let base = freqs.get(inst).copied().unwrap_or(0.0);
                let pct = perfs.get(inst).copied().unwrap_or(100.0);
                (*id, (base * pct / 100.0) as f32)
            })
            .collect();
        // Looked up by processor id, not by position: ids skip ahead when a group is not full.
        let mhz_by_id: HashMap<usize, f32> = thread_mhz.iter().copied().collect();
        let cores = if !topo.is_empty() && !thread_mhz.is_empty() {
            let mut p_idx = 0usize;
            let mut e_idx = 0usize;
            let mut c_idx = 0usize;
            topo.iter()
                .map(|c| {
                    let max_mhz = c
                        .threads
                        .iter()
                        .filter_map(|t| mhz_by_id.get(t).copied())
                        .fold(0.0_f32, f32::max);
                    let label = if has_hybrid {
                        if c.is_p_core {
                            let s = format!("P{p_idx}");
                            p_idx += 1;
                            s
                        } else {
                            let s = format!("E{e_idx}");
                            e_idx += 1;
                            s
                        }
                    } else {
                        let s = format!("C{c_idx}");
                        c_idx += 1;
                        s
                    };
                    CoreReading {
                        label,
                        is_p_core: c.is_p_core,
                        ghz: max_mhz / 1000.0,
                    }
                })
                .collect()
        } else {
            thread_mhz
                .into_iter()
                .enumerate()
                .map(|(i, (_, mhz))| CoreReading {
                    label: format!("T{i}"),
                    is_p_core: true,
                    ghz: mhz / 1000.0,
                })
                .collect()
        };
        PdhSample {
            gpu_load,
            gpu_vram_mb,
            cpu_power_w,
            cores,
            read_mbs: read_mbs.max(0.0),
            write_mbs: write_mbs.max(0.0),
            cpu_load,
            processes,
            net_rx_bps,
            net_tx_bps,
        }
    }
}

impl Drop for PdhPoller {
    fn drop(&mut self) {
        unsafe {
            let _ = PdhCloseQuery(self.query);
        }
    }
}
