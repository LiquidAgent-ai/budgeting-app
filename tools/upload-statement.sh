#!/usr/bin/env bash
# Upload one bank/card export to a running Anchored server.
# Usage: tools/upload-statement.sh "Account Name" path/to/export.csv
set -euo pipefail

if [ "$#" -ne 2 ]; then
  echo "Usage: $0 \"Account Name\" path/to/export.csv" >&2
  exit 1
fi

ACCOUNT="$1"
FILE="$2"
BASE="${ANCHORED_URL:-http://127.0.0.1:3000}"

if [ ! -f "$FILE" ]; then
  echo "File not found: $FILE" >&2
  exit 1
fi

curl -fsS \
  -F "account_name=${ACCOUNT}" \
  -F "file=@${FILE}" \
  "${BASE}/api/import"
echo
