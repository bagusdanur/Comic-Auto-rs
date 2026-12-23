# Ryukomik Comic-Auto (Full-Rust Single Binary)

Rebuild penuh sistem **Comic-Auto** (OCR, Translasi LLM, Surface Analysis, Cleaning & LaMa ONNX Inpainting, Typesetting v5, Branding/Logo Stamp, WebP/ZIP Export, REST API port `3210`, Background Worker, dan **Web App Dashboard UI**) ke dalam **1 binary Rust tunggal** (`comic-auto`).

## Keunggulan dibanding Arsitektur Lama (Python + Node + 4 PM2)
- **Zero subprocess per halaman**: seluruh tahap (OCR → Group → Translate → Surface → Clean/LaMa → Typeset v5 → Branding → QC → Export) berjalan langsung di memori tanpa decode/encode PNG 6×.
- **Zero sidecar Python / Node.js**: menggantikan `ryukomik-xianscan-ml`, `ryukomik-translator-api`, `ryukomik-translator-worker`, dan `ryukomik-memory-worker` sekaligus.
- **Idle RAM rendah (~30–50 MB)**: sesi ONNX (`PP-OCR` & `lama.onnx`) dimuat lazy saat dibutuhkan dan dilepas otomatis setelah idle (`MODEL_IDLE_UNLOAD_SECONDS=180`).
- **Hemat >2 GB disk**: tidak perlu `.venv` (1.4 GB), venv XianScan kedua, maupun `node_modules`.
- **100% kompatibel** dengan skema SQLite `data/translator.sqlite3` dan seluruh endpoint REST `/api/*` produksi, ditambah **Web App UI terintegrasi** di `http://127.0.0.1:3210/`.

## Struktur Workspace
- `crates/comic-core` — Domain types, skema SQLite 100% kompatibel, queue ordering, resource guard (RAM/CPU/disk), dan lossless webtoon joiner (`raw_join`).
- `crates/comic-ocr` — Inferensi ONNX Runtime (`ort`) DBNet + CTC recognizer (`PP-OCRv4/v5`), webtoon tiling + tail folding, containment dedup, tight-crop retry, dan reading-order grouping (`ROW_BUCKET=12`).
- `crates/comic-translate` — Client async (`9router`, `deepseek`, `gemini`, `openai-compatible`), fallback model chain, exponential backoff anti-429/503, prompt kosakata Bahasa Indonesia natural, glossary, chapter context per chunk, language memory, dan pronoun policy.
- `crates/comic-clean` — Klasifikasi surface (light/dark/gradient enclosed bubble, artwork, source credit), guarded flood-fill anti-bocor garis bubble, glyph-only mask + filter `elongated_line`, dan `lama.onnx` in-process dengan exact-mask compositor.
- `crates/comic-typeset` — Typeset v5 (`ab_glyph`, `CC Wild Words Roman`, 5% line spacing, NaN-safe plateau vertical-band centering, warna & pastel-halo sumber, hard-clip bubble, `UNFIT_SOURCE_RESTORED`, dan live single-region re-render).
- `crates/comic-branding` — Credit guard (termasuk perbaikan false-positive `EvaScans`), penghapus scanlator pill, `logo_stamp` Ryukomik, validasi Quality V2, preview JPEG, dan exporter WebP/ZIP (auto-split >15.000 px).
- `crates/comic-app` — Single binary `comic-auto` (CLI + Axum REST API + Background Worker + Embedded Web App UI).

## Penggunaan
```bash
# Build release binary
cargo build --release

# Jalankan Web App UI + REST API (port 3210) + Background Worker
./target/release/comic-auto serve --host 127.0.0.1 --port 3210

# Translasi 1 halaman dari CLI
./target/release/comic-auto translate input.png output.png --provider 9router

# Benchmark in-memory (800x6000 webtoon strip)
./target/release/comic-auto benchmark

# Cek status DB SQLite
./target/release/comic-auto db status
```

## Model ONNX
Letakkan model ONNX di folder `models/`:
- `models/ctd-int8.onnx` (atau `models/comic-text-detector.onnx`) — **Comic Text Detector ONNX** (`dmMaze/comic-text-detector`, versi INT8 `39 MB` direkomendasikan untuk VPS CPU; blok dialog + pixel text mask untuk mode `hybrid` / `ctd`, auto-fallback ke `det.onnx`, diatur via `OCR_DETECTOR_MODE=auto|hybrid|ppocr|ctd` atau Dashboard Settings)
- `models/migan_pipeline_v2.onnx` — **MI-GAN 512 ONNX** (`27 MB`, MIT, 8–10× lebih cepat & hemat RAM di CPU dibanding LaMa; auto-fallback ke `lama.onnx`, diatur via `INPAINT_BACKEND=auto|migan|lama` atau Dashboard Settings)
- `models/lama.onnx` — LaMa ONNX fallback/heavy mode (`LAMA_MODEL_PATH`)
- `models/ocr/det.onnx` — PP-OCR DBNet ONNX fallback
- `models/ocr/rec.onnx` — PP-OCR Rec ONNX
- `models/ocr/dict.txt` — kamus karakter model rec
