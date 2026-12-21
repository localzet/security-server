//! Ограниченный снимок локальных процессов из procfs, без доступа к argv и окружению.

use lsecd::ProcessCpuSample;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;
use std::time::Instant;

const MAX_ENTRIES: usize = 4096;
const MAX_ROWS: usize = 64;
const MAX_STAT_BYTES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Process {
    pub pid: u32,
    /// Имя ядра; управляющие символы заменены перед отображением.
    pub name: String,
    /// Время запуска в тиках от загрузки; вместе с PID отличает перезапуск.
    pub start_ticks: u64,
    /// Сумма пользовательского и системного процессорного времени, не процент.
    pub cpu_ticks: u64,
    /// Резидентная память в страницах ядра, не байты.
    pub rss_pages: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// Самые крупные по RSS среди прочитанных, при равенстве — по времени CPU.
    pub rows: Vec<Process>,
    /// Достигнут предел обхода или выдачи; снимок не является полной переписью.
    pub truncated: bool,
    /// Числовые записи, которые исчезли, недоступны или не разобраны.
    pub skipped: usize,
    /// Совпадения по имени до обрезки списка RSS; это сигнал, не диагноз.
    pub miner_name_matches: usize,
}

pub fn snapshot() -> io::Result<Snapshot> {
    scan(Path::new("/proc"), MAX_ENTRIES, MAX_ROWS)
}

fn scan(root: &Path, max_entries: usize, max_rows: usize) -> io::Result<Snapshot> {
    let mut entries = fs::read_dir(root)?;
    let mut rows = Vec::new();
    let mut truncated = false;
    let mut skipped = 0;
    let mut miner_name_matches = 0;
    let mut stat = Vec::with_capacity(MAX_STAT_BYTES + 1);
    // Время начала прохода общее для строк одного снимка RSS.
    let observed_at = Instant::now();
    for _ in 0..max_entries {
        let Some(entry) = entries.next() else { break };
        let entry = entry?;
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(parse_pid) else {
            continue;
        };
        stat.clear();
        let result = File::open(entry.path().join("stat")).and_then(|file| {
            file.take((MAX_STAT_BYTES + 1) as u64)
                .read_to_end(&mut stat)
        });
        let Some(row) = result.ok().and_then(|_| parse_stat(pid, &stat, observed_at)) else {
            skipped += 1;
            continue;
        };
        if known_miner_name(&row.name) {
            miner_name_matches += 1;
        }
        // Память не зависит от числа процессов; не держим все строки до сортировки.
        let rank = |p: &Process| (p.rss_pages, p.cpu_ticks, std::cmp::Reverse(p.pid));
        let index = rows.partition_point(|current| rank(current) > rank(&row));
        if rows.len() == max_rows {
            truncated = true;
            if index == max_rows {
                continue;
            }
            rows.pop();
        }
        rows.insert(index, row);
    }
    if entries.next().transpose()?.is_some() {
        truncated = true;
    }
    Ok(Snapshot {
        rows,
        truncated,
        skipped,
        miner_name_matches,
    })
}

fn known_miner_name(name: &str) -> bool {
    name.eq_ignore_ascii_case("xmrig") || name.eq_ignore_ascii_case("xmrig-notls")
}

fn parse_pid(value: &str) -> Option<u32> {
    if value.starts_with('0') || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

fn parse_stat(expected_pid: u32, bytes: &[u8], observed_at: Instant) -> Option<Process> {
    if bytes.len() > MAX_STAT_BYTES || !bytes.ends_with(b"\n") {
        return None;
    }
    let open = bytes.iter().position(|byte| *byte == b'(')?;
    // Ядро не экранирует скобки и переводы строки внутри comm. Числовой хвост
    // скобок не содержит: закрывающая скобка находится справа, не слева.
    let close = bytes.iter().rposition(|byte| *byte == b')')?;
    let prefix = std::str::from_utf8(bytes.get(..open)?.strip_suffix(b" ")?).ok()?;
    let pid = parse_pid(prefix)?;
    if pid != expected_pid {
        return None;
    }
    let sample = ProcessCpuSample::from_linux_stat(pid, bytes, observed_at)?;
    let comm = bytes.get(open + 1..close)?;
    let name = String::from_utf8_lossy(comm)
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
                '�'
            } else {
                c
            }
        })
        .collect();
    let tail = std::str::from_utf8(bytes.get(close + 1..)?.strip_prefix(b" ")?).ok()?;
    // Хвост начинается с поля 3 (state), RSS — поле 24.
    let rss_pages = tail.split_ascii_whitespace().nth(21)?.parse::<i64>().ok()?.try_into().ok()?;
    Some(Process {
        pid,
        name,
        start_ticks: sample.start_ticks,
        cpu_ticks: sample.cpu_ticks,
        rss_pages,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_row(pid: u32, bytes: &[u8]) -> Option<Process> {
        parse_stat(pid, bytes, Instant::now())
    }

    fn sample(pid: u32, rss: i64) -> String {
        format!("{pid} (a ) b (\n\x1b) S 1 2 3 4 5 6 7 8 9 10 41 2 13 14 15 16 17 18 1234 20 {rss} 22\n")
    }

    #[test]
    fn parses_comm_and_stable_identity() {
        let row = parse_row(42, sample(42, 37).as_bytes()).unwrap();
        assert_eq!(
            (row.pid, row.cpu_ticks, row.start_ticks, row.rss_pages),
            (42, 43, 1234, 37)
        );
        assert_eq!(row.name, "a ) b (��");
    }

    #[test]
    fn rejects_partial_mismatched_and_excessive_records() {
        let sample = sample(42, 37);
        assert!(parse_row(41, sample.as_bytes()).is_none());
        assert!(parse_row(42, sample.trim_end().as_bytes()).is_none());
        assert!(parse_row(42, &[b'x'; MAX_STAT_BYTES + 1]).is_none());
        assert!(parse_row(42, b"42 (a) S 1\n").is_none());
        assert!(parse_row(
            42,
            b"42 (x) S 1 2 3 4 5 6 7 8 9 10 41 2 13 14 15 16 17 18 1234 20 -1\n"
        )
        .is_none());
    }

    #[test]
    fn bounds_scan_and_retains_largest_rows() {
        let root = std::env::temp_dir().join(format!("lsec-inventory-test-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        struct Temp(std::path::PathBuf);
        impl Drop for Temp {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let root = Temp(root);
        for (pid, rss) in [(31, 5), (32, 500), (30, 5)] {
            let dir = root.0.join(pid.to_string());
            fs::create_dir(&dir).unwrap();
            let stat = sample(pid, rss);
            let stat = if pid == 31 { stat.replace("a ) b (\n\x1b", "XMRig") } else { stat };
            fs::write(dir.join("stat"), stat).unwrap();
        }
        fs::create_dir(root.0.join("36")).unwrap(); // Процесс исчез до чтения stat.
        fs::write(root.0.join("other"), "not a process").unwrap();
        let short = scan(&root.0, 0, 2).unwrap();
        assert_eq!(
            short,
            Snapshot {
                rows: vec![],
                truncated: true,
                skipped: 0,
                miner_name_matches: 0,
            }
        );
        let capped = scan(&root.0, 8, 2).unwrap();
        assert!(capped.truncated);
        assert_eq!(capped.skipped, 1);
        assert_eq!(capped.miner_name_matches, 1);
        assert_eq!(
            capped.rows.iter().map(|row| row.pid).collect::<Vec<_>>(),
            vec![32, 30]
        );
        let all = scan(&root.0, 8, 8).unwrap();
        assert!(!all.truncated);
        assert_eq!(all.rows.len(), 3);
    }

    #[test]
    fn matches_only_explicit_miner_names() {
        assert!(known_miner_name("XMRig"));
        assert!(known_miner_name("xmrig-notls"));
        assert!(!known_miner_name("xmrig-helper"));
        assert!(!known_miner_name("worker"));
    }

    #[test]
    fn live_procfs_has_current_process() {
        let pid = std::process::id();
        let stat = fs::read(format!("/proc/{pid}/stat")).unwrap();
        assert_eq!(parse_row(pid, &stat).unwrap().pid, pid);
        assert!(snapshot().unwrap().rows.len() <= MAX_ROWS);
    }
}
