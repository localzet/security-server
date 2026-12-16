#!/bin/sh
# Только чтение архива; ничего не извлекает на файловую систему и не запускает.
set -eu
[ "$#" -eq 1 ] || { echo "usage: $0 /path/to/fixture.deb" >&2; exit 64; }
deb=$(realpath -e -- "$1")
[ "$(dpkg-deb -f "$deb" Package)" = lsecd-internal ]
[ "$(dpkg-deb -f "$deb" Architecture)" = "$(dpkg --print-architecture)" ]
deps=$(dpkg-deb -f "$deb" Depends)
case "$deps" in 'systemd, '*libc6*) ;; *) echo "unexpected dependencies: $deps" >&2; exit 1 ;; esac
control=$(dpkg-deb --ctrl-tarfile "$deb" | tar -tf - | sed '/\/$/d' | LC_ALL=C sort)
[ "$control" = './control' ] || { echo "unexpected control files: $control" >&2; exit 1; }
entries=$(dpkg-deb --fsys-tarfile "$deb" | tar -tf - | sed '/\/$/d' | LC_ALL=C sort)
expected='./usr/lib/systemd/system/lsecd.service
./usr/sbin/lsecd
./usr/share/doc/lsecd-internal/README.md'
[ "$entries" = "$expected" ] || { echo "unexpected payload: $entries" >&2; exit 1; }
listing=$(dpkg-deb --contents "$deb")
printf '%s\n' "$listing" | grep -Eq '^-rwxr-xr-x root/root .+ \./usr/sbin/lsecd$'
printf '%s\n' "$listing" | grep -Eq '^-rw-r--r-- root/root .+ \./usr/lib/systemd/system/lsecd.service$'
dpkg-deb --fsys-tarfile "$deb" | tar -xOf - ./usr/lib/systemd/system/lsecd.service |
    grep -Fx 'ExecStart=/usr/sbin/lsecd /run/lsec/lsecd.sock'
printf '%s\n' "Fixture inspection passed: $deps"
