//! `--trace` (PHASE2_DESIGN §7.3): timings, CPU and memory of one command,
//! printed on stdout as one JSON object, the last line, also when the
//! command fails (so the bench can record failures).
//!
//! Every field of §7.3 is always written, in the design's order; a field the
//! command has no number for is null (`decode` and `info` export nothing).

use std::time::Instant;

use crate::json;

/// The fields of §7.3, in order.
pub const FIELDS: [&str; 31] = [
    "cmd",
    "exit",
    "in",
    "out",
    "fmt",
    "start_ms",
    "open_ms",
    "first_band_ms",
    "load_ms",
    "wait_ms",
    "count_ms",
    "count_start_ms",
    "encode_ms",
    "resample_ms",
    "colour_ms",
    "write_ms",
    "replace_ms",
    "save_s",
    "total_ms",
    "cpu_s",
    "peak_ws_mb",
    "peak_private_mb",
    "bytes",
    "from_ram",
    "road",
    "reads",
    "pieces",
    "resampler",
    "how",
    "overlap",
    "threads",
];

#[cfg(windows)]
mod sys {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

    /// FILETIME as 100 ns units.
    fn ticks(f: FILETIME) -> u64 {
        (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64
    }

    /// (creation time, user + kernel CPU seconds) of this process.
    fn process_times() -> Option<(u64, f64)> {
        let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        // SAFETY: four FILETIMEs to write into; the pseudo-handle needs no closing.
        unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) }.ok()?;
        Some((ticks(c), (ticks(k) + ticks(u)) as f64 / 1e7))
    }

    /// Milliseconds since the process was made.
    pub fn since_start() -> Option<f64> {
        // SAFETY: a plain Win32 call returning a FILETIME.
        let now = ticks(unsafe { GetSystemTimePreciseAsFileTime() });
        process_times().map(|(created, _)| now.saturating_sub(created) as f64 / 1e4)
    }

    /// The CPU seconds it has used.
    pub fn cpu() -> Option<f64> {
        process_times().map(|(_, cpu)| cpu)
    }

    fn counters() -> Option<PROCESS_MEMORY_COUNTERS> {
        let mut m = PROCESS_MEMORY_COUNTERS { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
        // SAFETY: `m` is a PROCESS_MEMORY_COUNTERS of the size given.
        unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut m, m.cb) }.as_bool().then_some(m)
    }

    /// (PeakWorkingSetSize, PeakPagefileUsage) in bytes, as engine_bench reads them.
    pub fn peak_memory() -> (Option<u64>, Option<u64>) {
        let m = counters();
        (m.map(|m| m.PeakWorkingSetSize as u64), m.map(|m| m.PeakPagefileUsage as u64))
    }

    pub fn memory_now() -> Option<u64> {
        counters().map(|m| m.PagefileUsage as u64)
    }
}

/// Linux and macOS: the time before `main` isn't told, nor how much of the
/// memory held is our own.
#[cfg(unix)]
mod sys {
    pub fn since_start() -> Option<f64> {
        None
    }

    pub fn cpu() -> Option<f64> {
        dfv_engine::sys::cpu()
    }

    pub fn peak_memory() -> (Option<u64>, Option<u64>) {
        (dfv_engine::sys::peak(), None)
    }

    pub fn memory_now() -> Option<u64> {
        Some(dfv_engine::sys::alloc::held() as u64)
    }
}

/// The memory this process holds now, in bytes.
pub use self::sys::memory_now;

/// Milliseconds between two instants.
pub fn ms(a: Instant, b: Instant) -> f64 {
    b.saturating_duration_since(a).as_secs_f64() * 1000.0
}

/// The numbers of one command, collected as it runs.
pub struct Trace {
    /// When `main` began.
    main_at: Instant,
    /// Process creation to `main`, in ms (None when the system won't say).
    start_ms: Option<f64>,
    values: Vec<(&'static str, String)>,
}

impl Trace {
    /// Call first thing in `main`.
    pub fn begin() -> Trace {
        Trace { main_at: Instant::now(), start_ms: sys::since_start(), values: Vec::new() }
    }

    /// One that nothing is read from: for each of many pictures (`batch`).
    pub fn unread() -> Trace {
        Trace { main_at: Instant::now(), start_ms: None, values: Vec::new() }
    }

    /// Set `key` (one of FIELDS) to `value`, already written as JSON.
    pub fn set(&mut self, key: &'static str, value: String) {
        debug_assert!(FIELDS.contains(&key), "not a trace field: {key}");
        match self.values.iter_mut().find(|(k, _)| *k == key) {
            Some(slot) => slot.1 = value,
            None => self.values.push((key, value)),
        }
    }

    /// Set `key` to a number of milliseconds.
    pub fn set_ms(&mut self, key: &'static str, x: f64) {
        self.set(key, json::ms(Some(x)));
    }

    /// The line: every field of FIELDS, those not set as null. Reads the
    /// clock, CPU time and peak memory now.
    pub fn line(&self, cmd: &str, exit: i32) -> String {
        let total = self.start_ms.unwrap_or(0.0) + ms(self.main_at, Instant::now());
        let (peak_ws, peak_private) = sys::peak_memory();
        let mb = |bytes: Option<u64>| json::ms(bytes.map(|b| b as f64 / 1048576.0));
        let mut o = json::Obj::new();
        for key in FIELDS {
            let value = match key {
                "cmd" => json::str(cmd),
                "exit" => exit.to_string(),
                "start_ms" => json::ms(self.start_ms),
                "total_ms" => json::ms(Some(total)),
                "cpu_s" => json::ms(sys::cpu()),
                "peak_ws_mb" => mb(peak_ws),
                "peak_private_mb" => mb(peak_private),
                _ => self.values.iter().find(|(k, _)| *k == key).map_or_else(|| "null".into(), |(_, v)| v.clone()),
            };
            o.put(key, value);
        }
        o.line()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_field_once_in_order() {
        let mut t = Trace::begin();
        t.set("in", json::str("a.jpg"));
        t.set_ms("open_ms", 1.5);
        t.set_ms("open_ms", 2.5);
        let line = t.line("decode", 0);
        let mut at = 0;
        for key in FIELDS {
            let pat = format!("\"{key}\":");
            let found = line[at..].find(&pat).unwrap_or_else(|| panic!("{key} missing or out of order in {line}"));
            at += found + pat.len();
            assert_eq!(line.matches(&pat).count(), 1, "{key} twice");
        }
        assert!(line.starts_with("{\"cmd\":\"decode\",\"exit\":0,\"in\":\"a.jpg\",\"out\":null,"));
        assert!(line.contains("\"open_ms\":2.500,"));
        assert!(line.contains("\"wait_ms\":null,"));
    }

    #[test]
    #[cfg(windows)]
    fn process_numbers_are_there() {
        let t = Trace::begin();
        let start = t.start_ms.expect("process creation time");
        assert!((0.0..600_000.0).contains(&start), "start_ms {start}");
        let line = t.line("info", 1);
        for key in ["total_ms", "cpu_s", "peak_ws_mb", "peak_private_mb"] {
            assert!(!line.contains(&format!("\"{key}\":null")), "{key} null in {line}");
        }
    }
}
