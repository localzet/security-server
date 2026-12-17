#!/bin/bash
# Только внутри одноразового контейнера CI. Не запускать на рабочем хосте.
set -euo pipefail
test -f /.dockerenv
test "$(cat /sys/fs/cgroup/memory.max)" = 1073741824
awk '$1 != $2 {exit 1}' /sys/fs/cgroup/cpu.max
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y --no-install-recommends python3 systemd dpkg-dev binutils
if [[ $1 == debian ]]; then
    CARGO_BUILD_JOBS=1 CARGO_TARGET_DIR=/tmp/target cargo build --release --locked
    binary=/tmp/target/release/lsecd
else
    binary=target/release/lsecd
fi
sh packaging/deb/build-fixture.sh "$binary" /tmp/test.deb
sh packaging/deb/inspect-fixture.sh /tmp/test.deb
snapshot() {
    find /etc -type l -printf '%p -> %l\n' | sort
    find /etc -type f -exec sha256sum {} + | sort
    dpkg-query -W | sort
}
snapshot >/tmp/before
dpkg -i /tmp/test.deb
cmp "$binary" /usr/sbin/lsecd
cmp packaging/systemd/lsecd.service /usr/lib/systemd/system/lsecd.service
test ! -e /run/lsec
if systemctl is-enabled --quiet lsecd.service; then exit 1; fi
timeout 30 python3 -I tests/socket_smoke.py /usr/sbin/lsecd
timeout 45 python3 -I tests/observation_smoke.py /usr/sbin/lsecd
timeout 110 python3 -I tests/resource_benchmark.py /usr/sbin/lsecd
dpkg --purge lsecd-internal
test ! -e /usr/sbin/lsecd
test ! -e /usr/lib/systemd/system/lsecd.service
test ! -e /usr/share/doc/lsecd-internal
test ! -e /run/lsec
snapshot >/tmp/after
diff -q /tmp/before /tmp/after
