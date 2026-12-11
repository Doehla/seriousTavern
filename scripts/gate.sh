#!/usr/bin/env bash
# Flow-owned quality gate: runs `make check` and records the outcome.
#
# Invoked by the development flow (e.g. the /gate command), not at an
# agent's discretion. Exit code is the gate result; the last line of
# docs/tasks/gate.log is the authoritative status.
set -uo pipefail

# uv lives outside the default PATH in non-login shells.
export PATH="$HOME/.local/bin:$PATH"

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

LOG_DIR="docs/tasks"
LOG_FILE="$LOG_DIR/gate.log"
mkdir -p "$LOG_DIR"

STAMP="$(date '+%Y-%m-%d %H:%M:%S %z')"
echo "=== gate start $STAMP ===" >>"$LOG_FILE"

make check 2>&1 | tee -a "$LOG_FILE"
STATUS=${PIPESTATUS[0]}

if [ "$STATUS" -eq 0 ]; then
  echo "GATE PASS $STAMP (exit $STATUS)" | tee -a "$LOG_FILE"
else
  echo "GATE FAIL $STAMP (exit $STATUS)" | tee -a "$LOG_FILE"
fi

exit "$STATUS"