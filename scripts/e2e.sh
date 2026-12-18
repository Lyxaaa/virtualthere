#!/usr/bin/env bash
# End-to-end demo: a USB device used across two separate network hosts (two containers with their
# own IPs on a Docker bridge network). Builds the image, starts server + client, prints both IP
# addresses, lists and probes both simulated devices from the client container, runs the stock
# Linux `usbip list` against the server, and exits 0 only if every check passes.
#
# Set KEEP=1 to leave the containers running afterwards.
set -uo pipefail
cd "$(dirname "$0")/.."

COMPOSE=(docker compose -f docker/compose.yml --profile interop)
PASS=0
FAIL=0
FAILED=()

banner() { printf '\n==== %s ====\n' "$*"; }
ok() { PASS=$((PASS + 1)); printf 'PASS  %s\n' "$*"; }
bad() { FAIL=$((FAIL + 1)); FAILED+=("$*"); printf 'FAIL  %s\n' "$*"; }

# check_output NAME 'regex1|regex2' -- command...
# Runs the command, shows its output, and requires exit 0 and every regex to match somewhere.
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

teardown() { "${COMPOSE[@]}" down --volumes --remove-orphans >/dev/null 2>&1; }
cleanup() {
  if [ "${KEEP:-0}" = 1 ]; then
    echo "KEEP=1: containers left running; stop them with: docker compose -f docker/compose.yml --profile interop down"
  else
    teardown
  fi
}
trap cleanup EXIT

command -v docker >/dev/null || { echo "docker not found"; exit 2; }

banner "build image and start server + client"
teardown
if ! "${COMPOSE[@]}" build server; then echo "image build failed"; exit 1; fi
if ! "${COMPOSE[@]}" up -d --wait server client; then
  "${COMPOSE[@]}" logs server client
  echo "containers did not become healthy"
  exit 1
fi

ip_of() { docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$("${COMPOSE[@]}" ps -q "$1")"; }
SERVER_IP=$(ip_of server)
CLIENT_IP=$(ip_of client)

banner "hosts"
printf 'server container: %s  (service name: server)\n' "$SERVER_IP"
printf 'client container: %s  (service name: client)\n' "$CLIENT_IP"
if [ -n "$SERVER_IP" ] && [ -n "$CLIENT_IP" ] && [ "$SERVER_IP" != "$CLIENT_IP" ]; then
  ok "server and client have distinct IP addresses"
else
  bad "server and client have distinct IP addresses"
fi
"${COMPOSE[@]}" exec -T client sh -c 'echo "client resolves server as: $(getent hosts server)"; echo "client runs as: $(id)"'

banner "client container: virtualthere list -r server"
check_output "client lists both simulated devices" \
  '1-1: 1209:0001|1-2: 045e:02fe|sim/echo|sim/gamepad' -- \
  "${COMPOSE[@]}" exec -T client virtualthere list -r server

banner "client container: virtualthere probe -r server -b 1-1 (echo device)"
check_output "echo probe: 4 KiB random buffer verified byte-for-byte" \
  'VT-SIM-ECHO|4096 bytes OUT -> IN, byte-for-byte match|PROBE OK \(1-1\)' -- \
  "${COMPOSE[@]}" exec -T client virtualthere probe -r server -b 1-1

banner "client container: virtualthere probe -r server -b 1-2 (Xbox-style gamepad device)"
check_output "gamepad probe: reports read, rumble round trip verified" \
  'Xbox Wireless Adapter for Windows|input reports, counters contiguous|rumble packets echoed intact; round trip min .* avg .* max|PROBE OK \(1-2\)' -- \
  "${COMPOSE[@]}" exec -T client virtualthere probe -r server -b 1-2

banner "client container: unknown busid must fail"
if "${COMPOSE[@]}" exec -T client virtualthere probe -r server -b 9-9; then
  bad "probe of unknown busid exits nonzero"
else
  ok "probe of unknown busid exits nonzero"
fi

banner "stock distribution image: apt install usbip && usbip list -r server"
check_output "stock usbip lists our devices (interoperability)" \
  '1-1: .*1209:0001|1-2: .*045e:02fe|sim/gamepad' -- \
  "${COMPOSE[@]}" run --rm -T usbip-stock

banner "server log: traffic really crossed the network"
SERVER_LOG=$("${COMPOSE[@]}" logs --no-color server 2>&1)
printf '%s\n' "$SERVER_LOG" | grep -E 'attached by|detached from|listening|exporting' | sed 's/^[^|]*| //'
if grep -q "attached by $CLIENT_IP:" <<<"$SERVER_LOG"; then
  ok "server saw imports from the client container's IP ($CLIENT_IP)"
else
  bad "server saw imports from the client container's IP ($CLIENT_IP)"
fi

banner "summary"
printf 'passed: %d  failed: %d\n' "$PASS" "$FAIL"
if [ "$FAIL" -ne 0 ]; then
  printf 'FAILED CHECKS:\n'
  printf '  - %s\n' "${FAILED[@]}"
  exit 1
fi
echo "ALL CHECKS PASSED"
