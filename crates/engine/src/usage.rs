//! What recording costs the machine: CPU time and memory of this process, and the load it puts on
//! each GPU engine next to the load of everything else.

use std::collections::HashMap;
use std::mem::size_of;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::Performance::{
    PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE,
    PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA, PdhAddEnglishCounterW, PdhCloseQuery,
    PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW,
};
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetCurrentThread, GetProcessTimes, GetThreadTimes,
};
use windows::core::{PCWSTR, w};

use crate::{Error, Result};

pub struct UsageMonitor {
    stop: Arc<AtomicBool>,
    sampler: JoinHandle<Result<GpuSamples>>,
    started: Instant,
    cpu_at_start: Duration,
}

#[derive(Debug)]
pub struct Usage {
    pub elapsed: Duration,
    /// Share of all logical processors, in percent. The monitor's own sampling is left out.
    pub cpu_percent: f64,
    pub working_set: u64,
    pub peak_working_set: u64,
    pub private_bytes: u64,
    pub gpu: Vec<EngineLoad>,
}

/// Load of one GPU engine type (3D, VideoEncode, Copy...), in percent.
#[derive(Debug, Clone, Default)]
pub struct EngineLoad {
    pub engine: String,
    pub own_average: f64,
    pub own_peak: f64,
    /// All processes together, the game included.
    pub total_average: f64,
    pub total_peak: f64,
}

struct GpuSamples {
    engines: HashMap<String, EngineLoad>,
    samples: u32,
    sampler_cpu: Duration,
}

impl UsageMonitor {
    pub fn start() -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let pid = unsafe { GetCurrentProcessId() };
        let sampler = {
            let stop = Arc::clone(&stop);
            thread::spawn(move || sample_gpu(&stop, pid))
        };
        Ok(Self {
            stop,
            sampler,
            started: Instant::now(),
            cpu_at_start: process_cpu_time()?,
        })
    }

    pub fn finish(self) -> Result<Usage> {
        self.stop.store(true, Ordering::Relaxed);
        let gpu = self.sampler.join().expect("the GPU sampler panicked")?;
        let elapsed = self.started.elapsed();
        let cpu = process_cpu_time()?.saturating_sub(self.cpu_at_start + gpu.sampler_cpu);
        let processors = thread::available_parallelism().map_or(1, |n| n.get());

        let mut memory = PROCESS_MEMORY_COUNTERS_EX {
            cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        unsafe {
            GetProcessMemoryInfo(
                GetCurrentProcess(),
                &mut memory as *mut PROCESS_MEMORY_COUNTERS_EX as *mut PROCESS_MEMORY_COUNTERS,
                memory.cb,
            )?;
        }

        let samples = gpu.samples.max(1) as f64;
        let mut engines: Vec<EngineLoad> = gpu
            .engines
            .into_values()
            .map(|mut load| {
                load.own_average /= samples;
                load.total_average /= samples;
                load
            })
            .collect();
        engines.sort_by(|a, b| a.engine.cmp(&b.engine));

        Ok(Usage {
            elapsed,
            cpu_percent: cpu.as_secs_f64() / (elapsed.as_secs_f64() * processors as f64) * 100.0,
            working_set: memory.WorkingSetSize as u64,
            peak_working_set: memory.PeakWorkingSetSize as u64,
            private_bytes: memory.PrivateUsage as u64,
            gpu: engines,
        })
    }
}

fn sample_gpu(stop: &AtomicBool, pid: u32) -> Result<GpuSamples> {
    let mut query = PDH_HQUERY::default();
    let mut counter = PDH_HCOUNTER::default();
    unsafe {
        pdh(PdhOpenQueryW(PCWSTR::null(), 0, &mut query))?;
        // The English name works whatever the language of Windows.
        pdh(PdhAddEnglishCounterW(
            query,
            w!("\\GPU Engine(*)\\Utilization Percentage"),
            0,
            &mut counter,
        ))?;
        pdh(PdhCollectQueryData(query))?;
    }

    let own_prefix = format!("pid_{pid}_");
    let mut samples = GpuSamples {
        engines: HashMap::new(),
        samples: 0,
        sampler_cpu: Duration::ZERO,
    };
    let mut buffer = Vec::new();
    let mut result = Ok(());
    while !stop.load(Ordering::Relaxed) {
        // Check for the stop flag often, but sample once a second like Task Manager does.
        for _ in 0..10 {
            thread::sleep(Duration::from_millis(100));
            if stop.load(Ordering::Relaxed) {
                break;
            }
        }
        if let Err(e) = unsafe { pdh(PdhCollectQueryData(query)) } {
            result = Err(e);
            break;
        }
        let instances = match counter_values(counter, &mut buffer) {
            Ok(instances) => instances,
            Err(e) => {
                result = Err(e);
                break;
            }
        };

        // Instance names look like pid_1234_luid_0x0_0x1D2F_phys_0_eng_3_engtype_VideoEncode.
        // An engine is busy as long as any process uses it, so totals add processes up per engine
        // and then, like Task Manager, report the busiest engine of each type.
        let mut own: HashMap<&str, f64> = HashMap::new();
        let mut per_engine: HashMap<&str, (&str, f64)> = HashMap::new();
        for (name, value) in &instances {
            let Some((_, engine_type)) = name.rsplit_once("engtype_") else {
                continue;
            };
            let Some(engine) = name.splitn(3, '_').nth(2) else {
                continue;
            };
            if name.starts_with(&own_prefix) {
                let entry = own.entry(engine_type).or_default();
                *entry = entry.max(*value);
            }
            per_engine.entry(engine).or_insert((engine_type, 0.0)).1 += value;
        }
        let mut total: HashMap<&str, f64> = HashMap::new();
        for (engine_type, value) in per_engine.into_values() {
            let entry = total.entry(engine_type).or_default();
            *entry = entry.max(value);
        }

        samples.samples += 1;
        for (engine_type, total_value) in total {
            let own_value = own.get(engine_type).copied().unwrap_or(0.0);
            let load = samples
                .engines
                .entry(engine_type.to_string())
                .or_insert_with(|| EngineLoad {
                    engine: engine_type.to_string(),
                    ..Default::default()
                });
            load.own_average += own_value;
            load.own_peak = load.own_peak.max(own_value);
            load.total_average += total_value;
            load.total_peak = load.total_peak.max(total_value);
        }
    }
    unsafe { PdhCloseQuery(query) };
    result?;
    samples.sampler_cpu = thread_cpu_time()?;
    Ok(samples)
}

fn counter_values(counter: PDH_HCOUNTER, buffer: &mut Vec<u64>) -> Result<Vec<(String, f64)>> {
    loop {
        let mut size = (buffer.len() * size_of::<u64>()) as u32;
        let mut count = 0;
        let status = unsafe {
            PdhGetFormattedCounterArrayW(
                counter,
                PDH_FMT_DOUBLE,
                &mut size,
                &mut count,
                Some(buffer.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W),
            )
        };
        if status == PDH_MORE_DATA {
            // u64 keeps the items aligned; the instance names follow them in the same buffer.
            buffer.resize((size as usize).div_ceil(size_of::<u64>()), 0);
            continue;
        }
        pdh(status)?;
        let items = unsafe {
            std::slice::from_raw_parts(
                buffer.as_ptr() as *const PDH_FMT_COUNTERVALUE_ITEM_W,
                count as usize,
            )
        };
        return Ok(items
            .iter()
            .filter(|item| {
                item.FmtValue.CStatus == PDH_CSTATUS_VALID_DATA
                    || item.FmtValue.CStatus == PDH_CSTATUS_NEW_DATA
            })
            .map(|item| unsafe {
                (
                    item.szName.to_string().unwrap_or_default(),
                    item.FmtValue.Anonymous.doubleValue,
                )
            })
            .collect());
    }
}

fn pdh(status: u32) -> Result<()> {
    if status == 0 {
        Ok(())
    } else {
        Err(Error::Pdh(status))
    }
}

fn process_cpu_time() -> Result<Duration> {
    let mut times = [FILETIME::default(); 4];
    let [creation, exit, kernel, user] = &mut times;
    unsafe { GetProcessTimes(GetCurrentProcess(), creation, exit, kernel, user)? };
    Ok(duration(*kernel) + duration(*user))
}

fn thread_cpu_time() -> Result<Duration> {
    let mut times = [FILETIME::default(); 4];
    let [creation, exit, kernel, user] = &mut times;
    unsafe { GetThreadTimes(GetCurrentThread(), creation, exit, kernel, user)? };
    Ok(duration(*kernel) + duration(*user))
}

/// FILETIME durations count 100 ns intervals.
fn duration(time: FILETIME) -> Duration {
    Duration::from_nanos(((time.dwHighDateTime as u64) << 32 | time.dwLowDateTime as u64) * 100)
}
