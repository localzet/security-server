#!/bin/sh
# Бинарный DEB для осмотра, не дистрибутивный пакет.
set -eu
[ "$#" -eq 2 ] || { echo "usage: $0 /path/to/lsecd /path/to/output.deb" >&2; exit 64; }
binary=$(realpath -e -- "$1")
out=$(realpath -m -- "$2")
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
[ ! -e "$out" ] && [ ! -L "$out" ] || { echo "output already exists" >&2; exit 73; }
[ -f "$binary" ] && [ -x "$binary" ] || { echo "executable missing" >&2; exit 66; }
arch=$(dpkg --print-architecture)
elf=$(LC_ALL=C readelf -h "$binary")
case "$arch" in
    amd64) machine='Advanced Micro Devices X86-64' ;;
    arm64) machine='AArch64' ;;
    *) echo "unsupported native architecture: $arch" >&2; exit 65 ;;
esac
printf '%s\n' "$elf" | grep -Eq '^[[:space:]]*Class:[[:space:]]*ELF64$'
printf '%s\n' "$elf" | grep -Eq "^[[:space:]]*Machine:[[:space:]]*$machine\$"
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
trap 'exit 1' HUP INT TERM
mkdir -p "$scratch/debian" "$scratch/stage/DEBIAN"
install -D -m 0755 "$binary" "$scratch/stage/usr/sbin/lsecd"
install -D -m 0644 "$here/../systemd/lsecd.service" "$scratch/stage/usr/lib/systemd/system/lsecd.service"
install -D -m 0644 "$here/README.md" "$scratch/stage/usr/share/doc/lsecd-internal/README.md"
cat > "$scratch/debian/control" <<'CONTROL'
Source: lsecd-internal
Section: admin
Priority: optional
Maintainer: Localzet Security Server (internal fixture) <nobody@example.invalid>

Package: lsecd-internal
Architecture: any
Description: Internal Localzet Security Server inspection fixture
CONTROL
shlib_info=$(cd "$scratch" && dpkg-shlibdeps -O -e stage/usr/sbin/lsecd)
deps=$(printf '%s\n' "$shlib_info" | sed -n 's/^shlibs:Depends=//p')
[ -n "$deps" ] || { echo "no dynamic runtime dependencies found; unsupported binary" >&2; exit 65; }
cat > "$scratch/stage/DEBIAN/control" <<CONTROL
Package: lsecd-internal
Version: 0.1.0~internal1
Section: admin
Priority: optional
Architecture: $arch
Maintainer: Localzet Security Server (internal fixture) <nobody@example.invalid>
Depends: systemd, $deps
Description: Internal Localzet Security Server inspection fixture
 Daemon and opt-in systemd unit; not for distribution or production.
CONTROL
dpkg-deb --root-owner-group --build "$scratch/stage" "$scratch/fixture.deb"
# Не перезаписываем файл, возникший после начальной проверки.
(set -C; umask 077; cat "$scratch/fixture.deb" > "$out")
