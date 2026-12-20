#!/bin/bash
# Только для одноразовой ВМ GitHub Actions с systemd.
set -euo pipefail
[[ ${GITHUB_ACTIONS:-} == true && ${RUNNER_ENVIRONMENT:-} == github-hosted ]]
for path in /run/lsec /var/lib/lsec /var/lib/private/lsec /usr/sbin/lsecd /usr/lib/systemd/system/lsecd.service; do
    sudo test ! -e "$path"
    sudo test ! -L "$path"
done
if getent passwd lsecd || dpkg-query -W lsecd-internal; then exit 1; fi
deb="$RUNNER_TEMP/lsecd-internal.deb"
sh packaging/deb/build-fixture.sh target/release/lsecd "$deb"
sh packaging/deb/inspect-fixture.sh "$deb"
cleanup() {
    sudo systemctl stop lsecd.service
    sudo dpkg --purge lsecd-internal
    sudo systemctl daemon-reload
}
# Отдельный обработчик на случай сбоя установки или проверки:
# runner изначально чистый, но dpkg мог распаковать пакет частично.
cleanup_on_exit() {
    local rc=$?
    trap - EXIT
    if (( rc == 0 )); then
        cleanup
    else
        sudo systemctl stop lsecd.service || true
        sudo dpkg --purge lsecd-internal || true
        sudo systemctl daemon-reload || true
        exit "$rc"
    fi
}
trap cleanup_on_exit EXIT
sudo dpkg -i "$deb"
sudo systemctl daemon-reload
test "$(systemctl is-enabled lsecd.service || true)" = disabled
test "$(systemctl is-active lsecd.service || true)" = inactive
test ! -e /run/lsec
last=0
samples=0
for action in start restart; do
    sudo systemctl "$action" lsecd.service
    pid=$(systemctl show -p MainPID --value lsecd.service)
    (( pid > 1 && pid != last ))
    last=$pid
    samples=$((samples+1))
    sudo python3 -I tests/observation_smoke.py --systemd "$samples"
    test "$(sudo stat -c %a /var/lib/lsec/observations.db)" = 600
    sudo python3 -I - <<'PY'
import json
import socket
import time
for _ in range(100):
    try:
        with socket.socket(socket.AF_UNIX) as client:
            client.settimeout(3)
            client.connect("/run/lsec/lsecd.sock")
            client.sendall(b'{"jsonrpc":"2.0","id":1,"method":"network.summary"}\n')
            result = json.loads(client.makefile("rb").readline(8192))["result"]
            assert result["tcp"]["status"] in ("ok", "partial")
        break
    except (FileNotFoundError, ConnectionRefusedError):
        time.sleep(0.05)
else:
    raise RuntimeError("Демон не ответил")
PY
    test "$(sudo stat -c %a /run/lsec/lsecd.sock)" = 600
    test "$(stat -c %a /run/lsec)" = 700
    # Проверяем отказ доступа для постороннего пользователя, не только режимы файлов.
    sudo -u nobody -- python3 -I - <<'PY'
import os
import socket

assert os.geteuid() != 0
with socket.socket(socket.AF_UNIX) as client:
    client.settimeout(3)
    try:
        client.connect("/run/lsec/lsecd.sock")
    except PermissionError:
        pass
    else:
        raise AssertionError("Посторонний пользователь подключился к сокету")

try:
    with open("/var/lib/lsec/observations.db", "rb"):
        raise AssertionError("Посторонний пользователь открыл базу наблюдений")
except PermissionError:
    pass
PY
    printf 'Проверен отказ доступа постороннему пользователю (%s)\n' "$action"
    # Проверяем ограничения ядра, а не только параметры юнита.
    group=$(systemctl show -p ControlGroup --value lsecd.service)
    [[ "$group" == /*/lsecd.service ]]
    sudo grep -Fxq "0::$group" "/proc/$pid/cgroup"
    cgroup="/sys/fs/cgroup$group"
    test "$(cat "$cgroup/memory.high")" = 33554432
    test "$(cat "$cgroup/memory.max")" = 67108864
    test "$(cat "$cgroup/pids.max")" = 16
    awk 'NF != 2 || $1 !~ /^[0-9]+$/ || $2 !~ /^[0-9]+$/ || $1 <= 0 || $1 * 10 != $2 { bad = 1 }
         END { exit (NR != 1 || bad) }' "$cgroup/cpu.max"
    sudo awk '
        $1 == "NoNewPrivs:" { nnp = ($2 == 1) }
        $1 == "Seccomp:" { seccomp = ($2 == 2) }
        $1 == "CapEff:" { effective = ($2 ~ /^0+$/) }
        $1 == "CapBnd:" { bounding = ($2 ~ /^0+$/) }
        END { exit !(nnp && seccomp && effective && bounding) }
    ' "/proc/$pid/status"
    printf 'Проверены ограничения ядра для lsecd (%s, PID %s)\n' "$action" "$pid"
    systemctl show lsecd.service -p CPUUsageNSec -p MemoryCurrent -p MemoryPeak -p TasksCurrent
done
# Остановка должна закрыть IPC, но не удалять историю.
sudo systemctl stop lsecd.service
test "$(systemctl is-active lsecd.service || true)" = inactive
test "$(systemctl show -p MainPID --value lsecd.service)" = 0
test ! -e /run/lsec/lsecd.sock && test ! -L /run/lsec/lsecd.sock
state_db=/var/lib/private/lsec/observations.db
sudo test -f "$state_db"
db_hash=$(sudo sha256sum -- "$state_db")
# Проверяем, что удаление пакета и переустановка не меняют историю.
cleanup
sudo test -f "$state_db"
test "$(sudo sha256sum -- "$state_db")" = "$db_hash"
test ! -e /run/lsec
test ! -e /usr/sbin/lsecd
sudo dpkg -i "$deb"
sudo systemctl daemon-reload
test "$(systemctl is-enabled lsecd.service || true)" = disabled
test "$(systemctl is-active lsecd.service || true)" = inactive
test "$(sudo sha256sum -- "$state_db")" = "$db_hash"
sudo systemctl start lsecd.service
samples=$((samples+1))
sudo python3 -I tests/observation_smoke.py --systemd "$samples"
sudo systemctl stop lsecd.service
printf 'Переустановка сохранила историю и не запустила службу автоматически\n'
# Явная очистка тестовых данных только в одноразовой ВМ.
sudo systemctl clean --what=state lsecd.service
sudo test ! -e /var/lib/private/lsec/observations.db
trap - EXIT
cleanup
test ! -e /run/lsec
test ! -e /usr/sbin/lsecd
test ! -e /usr/lib/systemd/system/lsecd.service
