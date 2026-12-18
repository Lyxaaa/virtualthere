# A container that boots a stock Debian kernel in QEMU (TCG, no KVM needed) so a REAL Linux
# USB/IP client (vhci_hcd + stock `usbip attach`) can import a device from a VirtualThere server.
FROM debian:trixie AS guest-test
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends gcc libc6-dev \
    && rm -rf /var/lib/apt/lists/*
COPY guest-test/vt-guest-test.c /src/
RUN gcc -static -O2 -Wall -Wextra -o /vt-guest-test /src/vt-guest-test.c

FROM debian:trixie
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      qemu-system-x86 linux-image-amd64 usbip busybox-static kmod usbutils ca-certificates \
    && rm -rf /var/lib/apt/lists/*
COPY build-initramfs.sh init /opt/kc/
# statically linked class-driver test (acm|xbox360), becomes /bin/vt-guest-test in the initramfs
COPY --from=guest-test /vt-guest-test /opt/kc/vt-guest-test
RUN /opt/kc/build-initramfs.sh
COPY run-vm.sh /opt/kc/
ENTRYPOINT ["/opt/kc/run-vm.sh"]
