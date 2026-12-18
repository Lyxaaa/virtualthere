# A container that boots a stock Debian kernel in QEMU (TCG, no KVM needed) so a REAL Linux
# USB/IP client (vhci_hcd + stock `usbip attach`) can import a device from a VirtualThere server.
FROM debian:trixie
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      qemu-system-x86 linux-image-amd64 usbip busybox-static kmod usbutils ca-certificates \
    && rm -rf /var/lib/apt/lists/*
COPY build-initramfs.sh init /opt/kc/
RUN /opt/kc/build-initramfs.sh
COPY run-vm.sh /opt/kc/
ENTRYPOINT ["/opt/kc/run-vm.sh"]
