#!/usr/bin/env bash
# Fail when a package exceeds the 200 MB footprint budget (DEVELOPMENT.md hard constraint).
#   scripts/check_size.sh <file-or-dir>...
set -euo pipefail
LIMIT=$((200 * 1024 * 1024))
status=0
for p in "$@"; do
  if [ -d "$p" ]; then
    bytes=$(find "$p" -type f -exec cat {} + | wc -c | tr -d ' ')
  else
    bytes=$(wc -c < "$p" | tr -d ' ')
  fi
  mb=$(awk "BEGIN { printf \"%.1f\", $bytes / 1048576 }")
  if [ "$bytes" -gt "$LIMIT" ]; then
    echo "✗ $p is $mb MB (limit 200 MB)" >&2
    status=1
  else
    echo "✓ $p is $mb MB"
  fi
done
exit $status
