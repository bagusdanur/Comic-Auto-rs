/**
 * Ryukomik Comic-Auto — Single-Binary Rust PM2 Configuration (Self-Contained)
 *
 * All data (SQLite DB, jobs, memory, incoming, models, .api-token, .env.9router)
 * lives inside /data/workspace/Comic-auto-rs with ZERO dependency on legacy Python/Node.
 */
const { readFileSync, existsSync } = require('node:fs');
const root = '/data/workspace/Comic-auto-rs';

const tokenFile = `${root}/.api-token`;
const apiToken = existsSync(tokenFile) ? readFileSync(tokenFile, 'utf8').trim() : '';

module.exports = {
  apps: [
    {
      name: 'ryukomik-comic-auto-rs',
      cwd: root,
      script: `${root}/comic-auto`,
      args: 'serve --host 127.0.0.1 --port 3210',
      interpreter: 'none',
      autorestart: true,
      max_memory_restart: '1800M',
      kill_timeout: 10000,
      env: {
        COMIC_AUTO_ROOT: root,
        RUST_LOG: 'comic_app=info,comic_ocr=info,comic_clean=info,comic_translate=info',
        TRANSLATOR_API_HOST: '127.0.0.1',
        TRANSLATOR_API_PORT: '3210',
        TRANSLATOR_API_TOKEN: apiToken,
        TRANSLATOR_DB: `${root}/data/translator.sqlite3`,
        TRANSLATOR_JOBS_DIR: `${root}/data/jobs`,
        TRANSLATOR_INCOMING_DIR: `${root}/data/incoming`,
        TRANSLATOR_MEMORY_DIR: `${root}/data/memory`,
        TRANSLATOR_MEMORY_ANALYSIS_DIR: `${root}/data/memory-analysis`,
        OCR_DET_MODEL: `${root}/models/ocr/det.onnx`,
        OCR_REC_MODEL: `${root}/models/ocr/rec.onnx`,
        OCR_DICT_PATH: `${root}/models/ocr/dict.txt`,
        LAMA_MODEL_PATH: `${root}/models/lama.onnx`,
        TRANSLATOR_MAX_CPU_THREADS: '2',
        MODEL_IDLE_UNLOAD_SECONDS: '180',
        TRANSLATOR_MIN_FREE_RAM_MB: '768',
        TRANSLATOR_MIN_FREE_DISK_MB: '1024',
        TRANSLATOR_PAUSE_LOAD_1M: '3.50',
        TRANSLATOR_POLL_INTERVAL_SECONDS: '3',
      },
    },
  ],
};
