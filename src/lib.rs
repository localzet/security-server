//! Чистые расчёты для пассивных наблюдений. Библиотека не читает procfs.

use std::{num::NonZeroU32, time::{Duration, Instant}};

/// Одна запись счётчика процесса. Время наблюдения должно быть монотонным
/// и относиться к тому же источнику снимков и загрузке ядра.
#[derive(Clone, Copy, Debug)]
pub struct ProcessCpuSample {
    pub pid: u32,
    pub start_ticks: u64,
    pub cpu_ticks: u64,
    pub observed_at: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessCpuDelta {
    pub elapsed: Duration,
    pub ticks: u64,
}

impl ProcessCpuSample {
    /// Не сравнивает разные процессы и не трактует отброшенные значения как ноль.
    pub fn delta_to(self, next: Self) -> Option<ProcessCpuDelta> {
        if self.pid != next.pid || self.start_ticks != next.start_ticks {
            return None;
        }
        let elapsed = next.observed_at.checked_duration_since(self.observed_at)?;
        if elapsed.is_zero() {
            return None;
        }
        Some(ProcessCpuDelta {
            elapsed,
            ticks: next.cpu_ticks.checked_sub(self.cpu_ticks)?,
        })
    }
}

impl ProcessCpuDelta {
    /// Процент одного логического CPU, не всего сервера. Для нескольких
    /// потоков результат выше 100 допустим. Передайте частоту USER_HZ,
    /// а не частоту аппаратного таймера. Это измерение, не диагноз.
    pub fn percent_of_one_core(self, ticks_per_second: NonZeroU32) -> Option<f64> {
        if self.elapsed.is_zero() {
            return None;
        }
        Some((self.ticks as f64 / f64::from(ticks_per_second.get()))
            / self.elapsed.as_secs_f64() * 100.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_cpu_counters_over_monotonic_time() {
        let a = ProcessCpuSample {
            pid: 7, start_ticks: 100, cpu_ticks: 1_000, observed_at: Instant::now(),
        };
        let b = ProcessCpuSample {
            cpu_ticks: 1_300,
            observed_at: a.observed_at + Duration::from_secs(2),
            ..a
        };
        let hz = NonZeroU32::new(100).unwrap();
        let delta = a.delta_to(b).unwrap();
        assert_eq!(delta.ticks, 300);
        assert_eq!(delta.percent_of_one_core(hz), Some(150.0));
        assert_eq!(
            a.delta_to(ProcessCpuSample { cpu_ticks: a.cpu_ticks, ..b })
                .unwrap().percent_of_one_core(hz),
            Some(0.0),
        );
    }

    #[test]
    fn discards_pid_reuse_backwards_time_and_reset_counters() {
        let a = ProcessCpuSample {
            pid: 42, start_ticks: 1_000, cpu_ticks: 9, observed_at: Instant::now(),
        };
        let b = ProcessCpuSample {
            observed_at: a.observed_at + Duration::from_secs(1), ..a
        };
        assert_eq!(a.delta_to(a), None);
        assert_eq!(b.delta_to(a), None);
        assert_eq!(a.delta_to(ProcessCpuSample { pid: 43, ..b }), None);
        assert_eq!(a.delta_to(ProcessCpuSample { start_ticks: 1_001, ..b }), None);
        assert_eq!(a.delta_to(ProcessCpuSample { cpu_ticks: 8, ..b }), None);
    }
}
