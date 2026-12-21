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
    /// Разбирает поля 14, 15 и 22 из одного снимка Linux /proc/<pid>/stat.
    /// Имя процесса может содержать скобки и пробелы; его не анализируем.
    pub fn from_linux_stat(pid: u32, line: &[u8], observed_at: Instant) -> Option<Self> {
        let open = line.iter().position(|&b| b == b'(')?;
        let close = line.iter().rposition(|&b| b == b')')?;
        if close <= open || open == 0 || line[open - 1] != b' '
            || line.get(close + 1) != Some(&b' ')
        {
            return None;
        }
        let prefix = std::str::from_utf8(&line[..open - 1]).ok()?;
        if pid == 0 || prefix.parse::<u32>().ok()? != pid {
            return None;
        }
        let tail = std::str::from_utf8(&line[close + 2..]).ok()?;
        let mut fields = tail.split_ascii_whitespace();
        let state = fields.next()?.as_bytes();
        if state.len() != 1 || !state[0].is_ascii_alphabetic() {
            return None;
        }
        let mut utime = None::<u64>;
        let mut stime = None::<u64>;
        let mut start = None::<u64>;
        for (index, field) in fields.take(19).enumerate() {
            match index + 4 {
                14 => utime = Some(field.parse().ok()?),
                15 => stime = Some(field.parse().ok()?),
                22 => start = Some(field.parse().ok()?),
                _ => {}
            }
        }
        Some(Self {
            pid,
            start_ticks: start?,
            cpu_ticks: utime?.checked_add(stime?)?,
            observed_at,
        })
    }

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

const MAX_CPU_SNAPSHOT_ROWS: usize = 64;

/// Сопоставляет две ограниченные выборки, отбрасывая исчезнувшие,
/// повторно использованные и неоднозначные PID. Отсутствие результата
/// не означает нулевую нагрузку и не является классификацией процесса.
pub fn compare_cpu_snapshots(
    previous: &[ProcessCpuSample],
    current: &[ProcessCpuSample],
) -> Option<Vec<(u32, ProcessCpuDelta)>> {
    if previous.len() > MAX_CPU_SNAPSHOT_ROWS || current.len() > MAX_CPU_SNAPSHOT_ROWS {
        return None;
    }
    let mut deltas = Vec::with_capacity(previous.len().min(current.len()));
    for next in current {
        if current.iter().filter(|row| row.pid == next.pid).take(2).count() != 1 {
            continue;
        }
        let mut matches = previous.iter().filter(|row| row.pid == next.pid);
        let Some(old) = matches.next() else { continue };
        if matches.next().is_some() {
            continue;
        }
        if let Some(delta) = old.delta_to(*next) {
            deltas.push((next.pid, delta));
        }
    }
    Some(deltas)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_linux_stat_identity_and_cpu_despite_delimiters_in_comm() {
        let now = Instant::now();
        let data = b"42 (worker ) (odd) R 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 12345 0 0";
        let sample = ProcessCpuSample::from_linux_stat(42, data, now).unwrap();
        assert_eq!((sample.pid, sample.start_ticks, sample.cpu_ticks), (42, 12345, 23));
        assert_eq!(sample.observed_at, now);
        assert!(ProcessCpuSample::from_linux_stat(41, data, now).is_none());
    }

    #[test]
    fn rejects_truncated_and_unmeasurable_stat_samples() {
        let now = Instant::now();
        assert!(ProcessCpuSample::from_linux_stat(42, b"42 (name) S 1 2 3", now).is_none());
        let signed = b"42 (name) S 1 2 3 4 5 6 7 8 9 10 -11 12 13 14 15 16 17 18 12345";
        assert!(ProcessCpuSample::from_linux_stat(42, signed, now).is_none());
        let overflow = b"42 (name) S 1 2 3 4 5 6 7 8 9 10 18446744073709551615 1 13 14 15 16 17 18 12345";
        assert!(ProcessCpuSample::from_linux_stat(42, overflow, now).is_none());
    }

    #[test]
    fn pairs_bounded_snapshots_without_assuming_missing_pids_are_idle() {
        let t = Instant::now();
        let mk = |pid, start_ticks, cpu_ticks, observed_at| ProcessCpuSample {
            pid, start_ticks, cpu_ticks, observed_at,
        };
        let later = t + Duration::from_secs(2);
        let prev = [mk(1, 10, 5, t), mk(2, 20, 6, t), mk(3, 30, 8, t),
                    mk(4, 40, 4, t), mk(4, 41, 4, t)];
        let next = [mk(1, 10, 7, later), mk(2, 21, 100, later), mk(5, 50, 9, later),
                    mk(4, 40, 9, later)];
        assert_eq!(
            compare_cpu_snapshots(&prev, &next).unwrap(),
            vec![(1, ProcessCpuDelta { elapsed: Duration::from_secs(2), ticks: 2 })]
        );
        assert!(compare_cpu_snapshots(&prev, &[next[0], next[0]]).unwrap().is_empty());
        assert!(compare_cpu_snapshots(&[prev[0]; MAX_CPU_SNAPSHOT_ROWS + 1], &next).is_none());
    }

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
