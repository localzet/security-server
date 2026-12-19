"""Воспроизводимый smoke-бенчмарк демона с настоящим Unix IPC и SQLite."""
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import socket
import statistics
import subprocess
import sys
import tempfile
import time

PERIOD_SECONDS = 75
METHODS = (
    "system.status", "system.resources", "process.list",
    "network.summary", "observation.summary",
)
LIMIT_RSS_KIB = 32 * 1024
LIMIT_CPU_PERCENT_OF_ONE_CORE = 5.0


def request(path, method):
    with socket.socket(socket.AF_UNIX) as client:
        client.settimeout(3)
        client.connect(str(path))
        data = {"jsonrpc": "2.0", "id": 1, "method": method}
        client.sendall(json.dumps(data).encode() + b"\n")
        with client.makefile("rb") as stream:
            frame = stream.readline(65_536)
    assert frame.endswith(b"\n") and len(frame) < 65_536, method
    result = json.loads(frame)
    assert result["id"] == 1 and "result" in result, result
    return result["result"]


def cpu_ticks(pid):
    fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
    return int(fields[11]) + int(fields[12])


def peak_rss_kib(pid):
    for line in Path(f"/proc/{pid}/status").read_text().splitlines():
        if line.startswith("VmHWM:"):
            _, value, unit = line.split()
            assert unit == "kB"
            return int(value)
    raise RuntimeError("В /proc отсутствует VmHWM")


def run(binary):
    with tempfile.TemporaryDirectory(prefix="lsec-bench-") as root:
        path = Path(root) / "bench.sock"
        daemon = subprocess.Popen([str(binary), str(path)], cwd=root,
                                  env={**os.environ, "STATE_DIRECTORY": root},
                                  stdin=subprocess.DEVNULL)
        try:
            deadline = time.monotonic() + 8
            while True:
                assert daemon.poll() is None, "Демон завершился при запуске"
                assert time.monotonic() < deadline, "Не появился первый снимок"
                try:
                    first = request(path, "observation.summary")
                except (FileNotFoundError, ConnectionRefusedError):
                    first = {"status": "pending"}
                if first["status"] in ("ok", "partial"):
                    assert first["retained"] == 1
                    break
                assert first["status"] == "pending", first
                time.sleep(0.05)

            timestamps = {method: [] for method in METHODS}
            start = time.monotonic()
            baseline = cpu_ticks(daemon.pid)
            next_tick = start
            last = first
            # Второй клиент имитирует опрос TUI, не запуская сам PHP-клиент.
            concurrent_ms = []

            def poll_resources():
                before = time.monotonic()
                request(path, "system.resources")
                return (time.monotonic() - before) * 1000

            with ThreadPoolExecutor(max_workers=1) as peer:
                while time.monotonic() - start < PERIOD_SECONDS:
                    background = peer.submit(poll_resources)
                    for method in METHODS:
                        before = time.monotonic()
                        result = request(path, method)
                        timestamps[method].append((time.monotonic() - before) * 1000)
                        if method == "observation.summary":
                            assert result["status"] in ("ok", "partial"), result
                            last = result
                        elif method == "system.status":
                            assert result["automatic_response"] is False
                    concurrent_ms.append(background.result(timeout=4))
                    next_tick = max(next_tick + 1, time.monotonic() + 0.1)
                    time.sleep(max(0, next_tick - time.monotonic()))

            elapsed = time.monotonic() - start
            consumption = ((cpu_ticks(daemon.pid) - baseline) * 100
                           / os.sysconf("SC_CLK_TCK") / elapsed)
            rss = peak_rss_kib(daemon.pid)
            report = {
                "seconds": round(elapsed, 2),
                "daemon_cpu_percent_of_one_core": round(consumption, 3),
                "daemon_peak_rss_kib": rss,
                "retained_sqlite_samples": last["retained"],
                "parallel_resources": {
                    "requests": len(concurrent_ms),
                    "median_ms": round(statistics.median(concurrent_ms), 3),
                    "p95_ms": round(sorted(concurrent_ms)[(95 * len(concurrent_ms) + 99) // 100 - 1], 3),
                },
                "ipc": {
                    method: {
                        "requests": len(values),
                        "median_ms": round(statistics.median(values), 3),
                        "p95_ms": round(sorted(values)[(95 * len(values) + 99) // 100 - 1], 3),
                    }
                    for method, values in timestamps.items()
                },
            }
            print(json.dumps(report, ensure_ascii=False), flush=True)
            assert min(map(len, timestamps.values())) >= 60, "Недостаточно запросов для сравнения"
            assert len(concurrent_ms) >= 60, "Недостаточно запросов параллельного клиента"
            assert last["retained"] >= 2, "Не подтверждён периодический снимок SQLite"
            assert rss <= LIMIT_RSS_KIB, report
            assert consumption <= LIMIT_CPU_PERCENT_OF_ONE_CORE, report
        finally:
            daemon.terminate()
            try:
                daemon.wait(timeout=5)
            except subprocess.TimeoutExpired:
                daemon.kill()
                daemon.wait()


if __name__ == "__main__":
    run(Path(sys.argv[1]).resolve(strict=True))
