#!/usr/bin/env bash
# CachyOS end-to-end test, userspace part (the real CachyOS kernel is tested by
# scripts/kernel-e2e.sh KERNEL=cachyos):
#   1. build VirtualThere inside cachyos/cachyos:latest with pacman's Rust (no rustup) by running
#      makepkg on packaging/arch/PKGBUILD as a non-root user (cargo fetch/build/test, namcap);
#   2. install the resulting package with pacman into a fresh CachyOS image and check the files,
#      the sysusers user and the systemd units;
#   3. run a CachyOS server container and a CachyOS client container on a Docker network:
#      the stock CachyOS `usbip list -r` must see our simulated devices and `virtualthere probe`
#      must pass the echo and gamepad tests (mirrors scripts/e2e.sh);
#   4. `--usb VID:PID` for a device that is not plugged in must not stop the server.
#
# Needs only Docker and network access. KEEP=1 leaves the containers and network behind.
# PKG_OUT=dir keeps the built package there and reuses it on the next run (skips the long build).
set -uo pipefail
cd "$(dirname "$0")/.."

SUFFIX=$$
NET="vt-cachyos-net-$SUFFIX"
SRV="vt-cachyos-srv-$SUFFIX"
CLI="vt-cachyos-cli-$SUFFIX"
TMP=$(mktemp -d)
PASS=0
FAIL=0
FAILED=()

banner() { printf '\n==== %s ====\n' "$*"; }
ok() { PASS=$((PASS + 1)); printf 'PASS  %s\n' "$*"; }
bad() { FAIL=$((FAIL + 1)); FAILED+=("$*"); printf 'FAIL  %s\n' "$*"; }

# check_output NAME 'regex1|regex2' -- command...
# Runs the command, shows its output, requires exit 0 and every regex to match somewhere.
check_output() {
  local name=$1 patterns=$2
  shift 3
  local out rc=0
  out=$("$@" 2>&1) || rc=$?
  printf '%s\n' "$out"
  if [ "$rc" -ne 0 ]; then bad "$name (exit $rc)"; return; fi
  local IFS='|' p
  for p in $patterns; do
    if ! grep -qE -- "$p" <<<"$out"; then bad "$name (missing: $p)"; return; fi
  done
  ok "$name"
}

cleanup() {
  if [ "${KEEP:-0}" = 1 ]; then
    echo "KEEP=1: left running: $SRV $CLI on network $NET"
  else
    docker rm -f "$SRV" "$CLI" >/dev/null 2>&1
    docker network rm "$NET" >/dev/null 2>&1
  fi
  rm -rf "$TMP" 2>/dev/null || docker run --rm -v "$TMP:/t" cachyos/cachyos:latest rm -rf /t/out >/dev/null 2>&1
}
trap cleanup EXIT

command -v docker >/dev/null || { echo "docker not found"; exit 2; }

# ------------------------------------------------------------------------------------ build
banner "build the package in CachyOS (makepkg as non-root, pacman's rust)"
docker build -q -t vt-cachyos-builder -f docker/cachyos/Dockerfile.builder docker/cachyos >/dev/null \
  || { echo "builder image build failed"; exit 1; }
OUT=${PKG_OUT:-$TMP/out}
mkdir -p "$OUT" && chmod 777 "$OUT"
if ls "$OUT"/*.pkg.tar.zst >/dev/null 2>&1 && [ -n "${PKG_OUT:-}" ]; then
  echo "reusing the package in $OUT (PKG_OUT)"; echo "build skipped" >"$TMP/build.log"
elif tar -c --exclude=./target --exclude=./.git --exclude=./android --exclude=./dist . \
  | docker run --rm -i -v "$OUT:/out" -v vt-cachyos-cargo:/home/builder/.cargo -v vt-cachyos-pacman:/var/cache/pacman/pkg \
      vt-cachyos-builder bash -c 'mkdir -p ~/src && tar -x -C ~/src && ~/src/docker/cachyos/build-package.sh' \
  >"$TMP/build.log" 2>&1; then
  grep -E '^rustc |^cargo |test result:|namcap|==> (Finished|Making|Starting|Entering)|\.pkg\.tar|virtualthere-git' "$TMP/build.log" | sed -E 's/\x1b\[[0-9;]*m//g' | head -80
  ok "makepkg built the package (cargo fetch --locked, build --frozen, check = cargo test)"
else
  tail -60 "$TMP/build.log"
  bad "makepkg built the package"
  echo "build failed, cannot continue"; exit 1
fi
PKG=$(ls "$OUT"/*.pkg.tar.zst 2>/dev/null | head -1)
[ -n "$PKG" ] && ok "package file: $(basename "$PKG")" || { bad "package file exists"; exit 1; }
if grep -qE 'test result: FAILED' "$TMP/build.log"; then bad "cargo test inside makepkg check()"; else ok "cargo test inside makepkg check() passed"; fi
echo "---- namcap output"; sed -n '/---- namcap/,$p' "$TMP/build.log" | sed -E 's/\x1b\[[0-9;]*m//g' | head -40
if grep -E '^[a-z.-]+ (E|W): ' <(sed -n '/---- namcap/,$p' "$TMP/build.log") | grep -E ' E: ' >/dev/null; then bad "namcap reports no errors"; else ok "namcap reports no errors"; fi
cp "$OUT/.SRCINFO" packaging/arch/.SRCINFO 2>/dev/null && echo "updated packaging/arch/.SRCINFO"

banner "install the package with pacman into a clean CachyOS image"
mkdir -p "$TMP/rt" && cp "$OUT"/*.pkg.tar.zst "$TMP/rt/" && cp docker/cachyos/Dockerfile.runtime "$TMP/rt/Dockerfile"
docker build -q -t vt-cachyos-runtime "$TMP/rt" >/dev/null || { bad "runtime image build (pacman -U)"; exit 1; }
ok "pacman -U installed the package"

banner "installed files, user, units"
check_output "package ships binaries, units, sysusers, udev, modules-load, ufw, firewalld, docs, licenses" \
  'usr/bin/virtualthere$|usr/bin/virtualthere-server$|usr/lib/systemd/system/virtualthere-server.service|usr/lib/systemd/system/virtualthere-attach@.service|usr/lib/sysusers.d/virtualthere.conf|usr/lib/modules-load.d/virtualthere.conf|usr/lib/udev/rules.d/70-virtualthere.rules|etc/ufw/applications.d/virtualthere|usr/lib/firewalld/services/virtualthere.xml|etc/virtualthere/server.conf|etc/virtualthere/attach/|SETUP-cachyos.md|licenses/virtualthere-git/LICENSE-MIT|licenses/virtualthere-git/LICENSE-APACHE' -- \
  docker run --rm vt-cachyos-runtime sh -c 'pacman -Ql virtualthere-git'
check_output "pacman created user and group virtualthere (sysusers.d hook); no plugdev needed" \
  'virtualthere:x:[0-9]+|group virtualthere ok' -- \
  docker run --rm vt-cachyos-runtime sh -c 'getent passwd virtualthere; getent group virtualthere >/dev/null && echo "group virtualthere ok"; getent group plugdev && echo "plugdev exists (unexpected)" || echo "no plugdev group (as on CachyOS)"'
check_output "systemd-analyze verify accepts both units with the installed binaries" \
  'systemd-analyze verify: ok' -- \
  docker run --rm vt-cachyos-runtime sh -c 'systemd-analyze verify /usr/lib/systemd/system/virtualthere-server.service /usr/lib/systemd/system/virtualthere-attach@.service && echo "systemd-analyze verify: ok"'
check_output "udev rule is valid (udevadm verify)" 'udevadm verify: ok' -- \
  docker run --rm vt-cachyos-runtime sh -c 'udevadm verify --no-style /usr/lib/udev/rules.d/70-virtualthere.rules && echo "udevadm verify: ok"'
docker run --rm vt-cachyos-runtime systemd-analyze security --offline=true --no-pager /usr/lib/systemd/system/virtualthere-server.service 2>&1 | tail -3

# ------------------------------------------------------------------------------------ network
banner "server + client containers on network $NET"
docker network create "$NET" >/dev/null || { echo "cannot create network"; exit 1; }
# The server runs as the package's unprivileged user. --usb 045e:02fe is not plugged in: the server
# must keep running and keep serving the simulated devices.
docker run -d --name "$SRV" --network "$NET" --user virtualthere vt-cachyos-runtime \
  virtualthere-server --sim echo --sim gamepad --usb 045e:02fe >/dev/null || { echo "cannot start server"; exit 1; }
docker run -d --name "$CLI" --network "$NET" vt-cachyos-runtime sleep infinity >/dev/null || { echo "cannot start client"; exit 1; }
for _ in $(seq 1 50); do docker logs "$SRV" 2>&1 | grep -q 'listening on' && break; sleep 0.2; done
ip_of() { docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$1"; }
SERVER_IP=$(ip_of "$SRV"); CLIENT_IP=$(ip_of "$CLI")
printf 'server container: %s (name %s)\nclient container: %s (name %s)\n' "$SERVER_IP" "$SRV" "$CLIENT_IP" "$CLI"
[ -n "$SERVER_IP" ] && [ -n "$CLIENT_IP" ] && [ "$SERVER_IP" != "$CLIENT_IP" ] && ok "server and client have distinct IP addresses" || bad "server and client have distinct IP addresses"
docker exec "$CLI" sh -c 'echo "client is: $(sed -n s/^PRETTY_NAME=//p /etc/os-release)"; pacman -Q virtualthere-git usbip'
docker logs "$SRV" 2>&1 | sed -E 's/\x1b\[[0-9;]*m//g'

check_output "server keeps running with --usb 045e:02fe unplugged (waits for it)" \
  'is not connected; waiting for it to be plugged in|listening on' -- \
  docker logs "$SRV"
docker exec "$SRV" true 2>/dev/null && ok "server process still running" || bad "server process still running"

banner "client: virtualthere list / probe (CachyOS userspace client)"
check_output "list shows both simulated devices" '1-1: 1209:0001|1-2: 045e:02fe|sim/echo|sim/gamepad' -- \
  docker exec "$CLI" virtualthere list -r "$SRV"
check_output "echo probe: 4 KiB buffer verified byte-for-byte" \
  'VT-SIM-ECHO|4096 bytes OUT -> IN, byte-for-byte match|PROBE OK \(1-1\)' -- \
  docker exec "$CLI" virtualthere probe -r "$SRV" -b 1-1
check_output "gamepad probe: reports read, rumble round trip verified" \
  'Xbox Wireless Adapter for Windows|input reports, counters contiguous|rumble packets echoed intact; round trip min .* avg .* max|PROBE OK \(1-2\)' -- \
  docker exec "$CLI" virtualthere probe -r "$SRV" -b 1-2
if docker exec "$CLI" virtualthere probe -r "$SRV" -b 9-9 >/dev/null 2>&1; then bad "probe of unknown busid exits nonzero"; else ok "probe of unknown busid exits nonzero"; fi

banner "client: stock CachyOS usbip (interoperability)"
check_output "stock usbip $(docker exec "$CLI" pacman -Q usbip | cut -d' ' -f2) lists our devices" \
  '1-1: .*1209:0001|1-2: .*045e:02fe|sim/gamepad' -- \
  docker exec "$CLI" usbip list -r "$SRV"

banner "client: watch/attach without vhci_hcd fail with a clear error; doctor runs unprivileged"
out=$(docker exec "$CLI" virtualthere watch -r "$SRV" -b 1-1 2>&1); rc=$?
printf '%s\n' "$out"
if [ "$rc" -ne 0 ] && grep -q 'vhci_hcd kernel module is not loaded' <<<"$out"; then ok "watch without vhci_hcd exits nonzero with a clear message"; else bad "watch without vhci_hcd exits nonzero with a clear message"; fi
out=$(docker exec -u nobody "$CLI" virtualthere doctor --role both -r "$SRV" 2>&1); rc=$?
printf '%s\n' "$out"
grep -q 'CachyOS, kernel' <<<"$out" && ok "doctor recognises CachyOS" || bad "doctor recognises CachyOS"
grep -q 'udev rule installed (/usr/lib/udev/rules.d/70-virtualthere.rules)' <<<"$out" && ok "doctor sees the packaged udev rule" || bad "doctor sees the packaged udev rule"
grep -q 'group `virtualthere` exists' <<<"$out" && ok "doctor sees the virtualthere group" || bad "doctor sees the virtualthere group"
grep -q "server $SRV:3240 answers and exports 2 device" <<<"$out" && ok "doctor -r checks the server" || bad "doctor -r checks the server"
grep -q 'vhci-hcd' <<<"$out" && ok "doctor reports the missing vhci_hcd of this container's host kernel" || bad "doctor reports vhci_hcd state"
[ "$rc" -le 1 ] && ok "doctor ran as user nobody (no root needed), exit $rc" || bad "doctor exit code"

banner "server log: traffic really crossed the network"
SERVER_LOG=$(docker logs "$SRV" 2>&1 | sed -E 's/\x1b\[[0-9;]*m//g')
grep -E 'attached by|detached from|waiting' <<<"$SERVER_LOG"
grep -q "attached by $CLIENT_IP:" <<<"$SERVER_LOG" && ok "server saw imports from the client container's IP ($CLIENT_IP)" || bad "server saw imports from the client container's IP ($CLIENT_IP)"

banner "summary"
printf 'passed: %d  failed: %d\n' "$PASS" "$FAIL"
if [ "$FAIL" -ne 0 ]; then
  printf 'FAILED CHECKS:\n'
  printf '  - %s\n' "${FAILED[@]}"
  exit 1
fi
echo "ALL CHECKS PASSED"
