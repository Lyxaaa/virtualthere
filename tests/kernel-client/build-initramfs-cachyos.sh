#!/bin/bash
# usage: build-initramfs-cachyos.sh <kernel package, e.g. linux-cachyos>
# Builds /opt/kc/<pkg>/{vmlinuz,initramfs.gz}: CachyOS userspace (busybox, usbip, virtualthere)
# plus the kernel package's own modules, decompressed from .ko.zst.
set -euo pipefail
PKG=$1
SRC=/opt/kernels/$PKG
KVER=$(ls "$SRC/usr/lib/modules")
R=/opt/kc/$PKG/root
rm -rf "$R"
mkdir -p "$R"/{bin,sbin,proc,sys,dev,tmp,etc,run,var,usr/share/hwdata,lib/modules/$KVER}

# --- userspace: static busybox, dynamic usbip and virtualthere with their libraries
cp /usr/bin/busybox "$R/bin/busybox"
for a in $(/usr/bin/busybox --list); do [ "$a" = busybox ] || ln -sf busybox "$R/bin/$a"; done
copy_bin() {
  cp "$1" "$R/bin/"
  ldd "$1" | grep -o '/[^ ]*' | while read -r lib; do
    [ -e "$lib" ] || continue
    mkdir -p "$R$(dirname "$lib")"; cp -L "$lib" "$R$lib"
  done
}
copy_bin /usr/bin/usbip
copy_bin /usr/local/bin/virtualthere
cp /usr/local/bin/vt-guest-test "$R/bin/"
cp /usr/share/hwdata/usb.ids "$R/usr/share/hwdata/usb.ids"
# the guest is "CachyOS" for `virtualthere doctor`
cp /etc/os-release "$R/etc/os-release"

# --- kernel modules: what the guest loads, plus dependencies, from this kernel package
depmod -b "$SRC/usr" "$KVER"
for mod in failover net_failover virtio_net usbip-core vhci-hcd xpad cdc-acm joydev ff-memless; do
  modprobe -d "$SRC/usr" -S "$KVER" --show-depends "$mod" 2>/dev/null | awk '/^insmod/{print $2}'
done | sort -u | while read -r f; do
  rel=${f#"$SRC"/usr/lib/modules/"$KVER"/}
  out="$R/lib/modules/$KVER/${rel%.zst}"
  mkdir -p "$(dirname "$out")"
  case $f in *.zst) zstd -dq -o "$out" "$f" ;; *) cp "$f" "$out" ;; esac
done
cp "$SRC/usr/lib/modules/$KVER"/modules.{builtin,builtin.modinfo,order} "$R/lib/modules/$KVER/"
depmod -b "$R" "$KVER"
echo "modules in the initramfs for $KVER:"; (cd "$R/lib/modules/$KVER" && find . -name '*.ko' | sed 's|^\./||')

cp /opt/kc/init-cachyos "$R/init" && chmod +x "$R/init"
(cd "$R" && find . | cpio -o -H newc 2>/dev/null | gzip -1) > "/opt/kc/$PKG/initramfs.gz"
cp "$SRC/usr/lib/modules/$KVER/vmlinuz" "/opt/kc/$PKG/vmlinuz"
rm -rf "$R"
echo "built initramfs for $PKG ($KVER): $(du -h "/opt/kc/$PKG/initramfs.gz" | cut -f1)"
