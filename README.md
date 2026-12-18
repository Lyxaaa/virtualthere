<img src="assets/icon.svg" width="64" height="64" alt="">

# VirtualThere

Created in [T3 Code](https://t3.codes).

## Quick start (containers)

VirtualThere shares USB devices over the network using the standard USB/IP protocol (v1.1.1, TCP
3240). The container demo shows a USB device being used across **two separate network hosts**
without any USB hardware, kernel modules, privileged mode or device mounts:

- a **server** container exports two *simulated* devices (an echo device and an Xbox Wireless
  Adapter lookalike, `045e:02fe`),
- a **client** container runs `virtualthere`, a userspace USB/IP client, and uses them,
- both containers sit on a user-defined bridge network, so each has its own IP address,
- a third container from a stock `debian` image installs the distro's `usbip` tool and lists the
  server's devices, as an interoperability check against the reference client.

Requirements: Docker with the compose plugin and network access (to pull `rust` and `debian` images
and crates).

```sh
scripts/e2e.sh              # build, start, run every check, tear down; exit 0 only if all pass
KEEP=1 scripts/e2e.sh       # same, but leave the containers running afterwards
```

The script prints both container IPs, then runs `virtualthere list` and `virtualthere probe` for
both devices from the client container and `usbip list -r server` from the stock container. To do
it by hand:

```sh
docker compose -f docker/compose.yml up -d --build server client
docker compose -f docker/compose.yml exec client virtualthere list -r server
docker compose -f docker/compose.yml exec client virtualthere probe -r server -b 1-1   # echo: 4 KiB round trip
docker compose -f docker/compose.yml exec client virtualthere probe -r server -b 1-2   # gamepad: reports + rumble
docker compose -f docker/compose.yml --profile interop run --rm usbip-stock            # stock `usbip list`
docker compose -f docker/compose.yml --profile interop down                            # tear down
```

`probe` imports the device in userspace, prints its descriptors like a short `lsusb -v`, then runs a
self test and exits nonzero on any mismatch: a random 4 KiB buffer written to the echo device must
come back byte-for-byte, and the gamepad's interrupt report stream must be contiguous and a
"rumble" packet sent on interrupt OUT must come back in an input report (min/avg/max round-trip
latency is printed).

### Without Docker

```sh
cargo run --release -p vt-cli --bin virtualthere-server -- --sim echo --sim gamepad   # 0.0.0.0:3240
cargo run --release -p vt-cli --bin virtualthere -- list -r 127.0.0.1
cargo run --release -p vt-cli --bin virtualthere -- probe -r 127.0.0.1 -b 1-2
```

`virtualthere-server` options: `--listen ADDR` (default `0.0.0.0:3240`), `--allow CIDR` (repeatable;
only these source networks may connect), `--sim echo|gamepad` (repeatable; simulated devices get
busids `1-1`, `1-2`, ... in order). On a Linux machine with the `vhci-hcd` kernel module,
`sudo virtualthere attach -r HOST -b BUSID` hands an imported device to the kernel (like
`usbip attach`) and `sudo virtualthere detach -p PORT` releases it; stock `usbip` and usbip-win2
clients work against the server too.
