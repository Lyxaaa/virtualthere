#!/usr/bin/env bash
# Real CachyOS kernel client test: the actual linux-cachyos (7.3.9) and linux-cachyos-lts
# (6.18.68) kernels boot in QEMU (TCG, no KVM or privileges needed) with their own modules
# (vhci-hcd, usbip-core, cdc-acm, xpad, ...), CachyOS userspace and the virtualthere binaries
# built with pacman's Rust. Per kernel the guest
#   - attaches the simulated devices with VirtualThere's `virtualthere attach` (vhci-hcd is not
#     loaded at that point: attach must modprobe it) and checks that stock `usbip port` shows them,
#   - attaches them with CachyOS's stock `usbip attach`,
#   - runs the cdc_acm 64 KiB loopback and the xpad button/rumble checks through each of them,
#   - runs `virtualthere watch`: this script restarts the server container mid-test and the guest
#     must see the device drop and come back, pass the loopback again, and exit 0 on SIGTERM.
# Exits 0 only if everything passes for every kernel.
#
#   scripts/kernel-e2e.sh KERNEL=cachyos   (same thing)
#   KERNELS="linux-cachyos" scripts/kernel-e2e-cachyos.sh   only the default kernel
#   KEEP=1 leaves the server container and network behind.
set -uo pipefail
cd "$(dirname "$0")/.."

KERNELS=${KERNELS:-"linux-cachyos linux-cachyos-lts"}
SUFFIX=$$
NET="vt-kernel-net-cachyos-$SUFFIX"
SRV="vt-srv-cachyos-$SUFFIX"
IMG=vt-kernel-client-cachyos
TMP=$(mktemp -d)
PASS=0
FAIL=0
FAILED=()

banner() { printf '\n==== %s ====\n' "$*"; }
ok() { PASS=$((PASS + 1)); printf 'PASS  %s\n' "$*"; }
bad() { FAIL=$((FAIL + 1)); FAILED+=("$*"); printf 'FAIL  %s\n' "$*"; }

cleanup() {
  for k in $KERNELS; do docker rm -f "vt-kc-$k-$SUFFIX" >/dev/null 2>&1; done
  docker rm -f "$SRV" >/dev/null 2>&1
  if [ "${KEEP:-0}" = 1 ]; then echo "KEEP=1: network $NET left in place"; else docker network rm "$NET" >/dev/null 2>&1; fi
  rm -rf "$TMP"
}
trap cleanup EXIT

command -v docker >/dev/null || { echo "docker not found"; exit 2; }

banner "build image (CachyOS userspace, pacman's rust, kernels: $KERNELS)"
docker build -q -t "$IMG" -f tests/kernel-client/Dockerfile.cachyos . >/dev/null || { echo "image build failed"; exit 1; }
echo "built $IMG"
docker run --rm --entrypoint sh "$IMG" -c 'for k in '"$KERNELS"'; do echo "$k: $(ls /opt/kernels/$k/usr/lib/modules)"; done; usbip version; virtualthere --version; virtualthere-server --version'

banner "start server (CachyOS build of virtualthere-server): --sim cdc-acm --sim xbox360 --sim gamepad on $NET"
docker network create "$NET" >/dev/null || { echo "cannot create network"; exit 1; }
docker run -d --name "$SRV" --network "$NET" --entrypoint virtualthere-server "$IMG" --sim cdc-acm --sim xbox360 --sim gamepad >/dev/null \
  || { echo "cannot start server"; exit 1; }
wait_listening() { for _ in $(seq 1 100); do docker logs "$SRV" 2>&1 | grep -c 'listening on' | grep -qx "$1" && return 0; sleep 0.2; done; return 1; }
wait_listening 1 || { echo "server did not start"; docker logs "$SRV"; exit 1; }
SERVER_IP=$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$SRV")
echo "server container: $SERVER_IP (name $SRV)"

# run_guest KERNEL: boots the guest, restarts the server once the guest asks for it (it prints
# "VT-PHASE watch ready-for-restart"), leaves the console output in $TMP/<kernel>.log.
run_guest() {
  local k=$1 cname="vt-kc-$1-$SUFFIX" ip restarted=0 waited=0
  docker run -d --name "$cname" --network "$NET" "$IMG" "$k" "$SRV" 1-1 1-2 1-3 >/dev/null || return 1
  ip=$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$cname")
  printf 'client container for %s: %s (kernel guest NATs through it)\n' "$k" "$ip"
  printf '%s' "$ip" >"$TMP/$k.ip"
  while [ "$(docker inspect -f '{{.State.Running}}' "$cname" 2>/dev/null)" = true ]; do
    if [ $restarted -eq 0 ] && docker logs "$cname" 2>&1 | grep -q 'VT-PHASE watch ready-for-restart'; then
      echo "guest is attached through watch: restarting the server container now"
      docker restart -t 2 "$SRV" >/dev/null && restarted=1
    fi
    sleep 2; waited=$((waited + 2))
    [ $waited -gt 1500 ] && { echo "guest timed out"; docker logs "$cname" >"$TMP/$k.log" 2>&1; return 1; }
  done
  # the firmware/console prints terminal reset sequences: drop them
  docker logs "$cname" 2>&1 | sed -E 's/\x1bc//g; s/\x1b\[[0-9;?]*[a-zA-Z]//g' >"$TMP/$k.log"
  docker rm -f "$cname" >/dev/null 2>&1
  [ $restarted -eq 1 ] && echo "server was restarted once during the watch phase"
  return 0
}

for K in $KERNELS; do
  banner "kernel $K: ours (attach), stock usbip, watch with server restart"
  START=$(date +%s)
  if ! run_guest "$K"; then bad "$K: guest ran"; continue; fi
  LOG="$TMP/$K.log"
  sed -n '/=== GUEST: kernel /,$p' "$LOG" | grep -v -E '^(host container|server .* resolves)' | grep -v -E 'vhci_hcd|usb usb|hub [0-9]+-0'
  printf 'guest run took %ds\n' $(( $(date +%s) - START ))

  grep -qE "=== GUEST: kernel [0-9.]+-[0-9]+-${K#linux-}" "$LOG" && ok "$K: booted the real CachyOS kernel ($(sed -n 's/.*=== GUEST: kernel \([0-9][^ ]*\).*/\1/p' "$LOG" | head -1))" || bad "$K: booted the real CachyOS kernel"
  grep -q 'VT-PHASE vhci_hcd not loaded yet' "$LOG" && grep -q 'VT-PHASE vhci_hcd loaded by virtualthere (modprobe)' "$LOG" \
    && ok "$K: virtualthere attach loaded vhci-hcd with modprobe" || bad "$K: virtualthere attach loaded vhci-hcd with modprobe"
  for t in acm xbox360; do
    grep -q "VT-PHASE ours-$t attached" "$LOG" && grep -q "VT-PHASE ours-$t usbip-port-record ok" "$LOG" \
      && ok "$K: virtualthere attach $t; stock 'usbip port' shows usbip://server/busid" || bad "$K: virtualthere attach $t; stock 'usbip port' shows it"
    grep -q "VT-PHASE ours-$t detached" "$LOG" && ok "$K: virtualthere detach $t" || bad "$K: virtualthere detach $t"
    grep -q "VT-PHASE stock-$t attached" "$LOG" && ok "$K: stock usbip attach $t" || bad "$K: stock usbip attach $t"
  done
  n=$(grep -c '^VT-GUEST-TEST PASS acm' "$LOG"); [ "$n" -eq 4 ] && ok "$K: cdc_acm 64 KiB loopback passed 4x (ours, stock, watch, watch after reattach)" || bad "$K: cdc_acm loopback passed 4x (got $n)"
  n=$(grep -c '^VT-GUEST-TEST PASS xbox360' "$LOG"); [ "$n" -eq 2 ] && ok "$K: xpad button/stick/rumble test passed 2x (ours, stock)" || bad "$K: xpad test passed 2x (got $n)"
  for p in 'doctor recognised CachyOS' 'doctor sees vhci_hcd loaded with 16 ports' 'doctor flags the adapter without a driver' 'doctor advises xone for' 'doctor exit status is nonzero'; do
    grep -q "VT-PHASE $p" "$LOG" && ok "$K: $p" || bad "$K: $p"
  done
  grep -q 'ttyACM0: USB ACM device' "$LOG" && ok "$K: kernel cdc_acm bound" || bad "$K: kernel cdc_acm bound"
  grep -q 'Microsoft X-Box 360 pad' "$LOG" && ok "$K: kernel xpad bound" || bad "$K: kernel xpad bound"
  for p in 'watch attached' 'watch dropped' 'watch reattached' 'watch sigterm exit=0' 'watch device gone after SIGTERM' 'watch all vhci ports free'; do
    grep -q "VT-PHASE $p" "$LOG" && ok "$K: $p" || bad "$K: $p"
  done
  grep -q 'VT-PHASE FAIL' "$LOG" && { bad "$K: no phase failures"; grep 'VT-PHASE FAIL' "$LOG"; }
  grep -q 'VT-GUEST ALL PASS' "$LOG" && ok "$K: guest reports ALL PASS" || bad "$K: guest reports ALL PASS"
done

banner "server log"
SERVER_LOG=$(docker logs "$SRV" 2>&1 | sed -E 's/\x1b\[[0-9;]*m//g')
grep -E 'attached by|detached from|listening on|SET_LINE_CODING|OUT led|OUT rumble' <<<"$SERVER_LOG" | head -60
for K in $KERNELS; do
  IP=$(cat "$TMP/$K.ip" 2>/dev/null)
  if [ -n "$IP" ] && [ "$IP" != "$SERVER_IP" ] && grep -q "1-1 attached by $IP:" <<<"$SERVER_LOG" && grep -q "1-2 attached by $IP:" <<<"$SERVER_LOG"; then
    ok "$K: server saw 1-1 and 1-2 imported from client container $IP"
  else bad "$K: server saw imports from client container ${IP:-?}"; fi
done
[ "$(grep -c 'listening on' <<<"$SERVER_LOG")" -ge 2 ] && ok "server was restarted during the test (listening on twice)" || bad "server was restarted during the test"
grep -q 'cdc-acm 1-1: SET_LINE_CODING' <<<"$SERVER_LOG" && grep -q 'cdc-acm 1-1: SET_CONTROL_LINE_STATE' <<<"$SERVER_LOG" \
  && ok "server received the kernel's CDC class requests" || bad "server received the kernel's CDC class requests"
grep -q 'xbox360 1-2: OUT led pattern' <<<"$SERVER_LOG" && ok "server received xpad's LED packet" || bad "server received xpad's LED packet"
grep -qE 'xbox360 1-2: OUT rumble strong=[1-9][0-9]* weak=[1-9][0-9]*' <<<"$SERVER_LOG" && ok "server received the rumble OUT packet" || bad "server received the rumble OUT packet"

banner "summary"
printf 'passed: %d  failed: %d\n' "$PASS" "$FAIL"
if [ "$FAIL" -ne 0 ]; then
  printf 'FAILED CHECKS:\n'
  printf '  - %s\n' "${FAILED[@]}"
  for K in $KERNELS; do [ -f "$TMP/$K.log" ] && { echo "---- full guest log: $K ----"; cat "$TMP/$K.log"; }; done
  exit 1
fi
echo "ALL CHECKS PASSED"
