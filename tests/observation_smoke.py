"""Проверка публичного IPC с рабочим, повреждённым и отсутствующим хранилищем."""
import json
import os
from pathlib import Path
import socket
import sqlite3
import stat
import subprocess
import sys
import tempfile
import time


def request(path, method, params=None):
    with socket.socket(socket.AF_UNIX) as client:
        client.settimeout(3)
        client.connect(str(path))
        data = {"jsonrpc": "2.0", "method": method, "id": 1}
        if params is not None:
            data["params"] = params
        client.sendall(json.dumps(data).encode() + b"\n")
        return json.loads(client.makefile("rb").readline(8192))


def check(path, expected):
    for _ in range(100):
        try:
            row = request(path, "observation.summary")["result"]
            if row["status"] != "pending":
                break
        except (FileNotFoundError, ConnectionRefusedError):
            pass
        time.sleep(0.05)
    else:
        raise AssertionError("Сводка недоступна")
    if isinstance(expected, int):
        assert set(row) == {"status", "version", "observed_at", "tcp", "udp", "retained"}
        assert row["version"] == 1 and row["status"] in ("ok", "partial")
        assert row["retained"] == expected
        for _ in range(5):
            assert request(path, "observation.summary")["result"] == row
    else:
        assert row == {"version": 1, "status": expected}
    assert request(path, "observation.summary", {"limit": 1})["error"]["code"] == -32602
    assert request(path, "system.status")["result"]["automatic_response"] is False
    print("observation.summary", expected)


if sys.argv[1] == "--systemd":
    check(Path("/run/lsec/lsecd.sock"), int(sys.argv[2]))
else:
    with tempfile.TemporaryDirectory() as root:
        state = Path(root) / "state"
        state.mkdir(mode=0o700)
        db = state / "observations.db"
        for index, expected in enumerate([1, 2, "unavailable", "unavailable", "disabled"]):
            path = Path(root) / f"{index}.sock"
            env = os.environ.copy()
            env.pop("STATE_DIRECTORY", None)
            if expected != "disabled":
                env["STATE_DIRECTORY"] = str(state if index != 3 else state / "missing")
            if index == 2:
                db.write_bytes(b"broken")
            service = subprocess.Popen([sys.argv[1], str(path)], env=env)
            try:
                check(path, expected)
            finally:
                service.terminate()
                service.wait(timeout=5)
            if index < 2:
                assert stat.S_IMODE(db.stat().st_mode) == 0o600
                with sqlite3.connect(f"file:{db}?mode=ro", uri=True) as conn:
                    assert conn.execute("PRAGMA quick_check").fetchone() == ("ok",)
                    assert conn.execute("PRAGMA user_version").fetchone() == (2,)
                    assert conn.execute("SELECT count(*) FROM samples").fetchone() == (expected,)
                    assert [r[1] for r in conn.execute("PRAGMA table_info(samples)")] == [
                        "id", "observed_at", "tcp", "udp", "partial"]
                conn.close()
            else:
                assert db.read_bytes() == b"broken"
