"""Проверка read-only IPC отдельного демона во временном закрытом каталоге."""
import json
from pathlib import Path
import selectors
import socket
import stat
import subprocess
import sys
import tempfile
import time

binary = Path(sys.argv[1]).resolve(strict=True)
with tempfile.TemporaryDirectory(prefix="lsec-smoke-") as temp:
    scratch = Path(temp)
    path = scratch / "lsecd.sock"
    stalled = None
    service = subprocess.Popen([str(binary), str(path)], stdin=subprocess.DEVNULL)
    try:
        start_deadline = time.monotonic() + 5
        while not path.is_socket():
            assert service.poll() is None, "демон завершился до готовности"
            assert time.monotonic() < start_deadline, "сокет не появился"
            time.sleep(0.01)
        assert stat.S_IMODE(path.stat().st_mode) == 0o600

        def request(method, **extra):
            with socket.socket(socket.AF_UNIX) as client:
                client.settimeout(3)
                client.connect(str(path))
                payload = json.dumps({"jsonrpc": "2.0", "id": 9, "method": method, **extra})
                client.sendall(payload.encode() + b"\n")
                with client.makefile("rb") as output:
                    body = output.readline(65_536)
                assert body.endswith(b"\n") and len(body) < 65_536
                reply = json.loads(body)
                assert reply["id"] == 9
                return reply

        stalled = socket.socket(socket.AF_UNIX)
        stalled.settimeout(3)
        stalled.connect(str(path))
        assert request("system.status")["result"]["automatic_response"] is False
        snapshot = request("process.list")["result"]
        assert isinstance(snapshot["miner_name_matches"], int) and 0 <= snapshot["miner_name_matches"] <= 4096
        assert 0 < len(snapshot["rows"]) <= 64
        assert all(set(row) == {"pid", "name", "start_ticks", "cpu_ticks", "rss_pages"} for row in snapshot["rows"])
        # Без бинарника майнера и нагрузки: тестовый дочерний Python-процесс
        # выставляет только собственный comm и ждёт EOF от теста.
        for marker, delta in (
            ("lsec-ci-marker", 0),
            ("xmrig-helper", 0),
            ("not-xmrig", 0),
            ("xmrig-notls-old", 0),
            ("XMRig", 1),
            ("XMRig-NoTLS", 1),
        ):
            baseline = request("process.list")["result"]["miner_name_matches"]
            with subprocess.Popen(
                [
                    sys.executable, "-I", "-c",
                    "import sys; from pathlib import Path; "
                    "Path('/proc/self/comm').write_text(sys.argv[1]); "
                    "print('ready', flush=True); sys.stdin.buffer.read(1)",
                    marker,
                ],
                stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            ) as fixture:
                assert fixture.stdout is not None and fixture.stdin is not None
                with selectors.DefaultSelector() as ready:
                    ready.register(fixture.stdout, selectors.EVENT_READ)
                    assert ready.select(timeout=3), "тестовый процесс не готов"
                    assert fixture.stdout.readline(32) == b"ready\n"
                observed = request("process.list")["result"]["miner_name_matches"]
                assert observed == baseline + delta, (marker, baseline, observed)
                assert request("system.status")["result"]["automatic_response"] is False
                if delta:
                    denial = request("response.execute", params={"pid": fixture.pid})
                    assert denial["error"]["code"] == -32601
                assert fixture.poll() is None, "демон не должен останавливать процесс"
            after = request("process.list")["result"]["miner_name_matches"]
            assert after == baseline, (marker, baseline, after)
        assert request("network.summary", params={"pid": 1})["error"]["code"] == -32602
        tables = request("network.summary")["result"]
        assert set(tables) == {"tcp", "tcp6", "udp", "udp6"}
        for name, row in tables.items():
            if row["status"] == "unavailable":
                assert name.endswith("6") and set(row) == {"status"}
                continue
            assert row["status"] in {"ok", "partial"}
            assert 0 <= row["observed"] + row["malformed"] <= 512
            fields = {"status", "observed", "truncated", "malformed"}
            if name.startswith("tcp"):
                states = {"listening", "established", "other"}
                assert sum(row[key] for key in states) == row["observed"]
                fields |= states
            assert set(row) == fields
        assert request("response.execute")["error"]["code"] == -32601
        assert stalled.recv(1) == b"", "бездействующее подключение не было закрыто по дедлайну"
        assert request("system.status")["result"]["monitoring"] == "process_snapshot"
    finally:
        if stalled is not None:
            stalled.close()
        service.terminate()
        try:
            service.wait(timeout=5)
        except subprocess.TimeoutExpired:
            service.kill()
            service.wait(timeout=5)
print("lsec socket smoke: ok")
