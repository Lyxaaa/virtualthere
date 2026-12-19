#!/bin/sh
# usage: run-vm-cachyos.sh <kernel package> <server-host> <acm-busid> <xbox360-busid> <gamepad-busid> [phases]
# phases (comma separated, default all): ours,stock,watch
set -eu
PKG=$1; SERVER_IP=$(getent hosts "$2" | awk '{print $1; exit}'); ACM=$3; XBOX=$4; PAD=$5; PHASES=${6:-ours,stock,watch}
echo "host container IP(s): $(hostname -I)"; echo "server $2 resolves to $SERVER_IP; kernel package $PKG"
exec timeout 1500 qemu-system-x86_64 -machine q35 -accel tcg -cpu max -smp 2 -m 768 -nographic -no-reboot \
  -kernel "/opt/kc/$PKG/vmlinuz" -initrd "/opt/kc/$PKG/initramfs.gz" \
  -append "console=ttyS0 quiet loglevel=4 panic=-1 vt_server=$SERVER_IP vt_acm=$ACM vt_xbox=$XBOX vt_pad=$PAD vt_phases=$PHASES" \
  -netdev user,id=n0 -device virtio-net-pci,netdev=n0
