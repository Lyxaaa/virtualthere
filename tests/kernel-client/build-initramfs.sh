#!/bin/sh
set -eu
KVER=$(ls /lib/modules | head -1)
R=/opt/kc/root
mkdir -p $R/bin $R/sbin $R/proc $R/sys $R/dev $R/tmp $R/etc $R/lib/modules/$KVER $R/usr/share/hwdata $R/run
cp /bin/busybox $R/bin/busybox
for a in sh mount ip udhcpc cat echo ls sleep dmesg grep head tail tr sed poweroff modprobe insmod mdev hexdump od stty timeout dd seq printf ifconfig route cut wc find; do ln -sf busybox $R/bin/$a; done
# usbip userspace + its shared libraries
copy_bin() {
  cp "$1" $R/bin/
  ldd "$1" | grep -o '/[^ ]*' | while read -r lib; do mkdir -p "$R$(dirname "$lib")"; cp -L "$lib" "$R$lib"; done
}
copy_bin "$(command -v usbip)"
copy_bin "$(command -v lsusb)"
mkdir -p $R/usr/share/misc; for f in /usr/share/hwdata/usb.ids /usr/share/misc/usb.ids /var/lib/usbutils/usb.ids; do [ -f $f ] && cp -L $f $R/usr/share/misc/usb.ids && cp -L $f $R/usr/share/hwdata/usb.ids && break; done; true
# kernel modules needed for networking (virtio), USB/IP client, and class drivers
M=/lib/modules/$KVER
for mod in virtio_net failover net_failover usbip-core vhci-hcd usbhid hid-generic xpad cdc-acm usbserial ff-memless joydev evdev; do
  modprobe -S $KVER -D "$mod" 2>/dev/null | awk '/^insmod/{print $2}' | while read -r f; do
    mkdir -p "$R$(dirname "$f")"; cp "$f" "$R$f"
  done
done
cp $M/modules.* $R$M/ 2>/dev/null || true
[ -x /opt/kc/vt-guest-test ] && cp /opt/kc/vt-guest-test $R/bin/vt-guest-test
cp /opt/kc/init $R/init && chmod +x $R/init
(cd $R && find . | cpio -o -H newc 2>/dev/null | gzip -1) > /opt/kc/initramfs.gz
cp /boot/vmlinuz-$KVER /opt/kc/vmlinuz
echo "built initramfs for $KVER: $(du -h /opt/kc/initramfs.gz | cut -f1)"
