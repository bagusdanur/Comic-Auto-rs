#!/usr/bin/env bash
# Zero-data-loss migration script from legacy Python/Node Comic-auto (4 PM2 apps)
# to single-binary Rust `comic-auto` (1 PM2 app) on VPS.
#
# Usage (from this VM or build host):
#   VPS_SSH="ssh -p 2222 user@host" ./deploy/migrate-vps.sh
#
# Safety guarantees:
# - Backs up `translator.sqlite3` before touching anything.
# - Leaves legacy `/data/workspace/Comic-auto` intact for instant 1-command rollback.
# - Reuses existing DB, jobs, and `.env.9router` / `.api-token` seamlessly.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BINARY="${ROOT_DIR}/target/release/comic-auto"
TARGET_DIR="/data/workspace/Comic-auto-rs"
LEGACY_DIR="/data/workspace/Comic-auto"
SSH_PORT="${VPS_PORT:-2222}"
SSH_HOST="${VPS_HOST:?Set VPS_HOST, e.g. user@ssh.instabox.sh}"

if [[ ! -x "${BINARY}" ]]; then
  echo "Release binary not found at ${BINARY}. Run: cargo build --release" >&2
  exit 1
fi

echo "[1/5] Preparing ${TARGET_DIR} and backing up SQLite DB on VPS..."
ssh -p "${SSH_PORT}" "${SSH_HOST}" "
  mkdir -p ${TARGET_DIR}/models/ocr ${LEGACY_DIR}/data/backup
  if [ -f ${LEGACY_DIR}/data/translator.sqlite3 ]; then
    cp -a ${LEGACY_DIR}/data/translator.sqlite3 ${LEGACY_DIR}/data/backup/translator-pre-rust-\$(date +%s).sqlite3
  fi
  # Symlink existing models on VPS to avoid duplicating 227 MB on disk
  ln -sf ${LEGACY_DIR}/vendor/xianscan/ml/models/lama.onnx ${TARGET_DIR}/models/lama.onnx
  ln -sf ${LEGACY_DIR}/vendor/xianscan/ml/.venv/lib/python3.11/site-packages/rapidocr/models/PP-OCRv6_det_small.onnx ${TARGET_DIR}/models/ocr/det.onnx
  ln -sf ${LEGACY_DIR}/vendor/xianscan/ml/.venv/lib/python3.11/site-packages/rapidocr/models/PP-OCRv6_rec_small.onnx ${TARGET_DIR}/models/ocr/rec.onnx
  if [ -f ${LEGACY_DIR}/.env.9router ]; then ln -sf ${LEGACY_DIR}/.env.9router ${TARGET_DIR}/.env.9router; fi
  if [ -f ${LEGACY_DIR}/.api-token ]; then ln -sf ${LEGACY_DIR}/.api-token ${TARGET_DIR}/.api-token; fi
"

echo "[2/5] Uploading Rust binary, dict.txt, assets, and PM2 config..."
scp -P "${SSH_PORT}" "${BINARY}" "${SSH_HOST}:${TARGET_DIR}/comic-auto"
scp -P "${SSH_PORT}" "${ROOT_DIR}/models/ocr/dict.txt" "${SSH_HOST}:${TARGET_DIR}/models/ocr/dict.txt"
scp -P "${SSH_PORT}" "${ROOT_DIR}/deploy/ecosystem.rust.config.cjs" "${SSH_HOST}:${TARGET_DIR}/ecosystem.rust.config.cjs"
scp -P "${SSH_PORT}" -r "${ROOT_DIR}/assets" "${SSH_HOST}:${TARGET_DIR}/"

echo "[3/5] Checking for any active PROCESSING jobs before cutover..."
ssh -p "${SSH_PORT}" "${SSH_HOST}" "
  RUNNING=\$(${LEGACY_DIR}/.venv/bin/python -c \"import sqlite3; c=sqlite3.connect('${LEGACY_DIR}/data/translator.sqlite3'); print(c.execute(\\\"select count(*) from jobs where status='PROCESSING'\\\").fetchone()[0])\")
  if [ \"\${RUNNING}\" != \"0\" ]; then
    echo \"ABORT: \${RUNNING} job(s) currently PROCESSING. Wait for completion before cutover.\" >&2
    exit 1
  fi
"

echo "[4/5] Stopping 4 legacy PM2 processes and starting 1 Rust process..."
ssh -p "${SSH_PORT}" "${SSH_HOST}" "
  export PATH=\"\$HOME/.npm-global/bin:\$HOME/.local/bin:\$PATH\"
  pm2 stop ryukomik-xianscan-ml ryukomik-translator-api ryukomik-translator-worker ryukomik-memory-worker || true
  chmod +x ${TARGET_DIR}/comic-auto
  pm2 start ${TARGET_DIR}/ecosystem.rust.config.cjs --update-env
  pm2 save
"

echo "[5/5] Verifying live health endpoint..."
ssh -p "${SSH_PORT}" "${SSH_HOST}" "
  sleep 2
  curl -sf http://127.0.0.1:3210/health
  echo
  echo 'Migration complete! Rollback command if ever needed:'
  echo '  pm2 stop ryukomik-comic-auto-rs && pm2 start ryukomik-xianscan-ml ryukomik-translator-api ryukomik-translator-worker ryukomik-memory-worker'
"
