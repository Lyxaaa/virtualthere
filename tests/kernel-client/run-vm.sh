#!/bin/sh
# usage: run-vm.sh <server-host> <busid> [acm|xbox360]
# The optional third argument selects the guest test (vt_test= on the kernel command line).
set -eu
SERVER_IP=$(getent hosts "$1" | awk '{print $1; exit}'); BUSID=$2; TEST=${3:-}
echo "host container IP(s): $(hostname -I)"; echo "server $1 resolves to $SERVER_IP"
exec timeout 600 qemu-system-x86_64 -machine q35 -accel tcg -cpu max -smp 2 -m 768 -nographic -no-reboot \
  -kernel /opt/kc/vmlinuz -initrd /opt/kc/initramfs.gz \
  -append "console=ttyS0 quiet loglevel=4 panic=-1 vt_server=$SERVER_IP vt_busid=$BUSID${TEST:+ vt_test=$TEST}" \
  -netdev user,id=n0 -device virtio-net-pci,netdev=n0
