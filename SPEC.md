# ESPER Technical Specification

## Vault Layout

```text
<vault-root>/
├── .esper/
│   ├── manifest.json     # Vault UUID, format version, created_at, hash_algo ("blake3")
│   ├── library.db        # SQLite (WAL) + FTS5 catalog
│   └── thumbs/           # Pre-generated 300px WebP thumbnails keyed by BLAKE3 hash
├── 2025-trip/
│   └── IMG_001.jpg
└── film-scans/
    └── roll_04_012.png
```

All paths stored in `library.db` are strictly relative POSIX paths (`/`) from `<vault-root>`, ensuring portability across machines and mount points.

## SQLite Schema (`library.db`)

- `media`:
  - `id INTEGER PRIMARY KEY AUTOINCREMENT`
  - `rel_path TEXT NOT NULL UNIQUE`
  - `file_hash TEXT NOT NULL` (hex BLAKE3)
  - `file_size INTEGER NOT NULL`
  - `width INTEGER`
  - `height INTEGER`
  - `taken_at TEXT`
  - `camera TEXT`
  - `rating INTEGER NOT NULL DEFAULT 0` (0–5)
  - `comment TEXT NOT NULL DEFAULT ''`
  - `added_at TEXT NOT NULL`
  - `rating_updated_ms INTEGER NOT NULL DEFAULT 0`
  - `comment_updated_ms INTEGER NOT NULL DEFAULT 0`
  - `tags_updated_ms INTEGER NOT NULL DEFAULT 0`
  - `is_missing INTEGER NOT NULL DEFAULT 0`
- `tags`: `id`, `name TEXT NOT NULL UNIQUE COLLATE NOCASE`
- `media_tags`: `(media_id, tag_id)` composite PK with `ON DELETE CASCADE`
- `media_fts`: `FTS5` virtual table indexing `rel_path`, `comment`, `camera`, `tags_text`

## Pack & Unpack Merge Semantics

- **Catalog pack (`--mode catalog`):** Bundles `archive_manifest.json`, `.esper/library.db`, and `.esper/thumbs/`.
- **Full pack (`--mode full`):** Bundles `archive_manifest.json`, `.esper/`, and all non-missing indexed media files preserving relative paths.
- **Empty destination:** Extracts in place preserving relative folder structure.
- **Existing `.esper/` vault (smart merge):**
  1. Match incoming media records by `file_hash` first, then `rel_path`.
  2. Tags: set union (`target_tags ∪ imported_tags`).
  3. Rating & comment: last-writer-wins by millisecond timestamp (`rating_updated_ms`, `comment_updated_ms`).
  4. Media files (`full` mode): copy missing files; never overwrite existing media files unless `--overwrite` is passed.
  5. `--dry-run` reports planned merges, inserts, and file copies without mutating the target vault.

## XMP Sidecar Export (On-Demand)

Written only when triggered explicitly (`esper export-xmp` or the Inspector button). Sidecars live next to the photo as `<filename>.<ext>.xmp` and contain:

- `xmp:Rating` (0–5)
- `dc:description` (`rdf:Alt` comment)
- `dc:subject` (`rdf:Bag` tags)
