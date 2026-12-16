use serde_json::{json, Value};
use std::fs;

// Отсутствие метрики не означает отсутствие давления.
fn mem_kib(input: &str, key: &str) -> Option<u64> {
    input.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        if name != key { return None; }
        let mut fields = value.split_whitespace();
        let number = fields.next()?.parse().ok()?;
        (fields.next()? == "kB").then_some(number)
    })
}
fn pressure(input: &str, kind: &str) -> Option<f64> {
    input.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        if fields.next()? != kind { return None; }
        fields.find_map(|field| field.strip_prefix("avg10=")?.parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0 && *v <= 100.0)
    })
}
fn state(available: Option<u64>, memory_psi: Option<f64>) -> &'static str {
    match available {
        Some(v) if v < 64 * 1024 => "critical",
        Some(v) if v < 128 * 1024 => "pressure",
        None => "unknown",
        _ if memory_psi.is_some_and(|v| v >= 10.0) => "pressure",
        _ if memory_psi.is_none() => "unknown",
        _ => "normal",
    }
}
pub fn snapshot() -> Value {
    let mem = fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let available = mem_kib(&mem, "MemAvailable");
    let psi = |name: &str, kind: &str| fs::read_to_string(format!("/proc/pressure/{name}")).ok().and_then(|s| pressure(&s, kind));
    let memory = psi("memory", "some");
    let own = fs::read_to_string("/proc/self/status").unwrap_or_default();
    json!({
        "memory_total_kib": mem_kib(&mem, "MemTotal"),
        "memory_available_kib": available,
        "daemon_rss_kib": mem_kib(&own, "VmRSS"),
        "psi_cpu_some_avg10": psi("cpu", "some"),
        "psi_memory_some_avg10": memory,
        "psi_io_some_avg10": psi("io", "some"),
        "pressure_state": state(available, memory),
        "governor_enforcement": false
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn memory() {
        assert_eq!(mem_kib("MemAvailable: 123 kB\n", "MemAvailable"), Some(123));
        assert_eq!(mem_kib("", "MemAvailable"), None);
    }
    #[test] fn psi() {
        assert_eq!(pressure("some avg10=12.34 avg60=0.00 total=5", "some"), Some(12.34));
        assert_eq!(pressure("some avg10=NaN", "some"), None);
    }
    #[test] fn states() {
        assert_eq!(state(Some(1024), None), "critical");
        assert_eq!(state(None, Some(0.0)), "unknown");
        assert_eq!(state(Some(200000), Some(12.0)), "pressure");
        assert_eq!(state(Some(200000), Some(0.0)), "normal");
    }
}
