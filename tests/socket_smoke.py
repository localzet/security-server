"""Проверка read-only IPC отдельного демона во временном закрытом каталоге."""
import json
from pathlib import Path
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

        def request(method):
            with socket.socket(socket.AF_UNIX) as client:
                client.settimeout(3)
                client.connect(str(path))
                payload = json.dumps({"jsonrpc": "2.0", "id": 9, "method": method})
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
        assert 0 < len(snapshot["rows"]) <= 64
        assert all(set(row) == {"pid", "name", "start_ticks", "cpu_ticks", "rss_pages"} for row in snapshot["rows"])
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
