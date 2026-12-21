#!/bin/bash
# Только GitHub-hosted CI. Нативный Bookworm загружается в изолированной QEMU.
set -euo pipefail
[[ ${GITHUB_ACTIONS:-} == true && ${RUNNER_ENVIRONMENT:-} == github-hosted ]]
: "${RUNNER_TEMP:?}"
work=$(mktemp -d "$RUNNER_TEMP/lsec-debian.XXXXXXXX")
guest="$work/root"
mkdir -p "$guest" "$work/build"
docker run --rm --cpus=2 --memory=3g -v "$PWD:/src:ro" -v "$work/build:/build" \
    -e CARGO_TARGET_DIR=/build -w /src rust:1-bookworm cargo build --locked --release
sudo debootstrap --arch=amd64 --variant=minbase --force-check-gpg \
    --keyring=/usr/share/keyrings/debian-archive-keyring.gpg \
    --include=ca-certificates,linux-image-amd64,systemd-sysv,dbus,python3,sudo,dpkg-dev,binutils \
    bookworm "$guest" https://deb.debian.org/debian
sudo install -D -m 0755 "$work/build/release/lsecd" "$guest/opt/lsec/target/release/lsecd"
for path in tests/systemd-ci.sh tests/observation_smoke.py packaging/deb/build-fixture.sh packaging/deb/inspect-fixture.sh packaging/deb/README.md packaging/systemd/lsecd.service; do
    sudo install -D -m 0644 "$path" "$guest/opt/lsec/$path"
done
sudo tee "$guest/opt/lsec/guest-run.sh" >/dev/null <<'GUEST'
#!/bin/bash
set -euo pipefail
trap 'systemctl --no-block poweroff' EXIT
. /etc/os-release
[[ $ID == debian && $VERSION_CODENAME == bookworm ]]
[[ "$(cat /proc/1/comm)" == systemd && "$(stat -fc %T /sys/fs/cgroup)" == cgroup2fs ]]
printf 'Guest identity: %s %s; %s; PID 1=%s\n' "$ID" "$VERSION_CODENAME" "$(uname -r)" "$(cat /proc/1/comm)"
# systemctl clean использует системную шину; minbase не гарантирует её наличие.
systemctl start dbus.socket
if [[ ! -S /run/dbus/system_bus_socket ]]; then
    echo LSEC_DEBIAN_GUEST_SYSTEM_BUS_MISSING >&2
    exit 1
fi
cd /opt/lsec
export GITHUB_ACTIONS=true RUNNER_ENVIRONMENT=github-hosted RUNNER_TEMP=/tmp LC_ALL=C
# Привязываем имя одноразовой ВМ к loopback, сеть остаётся отключённой.
printf '127.0.1.1 %s\n' "$(hostname)" >> /etc/hosts
# Только синтетическая проверка: фиксируем номер упавшей строки без дампа окружения.
if bash -E -c 'trap '"'"'rc=$?; printf "LSEC_DEBIAN_LIFECYCLE_FAIL line=%s rc=%s\n" "$LINENO" "$rc" >&2'"'"' ERR; source tests/systemd-ci.sh'; then
    echo LSEC_DEBIAN_GUEST_SYSTEMD_OK
else
    exit 1
fi
GUEST
sudo tee "$guest/etc/systemd/system/lsec-guest-test.service" >/dev/null <<'UNIT'
[Unit]
After=local-fs.target systemd-tmpfiles-setup.service
Conflicts=serial-getty@ttyS0.service
Before=serial-getty@ttyS0.service
[Service]
Type=oneshot
ExecStart=/bin/bash /opt/lsec/guest-run.sh
StandardOutput=tty
StandardError=tty
TTYPath=/dev/ttyS0
[Install]
WantedBy=multi-user.target
UNIT
sudo mkdir -p "$guest/etc/systemd/system/multi-user.target.wants"
sudo ln -s ../lsec-guest-test.service "$guest/etc/systemd/system/multi-user.target.wants/lsec-guest-test.service"
mapfile -t kernels < <(find "$guest/boot" -maxdepth 1 -type f -name 'vmlinuz-*' -print)
(( ${#kernels[@]} == 1 ))
kernel=${kernels[0]}
initrd="$guest/boot/initrd.img-${kernel##*vmlinuz-}"
sudo test -s "$initrd"
sudo install -m 0644 -o "$(id -u)" -g "$(id -g)" "$kernel" "$work/kernel"
sudo install -m 0644 -o "$(id -u)" -g "$(id -g)" "$initrd" "$work/initrd"
truncate -s 3G "$work/root.ext4"
sudo mkfs.ext4 -q -F -d "$guest" "$work/root.ext4"
log="$RUNNER_TEMP/lsec-debian-guest-serial.log"
timeout 360s qemu-system-x86_64 -machine accel=kvm:tcg -m 1024 -smp 1 \
    -display none -monitor none -serial stdio -no-reboot -nic none \
    -kernel "$work/kernel" -initrd "$work/initrd" \
    -append 'root=/dev/vda rw console=ttyS0' \
    -drive "file=$work/root.ext4,format=raw,if=virtio" 2>&1 | tee "$log"
tr -d '\r' <"$log" | grep -Fxq 'LSEC_DEBIAN_GUEST_SYSTEMD_OK'
