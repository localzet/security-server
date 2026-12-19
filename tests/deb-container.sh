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
# Смена версии проверяет только транзакцию DEB, а не миграцию демона или systemd.
pkg_root=$(mktemp -d)
test ! -e /var/lib/private/lsec
test ! -L /var/lib/private/lsec
install -d -m 0700 /var/lib/private/lsec
db=/var/lib/private/lsec/observations.db
python3 -I - "$db" <<'PY'
import sqlite3
import sys

with sqlite3.connect(sys.argv[1]) as db:
    db.execute("CREATE TABLE fixture (value TEXT NOT NULL)")
    db.execute("INSERT INTO fixture VALUES (?)", ("keep across package versions",))
PY
chmod 0600 "$db"
baseline=$(sha256sum -- "$db")
old_version=$(dpkg-deb -f /tmp/test.deb Version)
new_version=0.1.0~internal2
dpkg --compare-versions "$old_version" lt "$new_version"
dpkg-deb -R /tmp/test.deb "$pkg_root/unpacked"
sed -i "s/^Version: .*/Version: $new_version/" "$pkg_root/unpacked/DEBIAN/control"
dpkg-deb --root-owner-group --build "$pkg_root/unpacked" "$pkg_root/upgrade.deb"
sh packaging/deb/inspect-fixture.sh "$pkg_root/upgrade.deb"
verify_installed_version() {
    test "$(dpkg-query -W -f='${Version}' lsecd-internal)" = "$1"
    test "$(sha256sum -- "$db")" = "$baseline"
    test "$(stat -c %a "$db")" = 600
    test ! -e /run/lsec
    cmp "$binary" /usr/sbin/lsecd
    cmp packaging/systemd/lsecd.service /usr/lib/systemd/system/lsecd.service
}
dpkg -i "$pkg_root/upgrade.deb"
verify_installed_version "$new_version"
dpkg -i /tmp/test.deb
verify_installed_version "$old_version"
printf 'DEB upgrade and downgrade preserved the synthetic SQLite state\n'
dpkg --purge lsecd-internal
test ! -e /usr/sbin/lsecd
test ! -e /usr/lib/systemd/system/lsecd.service
test ! -e /usr/share/doc/lsecd-internal
test ! -e /run/lsec
test "$(sha256sum -- "$db")" = "$baseline"
rm -- "$db"
rmdir /var/lib/private/lsec
rm -r -- "$pkg_root"
snapshot >/tmp/after
diff -q /tmp/before /tmp/after
