"""Обычный UID, настоящий демон и одноразовый управляющий терминал."""
import fcntl
import json
import os
from pathlib import Path
import pty
import select
import socket
import struct
import subprocess
import sys
import tempfile
import termios
import time

with tempfile.TemporaryDirectory() as root:
    path = Path(root) / "test.sock"
    command = ["php", "tui/lsec.php", str(path)]

    def once(expected, message):
        result = subprocess.run(command + ["--once"], capture_output=True, timeout=4)
        assert result.returncode == expected, result.stderr[:250]
        assert message.encode() in result.stdout, result.stdout[:350]
        assert not result.stderr and b"\x1b" not in result.stdout
        return result.stdout

    once(1, "Сокет недоступен")
    path.touch()
    once(1, "Сокет недоступен")
    path.unlink()
    with socket.socket(socket.AF_UNIX) as fixture:
        fixture.bind(str(path))
        fixture.listen()
        fixture.settimeout(4)
        path.chmod(0o666)
        once(1, "Сокет недоступен")
        assert not select.select([fixture], [], [], 0)[0]
        path.chmod(0o600)
        for body in [b'{"id":2,"jsonrpc":"2.0","result":{}}\n', b'x'*65537, None]:
            child = subprocess.Popen(command + ["--once"], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            peer, _ = fixture.accept()
            with peer:
                assert json.loads(peer.recv(1024))["method"] == "system.status"
                if body:
                    peer.sendall(body)
                out, err = child.communicate(timeout=3)
                assert child.returncode == 1 and not err, err[:200]
                assert ("Несовместимый" if body else "истекло").encode() in out
    path.unlink()
    print("Права, несовместимые ответы, размер и тайм-аут проверены")
    daemon = subprocess.Popen([sys.argv[1], str(path)], env=dict(os.environ, STATE_DIRECTORY=root))
    try:
        for _ in range(100):
            if (Path(root) / "observations.db").exists() and path.is_socket():
                break
            time.sleep(0.03)
        for _ in range(10):
            output = once(0, "Состояние")
            if "В базе".encode() in output:
                break
            time.sleep(0.05)
        for label in ["PSI", "Процессы", "TCP", "UDP", "В базе", "UTC"]:
            assert label.encode() in output, label

        master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 100, 0, 0))
        saved = termios.tcgetattr(slave)

        def attach():
            os.setsid()
            fcntl.ioctl(0, termios.TIOCSCTTY, 0)

        def expect(label):
            until = time.monotonic() + 5
            data = b""
            while label.encode() not in data:
                assert time.monotonic() < until and len(data) < 100000, (label, data[-300:])
                if select.select([master], [], [], 0.1)[0]:
                    data += os.read(master, 8192)

        ui = subprocess.Popen(command, stdin=slave, stdout=slave, stderr=slave, preexec_fn=attach)
        try:
            expect("Состояние")
            os.write(master, b"2")
            expect("CPU (тиков/с)")
            os.write(master, b"s")
            expect("Сортировка: CPU")
            os.write(master, b"s")
            expect("Сортировка: RSS")
            os.write(master, b"3")
            expect("снимки за сеанс")
            os.write(master, b"1")
            expect("Соединения")
            daemon.terminate()
            daemon.wait(timeout=3)
            os.write(master, b"rrrrr")
            expect("Сокет недоступен")
            os.write(master, b"q")
            assert ui.wait(timeout=3) == 0
            assert termios.tcgetattr(slave) == saved
            print("Localzet Console: навигация, отключение и восстановление терминала проверены")
        finally:
            if ui.poll() is None:
                ui.kill()
                ui.wait()
            os.close(master)
            os.close(slave)
    finally:
        daemon.terminate()
        daemon.wait(timeout=5)
