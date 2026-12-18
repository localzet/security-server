mod network;
mod observation;
mod processes;
mod resources;

use serde_json::{json, Value};
use std::{
    io::{self, Read, Write},
    os::unix::{
        fs::{MetadataExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

const LIMIT: usize = 8192;
const MAX_CONNECTIONS: usize = 4;
const REQUEST_BUDGET: Duration = Duration::from_secs(2);

fn error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

fn reply(line: &[u8], started: Instant) -> Option<Value> {
    let value: Value = match serde_json::from_slice(line) {
        Ok(value) => value,
        Err(_) => return Some(error(Value::Null, -32700, "Ошибка JSON")),
    };
    let Some(request) = value.as_object() else {
        return Some(error(Value::Null, -32600, "Некорректный запрос"));
    };
    let id = request.get("id");
    let valid_id = id.is_none_or(|value| {
        value.is_null() || value.is_string() || value.is_i64() || value.is_u64()
    });
    let method = request.get("method").and_then(Value::as_str);
    if request.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || !valid_id
        || method.is_none()
    {
        return Some(error(Value::Null, -32600, "Некорректный запрос"));
    }
    let params = request.get("params");
    if params.is_some_and(|p| !(p.is_object() || p.is_array())) {
        return Some(error(Value::Null, -32600, "Некорректный запрос"));
    }
    // Уведомления не возвращают ответ; в текущей версии нет методов с побочными эффектами.
    let id = id?.clone();
    let no_args = params.is_none_or(|p| {
        p.as_object().is_some_and(|o| o.is_empty()) || p.as_array().is_some_and(|a| a.is_empty())
    });
    let result = match method {
        Some("observation.summary") if no_args => observation::summary(),
        Some("network.summary") if no_args => network::snapshot(),
        Some("system.resources") if no_args => resources::snapshot(),
        Some("system.status") if no_args => json!({
            "version": env!("CARGO_PKG_VERSION"),
            "uptime_seconds": started.elapsed().as_secs(),
            "monitoring": "process_snapshot",
            "automatic_response": false,
        }),
        Some("process.list") if no_args => match processes::snapshot() {
            Ok(snapshot) => {
                let rows: Vec<_> = snapshot
                    .rows
                    .into_iter()
                    .map(|process| {
                        json!({
                            "pid": process.pid,
                            "name": process.name,
                            "start_ticks": process.start_ticks,
                            "cpu_ticks": process.cpu_ticks,
                            "rss_pages": process.rss_pages,
                        })
                    })
                    .collect();
                json!({
                    "rows": rows,
                    "truncated": snapshot.truncated,
                    "skipped": snapshot.skipped,
                    "miner_name_matches": snapshot.miner_name_matches,
                })
            }
            Err(_) => return Some(error(id, -32001, "Снимок процессов недоступен")),
        },
        Some(
            "system.resources"
            | "system.status"
            | "process.list"
            | "network.summary"
            | "observation.summary",
        ) => {
            return Some(error(id, -32602, "Метод не принимает параметры"));
        }
        _ => return Some(error(id, -32601, "Метод не найден")),
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

fn remaining(deadline: Instant) -> io::Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|duration| !duration.is_zero())
        .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "Истёк срок обработки IPC"))
}

fn read_frame(stream: &mut UnixStream, deadline: Instant) -> io::Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    let mut buffer = [0; 1024];
    while line.len() < LIMIT {
        // Время не продлевается при получении нового фрагмента.
        stream.set_read_timeout(Some(remaining(deadline)?))?;
        let room = buffer.len().min(LIMIT - line.len());
        let count = match stream.read(&mut buffer[..room]) {
            Ok(0) => return Ok(None),
            Ok(count) => count,
            Err(ref err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        let chunk = &buffer[..count];
        if let Some(position) = chunk.iter().position(|byte| *byte == b'\n') {
            line.extend_from_slice(&chunk[..position]);
            return Ok(Some(line));
        }
        line.extend_from_slice(chunk);
    }
    Ok(None)
}

fn serve(mut stream: UnixStream, started: Instant, deadline: Instant) -> io::Result<()> {
    let Some(line) = read_frame(&mut stream, deadline)? else {
        return Ok(());
    };
    if let Some(response) = reply(&line, started) {
        let mut frame = serde_json::to_vec(&response)?;
        frame.push(b'\n');
        let mut bytes = frame.as_slice();
        while !bytes.is_empty() {
            stream.set_write_timeout(Some(remaining(deadline)?))?;
            match stream.write(bytes) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(count) => bytes = &bytes[count..],
                Err(ref err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err),
            }
        }
    }
    Ok(())
}

fn effective_uid() -> io::Result<u32> {
    let status = std::fs::read_to_string("/proc/self/status")?;
    status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|uid| uid.parse().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Не определён UID демона"))
}

fn validate_runtime_dir(path: &Path) -> io::Result<()> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Сокет требует закрытый каталог владельца",
        )
    };
    if !path.is_absolute() || path.file_name().is_none() {
        return Err(invalid());
    }
    let meta = std::fs::symlink_metadata(path.parent().ok_or_else(invalid)?)?;
    if !meta.is_dir() || meta.uid() != effective_uid()? || (meta.mode() & 0o077) != 0 {
        return Err(invalid());
    }
    Ok(())
}

struct Permit(Arc<AtomicUsize>);

impl Permit {
    fn acquire(active: &Arc<AtomicUsize>) -> Option<Self> {
        active
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count < MAX_CONNECTIONS).then_some(count + 1)
            })
            .ok()
            .map(|_| Self(Arc::clone(active)))
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

fn main() -> io::Result<()> {
    // systemd создаёт закрытый RuntimeDirectory; чужие и старые пути здесь не удаляются.
    let path = std::env::args_os()
        .nth(1)
        .unwrap_or_else(|| "/run/lsec/lsecd.sock".into());
    let path = Path::new(&path);
    validate_runtime_dir(path)?;
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    let started = Instant::now();
    observation::start();
    let active = Arc::new(AtomicUsize::new(0));
    for incoming in listener.incoming() {
        match incoming {
            Ok(stream) => {
                let Some(slot) = Permit::acquire(&active) else {
                    continue;
                };
                let deadline = Instant::now() + REQUEST_BUDGET;
                if let Err(err) = thread::Builder::new()
                    .name("lsec-ipc".into())
                    .spawn(move || {
                        let _slot = slot;
                        if let Err(err) = serve(stream, started, deadline) {
                            if !matches!(
                                err.kind(),
                                io::ErrorKind::TimedOut
                                    | io::ErrorKind::WouldBlock
                                    | io::ErrorKind::ConnectionReset
                                    | io::ErrorKind::BrokenPipe
                            ) {
                                eprintln!("IPC: {err}");
                            }
                        }
                    })
                {
                    eprintln!("IPC worker: {err}");
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => {
                eprintln!("accept: {err}");
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_remains_compatible() {
        let reply = reply(
            br#"{"jsonrpc":"2.0","id":1,"method":"system.status"}"#,
            Instant::now(),
        )
        .unwrap();
        assert_eq!(reply["id"], 1);
        assert!(reply["result"]["uptime_seconds"].is_u64());
    }

    #[test]
    fn denies_unimplemented_actions_and_invalid_envelopes() {
        let now = Instant::now();
        for (request, code) in [
            (
                r#"{"jsonrpc":"2.0","id":1,"method":"response.execute"}"#,
                -32601,
            ),
            (
                r#"{"jsonrpc":"2.0","id":1,"method":"system.status","params":{"extra":1}}"#,
                -32602,
            ),
            (
                r#"{"jsonrpc":"2.0","id":{},"method":"system.status"}"#,
                -32600,
            ),
            (
                r#"{"jsonrpc":"2.0","id":1,"method":"system.status","params":true}"#,
                -32600,
            ),
            (r#"[{}]"#, -32600),
            (r#"{"#, -32700),
        ] {
            assert_eq!(
                reply(request.as_bytes(), now).unwrap()["error"]["code"],
                code
            );
        }
        assert!(reply(br#"{"jsonrpc":"2.0","method":"system.status"}"#, now).is_none());
    }

    #[test]
    fn accepts_one_bounded_frame_and_rejects_unterminated_frame() {
        let (mut client, mut server) = UnixStream::pair().unwrap();
        client.write_all(b"first\nsecond\n").unwrap();
        assert_eq!(
            read_frame(&mut server, Instant::now() + REQUEST_BUDGET)
                .unwrap()
                .unwrap(),
            b"first"
        );
        let (mut client, mut server) = UnixStream::pair().unwrap();
        client.write_all(&vec![b'a'; LIMIT]).unwrap();
        assert!(read_frame(&mut server, Instant::now() + REQUEST_BUDGET)
            .unwrap()
            .is_none());
    }

    #[test]
    fn expired_budget_is_not_reset_by_queued_data() {
        let (mut client, mut server) = UnixStream::pair().unwrap();
        client.write_all(b"{}\n").unwrap();
        let expired = Instant::now() - Duration::from_secs(1);
        assert_eq!(
            read_frame(&mut server, expired).unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
    }

    #[test]
    fn connection_limit_releases_slot_on_drop() {
        let active = Arc::new(AtomicUsize::new(0));
        let mut slots: Vec<_> = (0..MAX_CONNECTIONS)
            .map(|_| Permit::acquire(&active).unwrap())
            .collect();
        assert!(Permit::acquire(&active).is_none());
        slots.pop();
        assert!(Permit::acquire(&active).is_some());
        drop(slots);
        assert_eq!(active.load(Ordering::Acquire), 0);
    }

    #[test]
    fn private_runtime_dir_rejects_shared_and_symlink_paths_without_modifying_them() {
        use std::{fs, os::unix::fs::symlink};
        let base = std::env::temp_dir().join(format!(
            "lsec-socket-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&base).unwrap();
        fs::set_permissions(&base, fs::Permissions::from_mode(0o700)).unwrap();
        let private = base.join("private");
        fs::create_dir(&private).unwrap();
        fs::set_permissions(&private, fs::Permissions::from_mode(0o700)).unwrap();
        let alias = base.join("alias");
        symlink(&private, &alias).unwrap();
        assert!(validate_runtime_dir(&private.join("test.sock")).is_ok());
        assert!(validate_runtime_dir(&alias.join("test.sock")).is_err());
        fs::set_permissions(&private, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(validate_runtime_dir(&private.join("test.sock")).is_err());
        assert!(fs::symlink_metadata(alias)
            .unwrap()
            .file_type()
            .is_symlink());
        fs::remove_dir_all(base).unwrap();
    }
}
