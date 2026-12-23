# Ryukomik Comic-Auto Rust — Production Handoff (for Muse & Automation)

Sistem Comic-Auto sudah dimigrasi penuh ke **single-binary Rust + embedded SvelteKit Web App** di `/data/workspace/Comic-auto-rs`.
Proses lama Python/Node (`/data/workspace/Comic-auto`) sudah dihapus.

## Service & Lokasi
- **Root dir**: `/data/workspace/Comic-auto-rs`
- **PM2 process**: `ryukomik-comic-auto-rs` (single process, port `127.0.0.1:3210`, idle ~20 MB RAM)
- **Database**: `/data/workspace/Comic-auto-rs/data/translator.sqlite3`
- **Jobs & Output**: `/data/workspace/Comic-auto-rs/data/jobs`
- **Per-Comic Memory & Glossary**: `/data/workspace/Comic-auto-rs/data/memory`
- **Auth Token**: `/data/workspace/Comic-auto-rs/.api-token` (jangan dicetak ke log/chat)
- **9Router Config**: `/data/workspace/Comic-auto-rs/.env.9router`

## ATURAN WAJIB SUBMIT CHAPTER (JANGAN DIPECAH!)
- **WAJIB 1 Chapter = 1 Job utuh!** Jangan pernah memecah chapter menjadi batch 4 halaman atau menyisipkan langsung ke SQLite.
- Endpoint `POST http://127.0.0.1:3210/api/jobs` mendukung upload hingga **256 MB** sekaligus (semua gambar dalam 1 chapter atau 1 file `.zip`).
- Gunakan helper resmi ini agar selalu 1 job utuh:
  ```bash
  /data/workspace/Comic-auto-rs/submit-chapter.sh "<Judul Komik>" "<Nomor Chapter>" <folder_gambar_atau_zip> --wait
  ```
- Contoh:
  ```bash
  /data/workspace/Comic-auto-rs/submit-chapter.sh "The Devil and the Ice Witch" "27" /data/workspace/downloader/downloads/the-devil-and-the-ice-witch/chapter-27 --wait
  ```

## Memory Per Komik & Konsistensi Relasi (Kakak / Adik)
- Setiap selesai memproses chapter, engine Rust otomatis memperbarui:
  - `/data/workspace/Comic-auto-rs/data/memory/<slug>.json` (glossary istilah/nama)
  - `/data/workspace/Comic-auto-rs/data/memory/<slug>/relationships.json` (matriks relasi berarah pembicara -> lawan bicara: Kakak/Adik/Senior/Panggilan)
  - `/data/workspace/Comic-auto-rs/data/memory/<slug>/editorial-policy.json` (`address_names` & pronoun policy)
  - `/data/workspace/Comic-auto-rs/data/memory/<slug>/memory-summary.json` (ringkasan kontinuitas per chapter)
- Bisa diedit langsung lewat Dashboard (**Library -> Memory & Glossary**) atau API `GET/PUT /api/memory/<slug>`.

## Endpoint Utama
- `GET /health`
- `POST /api/jobs` (multipart: `title`, `chapter`, `provider`, `rawMode`, `files=@...`)
- `GET /api/jobs/:id`, `GET /api/jobs/:id/images`, `GET /api/jobs/:id/download`
- `GET /api/chapters/merged/images?title_slug=<slug>&chapter=<ch>`
- `GET /api/chapters/merged/download?title_slug=<slug>&chapter=<ch>`
- `GET/PUT /api/memory/<slug>`
