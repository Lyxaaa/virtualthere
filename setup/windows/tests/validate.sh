#!/usr/bin/env bash
# Parse, lint (PSScriptAnalyzer incl. 5.1/7 syntax compatibility) and unit-test (Pester 5) the
# setup kit inside a PowerShell container. Needs Docker; nothing is installed on the host.
#   setup/windows/tests/validate.sh
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
docker run --rm -v "$ROOT":/w:ro -v "$ROOT/setup/windows/tests/validate.ps1":/validate.ps1:ro -w /w \
  mcr.microsoft.com/powershell:latest pwsh -NoProfile -File /validate.ps1
