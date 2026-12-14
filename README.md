<p align="center">
  <img src="assets/logo.jpg" alt="ESPER Logo" width="240" />
</p>

# ESPER

**ESPER** is a lightweight, portable, external-drive-first Linux photo library manager and archiver built with **Rust + `egui` (`eframe`)**. Inspired by Shotwell's core cataloging features, it strips out heavy daemons, camera polling, and forced folder hierarchies so you can keep a single binary and a self-contained `.esper/` vault right on your external drive.

## Principles

- **In-place by default:** Scanning indexes photos where they sit without moving, copying, or renaming your folders.
- **Self-contained `.esper/` vault:** All state (`manifest.json`, `library.db`, and 300px WebP `thumbs/`) lives inside `.esper/` at the root of whichever folder or drive you open, using strictly relative paths.
- **No camera support or auto-import:** Zero `libgphoto2`, MTP/PTP, `udev`, or D-Bus background daemons.
- **First-class `.tar.zst` packing:** Export lightweight `catalog` archives (for offline tagging without the drive) or `full` portable backups, and smart-merge back in with BLAKE3 hash matching.
- **On-demand XMP sidecars:** Export tags, ratings, and descriptions to `<photo>.xmp` sidecars only when you explicitly ask (via GUI or `esper export-xmp`).

## Features

- **GUI (`esper` / `esper open <path>`):**
  - Virtualized dark-mode thumbnail grid with a **background async thumbnail loader thread** (keeps the UI smooth even on large drives).
  - Tag sidebar and live SQLite **FTS5** search across paths, comments, camera models, and tags.
  - Multi-select grid with **Shift-click range selection** and Ctrl/Cmd toggle.
  - Right-hand inspector for batch tagging, star ratings (0–5), comments, **move-to-subfolder** (updates `rel_path` atomically), **batch delete** (catalog-only or delete from disk with confirmation), and **on-demand XMP sidecar export**.
  - Zoomable Lightbox viewer with arrow-key navigation.
- **CLI:**
  - `esper open [path]` — Launch the GUI on a vault folder.
  - `esper scan <path> [--relink]` — Parallel scan (`rayon`), BLAKE3 hashing, EXIF reading, 300px WebP thumbnail generation, and optional hash-based move/rename relinking.
  - `esper status <path>` — Print vault UUID, item count, missing files, tag count, and thumbnail cache size.
  - `esper pack <path> --out <file.tar.zst> --mode <catalog|full>` — Stream a `.tar.zst` archive.
  - `esper unpack <archive.tar.zst> --dest <path> [--dry-run] [--overwrite]` — Extract into an empty directory or smart-merge into an existing `.esper/` vault.
  - `esper export-xmp <path> [--all | --tag <name>]` — Write XMP sidecar files alongside indexed photos on demand.

## Linux Build Dependencies

```bash
sudo apt-get install -y \
  libxkbcommon-dev \
  libwayland-dev \
  libgtk-3-dev \
  libxcb-render0-dev \
  libxcb-shape0-dev \
  libxcb-xfixes0-dev \
  pkg-config
```

## Build & Run

```bash
cargo build --release
./target/release/esper open /run/media/$USER/EXT_DRIVE/Photos
```

The release binary (`target/release/esper`) is stripped and portable — you can copy it directly onto your external drive.

## License

MIT
