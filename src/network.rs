//! Сводка локальных таблиц сокетов текущего сетевого пространства имён.
//! Только чтение procfs: без сетевых обращений, адресов в выдаче и привязки к PID.

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

const MAX_BYTES: usize = 192 * 1024;
const MAX_LINE_BYTES: usize = 512;
const MAX_ROWS: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Table {
    Tcp4,
    Tcp6,
    Udp4,
    Udp6,
}

impl Table {
    fn file(self) -> &'static str {
        match self {
            Self::Tcp4 => "tcp",
            Self::Tcp6 => "tcp6",
            Self::Udp4 => "udp",
            Self::Udp6 => "udp6",
        }
    }

    fn address_width(self) -> usize {
        match self {
            Self::Tcp4 | Self::Udp4 => 8,
            Self::Tcp6 | Self::Udp6 => 32,
        }
    }

    pub fn is_tcp(self) -> bool {
        matches!(self, Self::Tcp4 | Self::Tcp6)
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Строки с разобранными полями; для UDP только это число и покрытие.
    pub observed: usize,
    pub tcp_listening: usize,
    pub tcp_established: usize,
    pub tcp_other: usize,
    /// Пропущенные полные строки с некорректными данными.
    pub malformed: usize,
    /// Достигнут предел строк/байтов или последняя строка оборвалась.
    pub truncated: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Coverage {
    Parsed(Counts),
    Unavailable(io::ErrorKind),
    InvalidHeader,
}

pub fn snapshot() -> serde_json::Value {
    use serde_json::json;
    let mut result = json!({});
    for (table, coverage) in summary() {
        result[table.file()] = match coverage {
            Coverage::Unavailable(_) => json!({"status": "unavailable"}),
            Coverage::InvalidHeader => json!({"status": "invalid_header"}),
            Coverage::Parsed(c) => {
                let mut row = json!({
                    "status": if c.truncated || c.malformed > 0 { "partial" } else { "ok" },
                    "observed": c.observed,
                    "malformed": c.malformed,
                    "truncated": c.truncated,
                });
                if table.is_tcp() {
                    row["listening"] = json!(c.tcp_listening);
                    row["established"] = json!(c.tcp_established);
                    row["other"] = json!(c.tcp_other);
                }
                row
            }
        };
    }
    result
}

pub fn summary() -> [(Table, Coverage); 4] {
    scan(Path::new("/proc/net"))
}

fn scan(root: &Path) -> [(Table, Coverage); 4] {
    let mut buffer = Vec::with_capacity(MAX_BYTES + 1);
    [Table::Tcp4, Table::Tcp6, Table::Udp4, Table::Udp6].map(|table| {
        buffer.clear();
        let coverage = match File::open(root.join(table.file()))
            .and_then(|file| file.take((MAX_BYTES + 1) as u64).read_to_end(&mut buffer))
        {
            Ok(_) => parse(table, &buffer),
            Err(error) => Coverage::Unavailable(error.kind()),
        };
        (table, coverage)
    })
}

fn parse(table: Table, bytes: &[u8]) -> Coverage {
    let byte_cap = bytes.len() > MAX_BYTES;
    let mut lines = bytes[..bytes.len().min(MAX_BYTES)].split_inclusive(|&byte| byte == b'\n');
    let Some(header) = lines.next().and_then(line) else {
        return Coverage::InvalidHeader;
    };
    let mut fields = header.split_ascii_whitespace();
    if fields.next() != Some("sl")
        || fields.next() != Some("local_address")
        || !matches!(fields.next(), Some("rem_address" | "remote_address"))
        || fields.next() != Some("st")
    {
        return Coverage::InvalidHeader;
    }
    let mut counts = Counts {
        truncated: byte_cap,
        ..Counts::default()
    };
    for (index, bytes) in lines.enumerate() {
        if index == MAX_ROWS || !bytes.ends_with(b"\n") {
            counts.truncated = true;
            break;
        }
        let Some(state) = line(bytes).and_then(|row| row_state(table, row)) else {
            counts.malformed += 1;
            continue;
        };
        counts.observed += 1;
        if table.is_tcp() {
            match state {
                0x0a => counts.tcp_listening += 1,
                0x01 => counts.tcp_established += 1,
                _ => counts.tcp_other += 1,
            }
        }
    }
    Coverage::Parsed(counts)
}

fn line(bytes: &[u8]) -> Option<&str> {
    if bytes.len() > MAX_LINE_BYTES {
        return None;
    }
    std::str::from_utf8(bytes.strip_suffix(b"\n")?).ok()
}

fn row_state(table: Table, row: &str) -> Option<u8> {
    let mut fields = row.split_ascii_whitespace();
    let slot = fields.next()?.strip_suffix(':')?;
    if slot.is_empty() || !slot.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    for _ in 0..2 {
        let (address, port) = fields.next()?.split_once(':')?;
        if !hex(address, table.address_width()) || !hex(port, 4) {
            return None;
        }
    }
    let state = fields.next()?;
    if !hex(state, 2) {
        return None;
    }
    u8::from_str_radix(state, 16).ok()
}

fn hex(value: &str, width: usize) -> bool {
    value.len() == width && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = " sl local_address rem_address st tx_queue rx_queue\n";
    const ROW: &str = " 0: 00000000:0000 00000000:0000 0A 00000000:00000000\n";

    #[test]
    fn classifies_tcp_and_does_not_infer_udp_states() {
        let bytes = format!(
            "{HEADER}{ROW}{}{}",
            ROW.replace("0A", "01"),
            ROW.replace("0A", "06")
        );
        assert_eq!(
            parse(Table::Tcp4, bytes.as_bytes()),
            Coverage::Parsed(Counts {
                observed: 3,
                tcp_listening: 1,
                tcp_established: 1,
                tcp_other: 1,
                ..Counts::default()
            })
        );
        assert_eq!(
            parse(Table::Udp4, bytes.as_bytes()),
            Coverage::Parsed(Counts {
                observed: 3,
                ..Counts::default()
            })
        );
        let address = "00000000000000000000000000000000";
        let bytes =
            format!(" sl local_address remote_address st\n1: {address}:0000 {address}:0000 07\n");
        assert_eq!(
            parse(Table::Udp6, bytes.as_bytes()),
            Coverage::Parsed(Counts {
                observed: 1,
                ..Counts::default()
            })
        );
    }

    #[test]
    fn distinguishes_invalid_or_partial_records_from_empty_table() {
        assert_eq!(parse(Table::Tcp4, b"no header\n"), Coverage::InvalidHeader);
        assert_eq!(
            parse(Table::Tcp4, HEADER.as_bytes()),
            Coverage::Parsed(Counts::default())
        );
        let mut bytes = format!("{HEADER}{ROW}0: invalid:0000 00000000:0000 01\n").into_bytes();
        bytes.extend_from_slice(b"\xff\n");
        bytes.extend(std::iter::repeat(b'x').take(MAX_LINE_BYTES));
        bytes.extend_from_slice(b"\npartial");
        assert_eq!(
            parse(Table::Tcp4, &bytes),
            Coverage::Parsed(Counts {
                observed: 1,
                tcp_listening: 1,
                malformed: 3,
                truncated: true,
                ..Counts::default()
            })
        );
    }

    #[test]
    fn missing_tables_do_not_look_empty() {
        let missing = Path::new("/proc/self/status"); // Это файл, а не каталог таблиц.
        for (_, coverage) in scan(missing) {
            assert!(matches!(coverage, Coverage::Unavailable(_)));
        }
    }

    #[test]
    fn accepts_live_procfs_without_reporting_records() {
        for (table, coverage) in summary() {
            match coverage {
                Coverage::Parsed(counts) => {
                    assert!(counts.observed + counts.malformed <= MAX_ROWS);
                    if table.is_tcp() {
                        assert_eq!(
                            counts.observed,
                            counts.tcp_listening + counts.tcp_established + counts.tcp_other
                        );
                    }
                }
                Coverage::Unavailable(_) => {} // Пространства имён могут отключать IPv6.
                Coverage::InvalidHeader => panic!("неизвестный формат заголовка procfs"),
            }
        }
    }

    #[test]
    fn enforces_both_caps() {
        let rows = format!("{HEADER}{}", ROW.repeat(MAX_ROWS + 1));
        assert_eq!(
            parse(Table::Tcp4, rows.as_bytes()),
            Coverage::Parsed(Counts {
                observed: MAX_ROWS,
                tcp_listening: MAX_ROWS,
                truncated: true,
                ..Counts::default()
            })
        );
        let mut bytes = format!("{HEADER}{ROW}").into_bytes();
        bytes.resize(MAX_BYTES + 1, b' ');
        assert_eq!(
            parse(Table::Tcp4, &bytes),
            Coverage::Parsed(Counts {
                observed: 1,
                tcp_listening: 1,
                truncated: true,
                ..Counts::default()
            })
        );
    }
}
