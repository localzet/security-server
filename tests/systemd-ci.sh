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
sudo dpkg -i "$deb"
trap cleanup EXIT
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
    systemctl show lsecd.service -p CPUUsageNSec -p MemoryCurrent -p MemoryPeak -p TasksCurrent
done
sudo systemctl stop lsecd.service
sudo test -f /var/lib/lsec/observations.db
# Явная очистка тестовых данных только в одноразовой ВМ.
sudo systemctl clean --what=state lsecd.service
sudo test ! -e /var/lib/private/lsec/observations.db
trap - EXIT
cleanup
test ! -e /run/lsec
test ! -e /usr/sbin/lsecd
test ! -e /usr/lib/systemd/system/lsecd.service
