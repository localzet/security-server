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

    # Реальный запуск демона с синтетическим хранилищем предыдущей схемы.
    # Не путать с обновлением DEB или проверкой Debian systemd.
    with tempfile.TemporaryDirectory(prefix="lsec-v1-migration-") as root:
        state = Path(root) / "state"
        state.mkdir(mode=0o700)
        db = state / "observations.db"
        with sqlite3.connect(db) as conn:
            conn.executescript("""
                CREATE TABLE samples(
                    id INTEGER PRIMARY KEY,
                    observed_at INTEGER NOT NULL,
                    tcp INTEGER CHECK(tcp BETWEEN 0 AND 1024),
                    udp INTEGER CHECK(udp BETWEEN 0 AND 1024)
                ) STRICT;
                PRAGMA user_version=1;
                INSERT INTO samples VALUES(17, 100, 4, NULL);
                INSERT INTO samples VALUES(18, 110, NULL, 7);
            """)
        conn.close()
        db.chmod(0o600)
        env = dict(os.environ, STATE_DIRECTORY=str(state))
        for expected in (3, 4):
            path = Path(root) / f"migration-{expected}.sock"
            service = subprocess.Popen([sys.argv[1], str(path)], env=env)
            try:
                check(path, expected)
            finally:
                service.terminate()
                service.wait(timeout=5)
            with sqlite3.connect(f"file:{db}?mode=ro", uri=True) as conn:
                assert conn.execute("PRAGMA quick_check").fetchone() == ("ok",)
                assert conn.execute("PRAGMA user_version").fetchone() == (2,)
                assert conn.execute(
                    "SELECT id, observed_at, tcp, udp, partial FROM samples WHERE id IN (17,18) ORDER BY id"
                ).fetchall() == [(17, 100, 4, None, 1), (18, 110, None, 7, 1)]
                assert conn.execute("SELECT count(*) FROM samples").fetchone() == (expected,)
            conn.close()
        print("SQLite v1 migration preserved historic rows over two daemon starts")

        # Имитируем откат на демон, не знающий формат следующей версии.
        # Отказ хранилища не должен затирать базу или отключать IPC демона.
        supported_backup = db.read_bytes()
        with sqlite3.connect(db) as conn:
            conn.execute("PRAGMA user_version=99")
        conn.close()
        before = db.read_bytes()
        path = Path(root) / "future-schema.sock"
        service = subprocess.Popen([sys.argv[1], str(path)], env=env)
        try:
            check(path, "unavailable")
            assert db.read_bytes() == before
            assert not db.with_name("observations.db-journal").exists()
        finally:
            service.terminate()
            service.wait(timeout=5)
        assert db.read_bytes() == before
        with sqlite3.connect(f"file:{db}?mode=ro", uri=True) as conn:
            assert conn.execute("PRAGMA user_version").fetchone() == (99,)
        conn.close()
        print("Unsupported SQLite schema preserved byte-for-byte; daemon IPC remained available")

        # Восстановление копии при остановленной службе возвращает историю.
        db.write_bytes(supported_backup)
        path = Path(root) / "restored-schema.sock"
        service = subprocess.Popen([sys.argv[1], str(path)], env=env)
        try:
            check(path, 5)
        finally:
            service.terminate()
            service.wait(timeout=5)
        with sqlite3.connect(f"file:{db}?mode=ro", uri=True) as conn:
            assert conn.execute("PRAGMA quick_check").fetchone() == ("ok",)
            assert conn.execute("PRAGMA user_version").fetchone() == (2,)
            assert conn.execute(
                "SELECT id, observed_at, tcp, udp, partial FROM samples WHERE id IN (17,18) ORDER BY id"
            ).fetchall() == [(17, 100, 4, None, 1), (18, 110, None, 7, 1)]
        conn.close()
        print("Restored SQLite backup retained history and accepted a new sample")
