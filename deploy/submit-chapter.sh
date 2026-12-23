#!/usr/bin/env bash
# Ryukomik Comic-Auto Rust — 1-Chapter = 1-Job Submit Helper (for Muse / CLI)
#
# Usage:
#   ./submit-chapter.sh "<Comic Title>" "<Chapter>" <folder_or_zip> [--wait]
#
# Example:
#   ./submit-chapter.sh "The Devil and the Ice Witch" "27" /data/workspace/downloader/downloads/the-devil-and-the-ice-witch/chapter-27 --wait
#
# IMPORTANT: Always send ALL pages of a chapter in ONE job (supports up to 256 MB).
# NEVER split a chapter into 4-page batches!

set -euo pipefail

if [ $# -lt 3 ]; then
  echo "Usage: $0 \"<Comic Title>\" \"<Chapter>\" <images_dir_or_zip> [--wait]" >&2
  exit 1
fi

TITLE="$1"
CHAPTER="$2"
SRC="$3"
WAIT="${4:-}"

ROOT="/data/workspace/Comic-auto-rs"
TOKEN=$(cat "$ROOT/.api-token")
API="http://127.0.0.1:3210/api"

ARGS=(
  -F "title=$TITLE"
  -F "chapter=$CHAPTER"
  -F "provider=9router"
  -F "rawMode=original"
)

if [ -d "$SRC" ]; then
  COUNT=0
  while IFS= read -r -d '' f; do
    ARGS+=(-F "files=@$f")
    COUNT=$((COUNT + 1))
  done < <(find "$SRC" -maxdepth 1 -type f \( -iname "*.png" -o -iname "*.jpg" -o -iname "*.jpeg" -o -iname "*.webp" -o -iname "*.avif" \) -print0 | sort -zV)
  if [ "$COUNT" -eq 0 ]; then
    echo "Error: no supported images found in $SRC" >&2
    exit 1
  fi
  echo "Submitting $COUNT pages as 1 full chapter job: \"$TITLE\" Ch. $CHAPTER"
elif [ -f "$SRC" ]; then
  ARGS+=(-F "files=@$SRC")
  echo "Submitting archive/file as 1 full chapter job: \"$TITLE\" Ch. $CHAPTER ($SRC)"
else
  echo "Error: path not found: $SRC" >&2
  exit 1
fi

RESP=$(curl -sS -X POST "$API/jobs" -H "Authorization: Bearer $TOKEN" "${ARGS[@]}")
JOB_ID=$(echo "$RESP" | python3 -c "import sys,json; d=json.load(sys.stdin); print(d.get('id',''))")
if [ -z "$JOB_ID" ]; then
  echo "Submit failed: $RESP" >&2
  exit 1
fi
echo "JOB_ID=$JOB_ID"

if [ "$WAIT" = "--wait" ]; then
  START=$(date +%s)
  while true; do
    sleep 5
    STAT=$(curl -sS -H "Authorization: Bearer $TOKEN" "$API/jobs/$JOB_ID")
    INFO=$(echo "$STAT" | python3 -c "import sys,json; d=json.load(sys.stdin); print(d.get('status',''), d.get('stage',''), round((d.get('progress') or 0)*100), d.get('error') or '')")
    ELAPSED=$(( $(date +%s) - START ))
    echo "[${ELAPSED}s] $INFO"
    ST=$(echo "$INFO" | awk '{print $1}')
    if [ "$ST" = "COMPLETED" ] || [ "$ST" = "REVIEW" ] || [ "$ST" = "FAILED" ] || [ "$ST" = "CANCELLED" ]; then
      echo "Output ZIP: $API/jobs/$JOB_ID/download"
      break
    fi
  done
fi
