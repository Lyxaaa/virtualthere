#!/usr/bin/env bash
# Real-kernel client test: a stock Debian Linux kernel (booted in QEMU inside a container) imports
# VirtualThere's simulated devices with the stock `usbip attach`, and its own class drivers move
# data through the server:
#   - cdc-acm : cdc_acm creates /dev/ttyACM0; 64 KiB written to it must come back byte for byte
#   - xbox360 : xpad creates an evdev node; A presses and stick motion arrive, rumble is sent back
# Exits 0 only if both guest tests pass AND the server log shows each import came from the IP of
# the client container (so the traffic really crossed the Docker network).
#
# KERNEL=cachyos runs the CachyOS kernel variant instead (scripts/kernel-e2e-cachyos.sh).
#
# Needs only Docker (no KVM, no privileges). Takes a few minutes: the guest runs under TCG.
# KEEP=1 leaves the server container and network behind.
set -uo pipefail
cd "$(dirname "$0")/.."

# KERNEL=cachyos (environment or argument) runs the same kind of test with the real CachyOS
# kernels instead of Debian's: see scripts/kernel-e2e-cachyos.sh.
for arg in "$@"; do case $arg in KERNEL=*) KERNEL=${arg#KERNEL=} ;; esac; done
case "${KERNEL:-debian}" in
  debian) ;;
  cachyos) exec "$(dirname "$0")/kernel-e2e-cachyos.sh" ;;
  *) echo "unknown KERNEL=$KERNEL (debian or cachyos)"; exit 2 ;;
esac

SUFFIX=$$
NET="vt-kernel-net-$SUFFIX"
SRV="vt-srv-$SUFFIX"
PASS=0
FAIL=0
FAILED=()
TMP=$(mktemp -d)

banner() { printf '\n==== %s ====\n' "$*"; }
ok() { PASS=$((PASS + 1)); printf 'PASS  %s\n' "$*"; }
bad() { FAIL=$((FAIL + 1)); FAILED+=("$*"); printf 'FAIL  %s\n' "$*"; }

cleanup() {
  docker rm -f "$SRV" "vt-kc-acm-$SUFFIX" "vt-kc-xbox360-$SUFFIX" >/dev/null 2>&1
  if [ "${KEEP:-0}" = 1 ]; then
    echo "KEEP=1: network $NET left in place (server container removed)"
  else
    docker network rm "$NET" >/dev/null 2>&1
  fi
  rm -rf "$TMP"
}
trap cleanup EXIT

command -v docker >/dev/null || { echo "docker not found"; exit 2; }

banner "build images"
docker build -q -t virtualthere:demo -f docker/Dockerfile . >/dev/null || { echo "server image build failed"; exit 1; }
echo "built virtualthere:demo (server)"
docker build -q -t vt-kernel-client tests/kernel-client >/dev/null || { echo "kernel client image build failed"; exit 1; }
echo "built vt-kernel-client (Debian kernel + usbip + vt-guest-test)"

banner "start server: --sim cdc-acm --sim xbox360 on network $NET"
docker network create "$NET" >/dev/null || { echo "cannot create network"; exit 1; }
docker run -d --name "$SRV" --network "$NET" --entrypoint virtualthere-server virtualthere:demo \
  --sim cdc-acm --sim xbox360 >/dev/null || { echo "cannot start server"; exit 1; }
for _ in $(seq 1 50); do
  docker logs "$SRV" 2>&1 | grep -q 'listening on' && break
  sleep 0.2
done
SERVER_IP=$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$SRV")
echo "server container: $SERVER_IP (name $SRV)"
docker logs "$SRV" 2>&1 | grep -E 'exporting|listening' | sed 's/^[^ ]* *//'

# run_guest NAME BUSID TEST
# Boots the kernel client for one device; sets CLIENT_IP_<NAME> and leaves the guest output in
# $TMP/<NAME>.log. Returns nonzero if the guest did not print the PASS marker.
run_guest() {
  local name=$1 busid=$2 test=$3 cname="vt-kc-$1-$SUFFIX" ip rc
  docker run -d --name "$cname" --network "$NET" vt-kernel-client "$SRV" "$busid" "$test" >/dev/null || return 1
  ip=$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$cname")
  printf 'client container for %s: %s (kernel guest NATs through it)\n' "$name" "$ip"
  printf '%s' "$ip" >"$TMP/$name.ip"
  rc=$(timeout 480 docker wait "$cname" || echo timeout)
  docker logs "$cname" >"$TMP/$name.log" 2>&1
  docker rm -f "$cname" >/dev/null 2>&1
  [ "$rc" = timeout ] && { echo "guest timed out"; return 1; }
  return 0
}

show_guest() { sed -n '/=== GUEST: kernel log/,$p' "$TMP/$1.log" | grep -v -E 'vhci_hcd|usb usb|hub [0-9]+-0' ; }

# ---------------------------------------------------------------------------------- cdc-acm
banner "kernel client 1: usbip attach -b 1-1 (cdc-acm) + cdc_acm loopback test"
if run_guest acm 1-1 acm; then
  show_guest acm
  if grep -q '^VT-GUEST-TEST PASS acm' "$TMP/acm.log"; then ok "acm: guest test passed (64 KiB through /dev/ttyACM0, byte-for-byte)"; else bad "acm: guest test passed"; fi
  grep -q 'ttyACM0: USB ACM device' "$TMP/acm.log" && ok "acm: kernel cdc_acm bound and created ttyACM0" || bad "acm: kernel cdc_acm bound and created ttyACM0"
else
  bad "acm: guest ran"
fi

# ---------------------------------------------------------------------------------- xbox360
banner "kernel client 2: usbip attach -b 1-2 (xbox360) + xpad evdev/rumble test"
if run_guest xbox360 1-2 xbox360; then
  show_guest xbox360
  if grep -q '^VT-GUEST-TEST PASS xbox360' "$TMP/xbox360.log"; then ok "xbox360: guest test passed (A press/release, ABS_X sweep, rumble sent)"; else bad "xbox360: guest test passed"; fi
  grep -q 'Microsoft X-Box 360 pad' "$TMP/xbox360.log" && ok "xbox360: kernel xpad bound (Microsoft X-Box 360 pad)" || bad "xbox360: kernel xpad bound (Microsoft X-Box 360 pad)"
else
  bad "xbox360: guest ran"
fi

# ---------------------------------------------------------------------------------- server log
banner "server log"
SERVER_LOG=$(docker logs "$SRV" 2>&1 | sed -E 's/\x1b\[[0-9;]*m//g')
grep -E 'attached by|detached from|SET_LINE_CODING|SET_CONTROL_LINE_STATE|OUT led|OUT rumble' <<<"$SERVER_LOG"
ACM_IP=$(cat "$TMP/acm.ip" 2>/dev/null)
XBOX_IP=$(cat "$TMP/xbox360.ip" 2>/dev/null)
if [ -n "$ACM_IP" ] && [ -n "$XBOX_IP" ] && [ "$ACM_IP" != "$SERVER_IP" ] && [ "$XBOX_IP" != "$SERVER_IP" ]; then
  ok "client containers ($ACM_IP, $XBOX_IP) differ from the server ($SERVER_IP)"
else
  bad "client containers differ from the server ($SERVER_IP)"
fi
if [ -n "$ACM_IP" ] && grep -q "1-1 attached by $ACM_IP:" <<<"$SERVER_LOG"; then ok "server saw 1-1 (cdc-acm) imported from client container $ACM_IP"; else bad "server saw 1-1 (cdc-acm) imported from client container ${ACM_IP:-?}"; fi
if [ -n "$XBOX_IP" ] && grep -q "1-2 attached by $XBOX_IP:" <<<"$SERVER_LOG"; then ok "server saw 1-2 (xbox360) imported from client container $XBOX_IP"; else bad "server saw 1-2 (xbox360) imported from client container ${XBOX_IP:-?}"; fi
grep -q 'cdc-acm 1-1: SET_LINE_CODING' <<<"$SERVER_LOG" && grep -q 'cdc-acm 1-1: SET_CONTROL_LINE_STATE' <<<"$SERVER_LOG" \
  && ok "server received the kernel's CDC class requests (SET_LINE_CODING, SET_CONTROL_LINE_STATE)" \
  || bad "server received the kernel's CDC class requests"
grep -q 'xbox360 1-2: OUT led pattern' <<<"$SERVER_LOG" && ok "server received xpad's LED packet" || bad "server received xpad's LED packet"
grep -qE 'xbox360 1-2: OUT rumble strong=[1-9][0-9]* weak=[1-9][0-9]*' <<<"$SERVER_LOG" \
  && ok "server received the rumble OUT packet (non-zero motors) sent via EVIOCSFF" \
  || bad "server received the rumble OUT packet"

banner "summary"
printf 'passed: %d  failed: %d\n' "$PASS" "$FAIL"
if [ "$FAIL" -ne 0 ]; then
  printf 'FAILED CHECKS:\n'
  printf '  - %s\n' "${FAILED[@]}"
  for n in acm xbox360; do [ -f "$TMP/$n.log" ] && { echo "---- full guest log: $n ----"; cat "$TMP/$n.log"; }; done
  exit 1
fi
echo "ALL CHECKS PASSED"
