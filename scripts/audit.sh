#!/usr/bin/env bash
set -euo pipefail

# Local test, diagnosis & security audit runner (run before pushing or releasing).
# Usage: ./scripts/audit.sh [--changed]

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

echo "==> 1/3 Running Rust unit tests..."
cargo test --locked --quiet

echo "==> 2/3 Running lite-audit security & privacy scan..."
if command -v npx >/dev/null 2>&1; then
  if [ "${1:-}" = "--changed" ]; then
    npx --yes lite-audit@latest --changed --fail-on high
  else
    npx --yes lite-audit@latest --fail-on high
  fi
else
  echo "  (npx not found — skipping lite-audit)"
fi

echo "==> 3/3 Checking for accidental local paths or tokens..."
if grep -rnE --exclude="audit.sh" "/Users/|Documents/Planner|sk-[A-Za-z0-9]{16}|ghp_[A-Za-z0-9]{20}|AIza[A-Za-z0-9_-]{20}" src macos scripts npm .github 2>/dev/null; then
  echo "ERROR: Potential secret or personal path detected above."
  exit 1
fi

echo "==> All local checks passed."
