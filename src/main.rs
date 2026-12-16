mod resources;
use std::{io::{self, BufRead, BufReader, Write}, os::unix::{net::{UnixListener, UnixStream}, fs::PermissionsExt}, path::Path, time::{Duration, Instant}};
use serde_json::{json, Value};

const LIMIT: usize = 8192;
fn reply(line: &[u8], started: Instant) -> Value {
    let v: Value = match serde_json::from_slice(line) {
        Ok(v) => v,
        Err(_) => return json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Ошибка JSON"}}),
    };
    let id = v.get("id").cloned().unwrap_or(Value::Null);
    if v["jsonrpc"] != "2.0" || !v["method"].is_string() {
        return json!({"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"Некорректный запрос"}});
    }
    match v["method"].as_str() {
        Some("system.resources") => json!({"jsonrpc":"2.0","id":id,"result":resources::snapshot()}),
        Some("system.status") => json!({"jsonrpc":"2.0","id":id,"result":{"version":env!("CARGO_PKG_VERSION"),"uptime_seconds":started.elapsed().as_secs(),"monitoring":"not_implemented"}}),
        _ => json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Метод не найден"}}),
    }
}
fn serve(mut stream: UnixStream, started: Instant) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    let mut line = Vec::new();
    use std::io::Read;
    BufReader::new(&stream).take((LIMIT+1) as u64).read_until(b'\n', &mut line)?;
    if line.len() > LIMIT || !line.ends_with(b"\n") { return Ok(()); }
    serde_json::to_writer(&mut stream, &reply(&line, started))?;
    stream.write_all(b"\n")
}
fn main() -> io::Result<()> {
    // Каталог сокета создаётся systemd; существующие пути не удаляем.
    let path = std::env::args_os().nth(1).unwrap_or_else(|| "/run/lsec/lsecd.sock".into());
    let path = Path::new(&path);
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    let started = Instant::now();
    for stream in listener.incoming() {
        match stream {
            Ok(s) => { if let Err(e) = serve(s, started) { eprintln!("IPC: {e}"); } }
            Err(e) => eprintln!("accept: {e}"),
        }
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn status() {
        assert_eq!(reply(br#"{"jsonrpc":"2.0","id":1,"method":"system.status"}"#, Instant::now())["result"]["monitoring"], "not_implemented");
    }
    #[test] fn unknown_method() {
        assert_eq!(reply(br#"{"jsonrpc":"2.0","id":1,"method":"response.execute"}"#, Instant::now())["error"]["code"], -32601);
    }
}
