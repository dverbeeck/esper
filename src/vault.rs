use anyhow::{Context, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub const ESPER_DIR: &str = ".esper";
pub const MANIFEST_FILE: &str = "manifest.json";
pub const DB_FILE: &str = "library.db";
pub const THUMBS_DIR: &str = "thumbs";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultManifest {
    pub vault_id: String,
    pub format_version: u32,
    pub created_at: String,
    pub hash_algo: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaRecord {
    pub id: i64,
    pub rel_path: String,
    pub file_hash: String,
    pub file_size: i64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub taken_at: Option<String>,
    pub camera: Option<String>,
    pub rating: i32,
    pub comment: String,
    pub added_at: String,
    pub rating_updated_ms: i64,
    pub comment_updated_ms: i64,
    pub tags_updated_ms: i64,
    pub is_missing: bool,
    pub tags: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct NewMediaItem {
    pub rel_path: String,
    pub file_hash: String,
    pub file_size: i64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub taken_at: Option<String>,
    pub camera: Option<String>,
}

#[derive(Debug, Clone)]
pub struct VaultStatus {
    pub manifest: VaultManifest,
    pub total_media: usize,
    pub missing_media: usize,
    pub total_tags: usize,
    pub thumb_count: usize,
    pub thumb_bytes: u64,
}

#[derive(Debug, Clone, Default)]
pub struct QueryFilter {
    pub search: String,
    pub tag: Option<String>,
    pub min_rating: i32,
    pub include_missing: bool,
}

pub fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

/// Normalize a relative path to forward slashes for cross-machine portability.
pub fn to_posix_rel_path(path: &Path) -> String {
    path.components()
        .filter_map(|c| {
            let s = c.as_os_str().to_str()?;
            if s.is_empty() || s == "." {
                None
            } else {
                Some(s)
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

pub struct Vault {
    pub root: PathBuf,
    pub esper_dir: PathBuf,
    pub manifest: VaultManifest,
    pub conn: Connection,
}

impl Vault {
    pub fn open_or_init(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref().to_path_buf();
        fs::create_dir_all(&root)
            .with_context(|| format!("failed to create vault root {}", root.display()))?;

        let esper_dir = root.join(ESPER_DIR);
        let thumbs_dir = esper_dir.join(THUMBS_DIR);
        fs::create_dir_all(&thumbs_dir)
            .with_context(|| format!("failed to create {}", thumbs_dir.display()))?;

        let manifest_path = esper_dir.join(MANIFEST_FILE);
        let manifest = if manifest_path.exists() {
            let raw = fs::read_to_string(&manifest_path)
                .with_context(|| format!("failed to read {}", manifest_path.display()))?;
            serde_json::from_str(&raw)
                .with_context(|| format!("invalid manifest JSON in {}", manifest_path.display()))?
        } else {
            let m = VaultManifest {
                vault_id: Uuid::new_v4().to_string(),
                format_version: 1,
                created_at: Utc::now().to_rfc3339(),
                hash_algo: "blake3".to_string(),
            };
            let raw = serde_json::to_string_pretty(&m)?;
            fs::write(&manifest_path, raw)
                .with_context(|| format!("failed to write {}", manifest_path.display()))?;
            m
        };

        let db_path = esper_dir.join(DB_FILE);
        let conn = Connection::open(&db_path)
            .with_context(|| format!("failed to open SQLite DB {}", db_path.display()))?;
        init_schema(&conn)?;

        Ok(Self {
            root,
            esper_dir,
            manifest,
            conn,
        })
    }

    pub fn exists_at(root: impl AsRef<Path>) -> bool {
        root.as_ref().join(ESPER_DIR).join(DB_FILE).exists()
    }

    pub fn thumbs_dir(&self) -> PathBuf {
        self.esper_dir.join(THUMBS_DIR)
    }

    pub fn thumb_path_for(&self, file_hash: &str) -> PathBuf {
        self.thumbs_dir().join(format!("{file_hash}.webp"))
    }

    pub fn db_path(&self) -> PathBuf {
        self.esper_dir.join(DB_FILE)
    }

    pub fn abs_path_for(&self, rel_path: &str) -> PathBuf {
        let mut p = self.root.clone();
        for part in rel_path.split('/') {
            if !part.is_empty() && part != "." {
                p.push(part);
            }
        }
        p
    }

    pub fn status(&self) -> Result<VaultStatus> {
        let total_media: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM media", [], |r| r.get(0))?;
        let missing_media: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM media WHERE is_missing != 0",
            [],
            |r| r.get(0),
        )?;
        let total_tags: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM tags", [], |r| r.get(0))?;

        let mut thumb_count = 0usize;
        let mut thumb_bytes = 0u64;
        if let Ok(entries) = fs::read_dir(self.thumbs_dir()) {
            for entry in entries.flatten() {
                if let Ok(meta) = entry.metadata() {
                    if meta.is_file() {
                        thumb_count += 1;
                        thumb_bytes += meta.len();
                    }
                }
            }
        }

        Ok(VaultStatus {
            manifest: self.manifest.clone(),
            total_media: total_media as usize,
            missing_media: missing_media as usize,
            total_tags: total_tags as usize,
            thumb_count,
            thumb_bytes,
        })
    }

    pub fn list_tags_with_counts(&self) -> Result<Vec<(String, usize)>> {
        let mut stmt = self.conn.prepare(
            "SELECT t.name, COUNT(mt.media_id) AS cnt
             FROM tags t
             LEFT JOIN media_tags mt ON mt.tag_id = t.id
             GROUP BY t.id
             ORDER BY t.name COLLATE NOCASE ASC",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as usize)))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn query_media(&self, filter: &QueryFilter) -> Result<Vec<MediaRecord>> {
        let search = filter.search.trim();
        let mut sql = String::from(
            "SELECT DISTINCT m.id, m.rel_path, m.file_hash, m.file_size, m.width, m.height,
                    m.taken_at, m.camera, m.rating, m.comment, m.added_at,
                    m.rating_updated_ms, m.comment_updated_ms, m.tags_updated_ms, m.is_missing
             FROM media m ",
        );
        let mut conditions = Vec::new();
        let mut param_values: Vec<rusqlite::types::Value> = Vec::new();

        if !search.is_empty() {
            sql.push_str("JOIN media_fts fts ON fts.rowid = m.id ");
            let fts_query = build_fts_query(search);
            conditions.push("media_fts MATCH ?".to_string());
            param_values.push(rusqlite::types::Value::Text(fts_query));
        }

        if let Some(tag) = filter.tag.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            sql.push_str(
                "JOIN media_tags mt_f ON mt_f.media_id = m.id
                 JOIN tags t_f ON t_f.id = mt_f.tag_id ",
            );
            conditions.push("t_f.name = ? COLLATE NOCASE".to_string());
            param_values.push(rusqlite::types::Value::Text(tag.to_string()));
        }

        if filter.min_rating > 0 {
            conditions.push("m.rating >= ?".to_string());
            param_values.push(rusqlite::types::Value::Integer(filter.min_rating as i64));
        }

        if !filter.include_missing {
            conditions.push("m.is_missing = 0".to_string());
        }

        if !conditions.is_empty() {
            sql.push_str("WHERE ");
            sql.push_str(&conditions.join(" AND "));
            sql.push(' ');
        }

        sql.push_str("ORDER BY COALESCE(m.taken_at, m.added_at) DESC, m.rel_path ASC");

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(param_values.iter()), |r| {
            Ok(MediaRecord {
                id: r.get(0)?,
                rel_path: r.get(1)?,
                file_hash: r.get(2)?,
                file_size: r.get(3)?,
                width: r.get::<_, Option<i64>>(4)?.map(|v| v as u32),
                height: r.get::<_, Option<i64>>(5)?.map(|v| v as u32),
                taken_at: r.get(6)?,
                camera: r.get(7)?,
                rating: r.get(8)?,
                comment: r.get(9)?,
                added_at: r.get(10)?,
                rating_updated_ms: r.get(11)?,
                comment_updated_ms: r.get(12)?,
                tags_updated_ms: r.get(13)?,
                is_missing: r.get::<_, i64>(14)? != 0,
                tags: Vec::new(),
            })
        })?;

        let mut records = Vec::new();
        for row in rows {
            records.push(row?);
        }

        for rec in &mut records {
            rec.tags = self.tags_for_media(rec.id)?;
        }

        Ok(records)
    }

    pub fn get_media_by_id(&self, media_id: i64) -> Result<Option<MediaRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, rel_path, file_hash, file_size, width, height,
                    taken_at, camera, rating, comment, added_at,
                    rating_updated_ms, comment_updated_ms, tags_updated_ms, is_missing
             FROM media WHERE id = ?1",
        )?;
        let mut rec = stmt
            .query_row(params![media_id], |r| {
                Ok(MediaRecord {
                    id: r.get(0)?,
                    rel_path: r.get(1)?,
                    file_hash: r.get(2)?,
                    file_size: r.get(3)?,
                    width: r.get::<_, Option<i64>>(4)?.map(|v| v as u32),
                    height: r.get::<_, Option<i64>>(5)?.map(|v| v as u32),
                    taken_at: r.get(6)?,
                    camera: r.get(7)?,
                    rating: r.get(8)?,
                    comment: r.get(9)?,
                    added_at: r.get(10)?,
                    rating_updated_ms: r.get(11)?,
                    comment_updated_ms: r.get(12)?,
                    tags_updated_ms: r.get(13)?,
                    is_missing: r.get::<_, i64>(14)? != 0,
                    tags: Vec::new(),
                })
            })
            .optional()?;

        if let Some(ref mut m) = rec {
            m.tags = self.tags_for_media(m.id)?;
        }
        Ok(rec)
    }

    pub fn find_id_by_rel_path(&self, rel_path: &str) -> Result<Option<i64>> {
        self.conn
            .query_row(
                "SELECT id FROM media WHERE rel_path = ?1",
                params![rel_path],
                |r| r.get(0),
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn find_missing_id_by_hash(&self, file_hash: &str) -> Result<Option<i64>> {
        self.conn
            .query_row(
                "SELECT id FROM media WHERE file_hash = ?1 AND is_missing != 0 LIMIT 1",
                params![file_hash],
                |r| r.get(0),
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn find_id_by_hash(&self, file_hash: &str) -> Result<Option<i64>> {
        self.conn
            .query_row(
                "SELECT id FROM media WHERE file_hash = ?1 LIMIT 1",
                params![file_hash],
                |r| r.get(0),
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn upsert_scanned_item(&self, item: &NewMediaItem, relink: bool) -> Result<(i64, bool)> {
        if let Some(id) = self.find_id_by_rel_path(&item.rel_path)? {
            self.conn.execute(
                "UPDATE media
                 SET file_hash = ?1, file_size = ?2, width = ?3, height = ?4,
                     taken_at = COALESCE(?5, taken_at), camera = COALESCE(?6, camera),
                     is_missing = 0
                 WHERE id = ?7",
                params![
                    item.file_hash,
                    item.file_size,
                    item.width.map(|v| v as i64),
                    item.height.map(|v| v as i64),
                    item.taken_at,
                    item.camera,
                    id
                ],
            )?;
            self.sync_fts(id)?;
            return Ok((id, false));
        }

        if relink {
            if let Some(missing_id) = self.find_missing_id_by_hash(&item.file_hash)? {
                self.conn.execute(
                    "UPDATE media
                     SET rel_path = ?1, file_size = ?2, width = ?3, height = ?4,
                         taken_at = COALESCE(?5, taken_at), camera = COALESCE(?6, camera),
                         is_missing = 0
                     WHERE id = ?7",
                    params![
                        item.rel_path,
                        item.file_size,
                        item.width.map(|v| v as i64),
                        item.height.map(|v| v as i64),
                        item.taken_at,
                        item.camera,
                        missing_id
                    ],
                )?;
                self.sync_fts(missing_id)?;
                return Ok((missing_id, true));
            }
        }

        let added_at = Utc::now().to_rfc3339();
        self.conn.execute(
            "INSERT INTO media
             (rel_path, file_hash, file_size, width, height, taken_at, camera, rating, comment, added_at, is_missing)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, '', ?8, 0)",
            params![
                item.rel_path,
                item.file_hash,
                item.file_size,
                item.width.map(|v| v as i64),
                item.height.map(|v| v as i64),
                item.taken_at,
                item.camera,
                added_at
            ],
        )?;
        let id = self.conn.last_insert_rowid();
        self.sync_fts(id)?;
        Ok((id, false))
    }

    pub fn mark_missing_if_absent(&self, present_paths: &BTreeSet<String>) -> Result<usize> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, rel_path FROM media WHERE is_missing = 0")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        let mut missing_ids = Vec::new();
        for row in rows {
            let (id, rel_path) = row?;
            if !present_paths.contains(&rel_path) {
                missing_ids.push(id);
            }
        }
        for id in &missing_ids {
            self.conn
                .execute("UPDATE media SET is_missing = 1 WHERE id = ?1", params![id])?;
        }
        Ok(missing_ids.len())
    }

    pub fn tags_for_media(&self, media_id: i64) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT t.name
             FROM tags t
             JOIN media_tags mt ON mt.tag_id = t.id
             WHERE mt.media_id = ?1
             ORDER BY t.name COLLATE NOCASE ASC",
        )?;
        let rows = stmt.query_map(params![media_id], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn set_rating(&self, media_ids: &[i64], rating: i32) -> Result<()> {
        let rating = rating.clamp(0, 5);
        let ts = now_ms();
        for &id in media_ids {
            self.conn.execute(
                "UPDATE media SET rating = ?1, rating_updated_ms = ?2 WHERE id = ?3",
                params![rating, ts, id],
            )?;
        }
        Ok(())
    }

    pub fn set_comment(&self, media_ids: &[i64], comment: &str) -> Result<()> {
        let ts = now_ms();
        for &id in media_ids {
            self.conn.execute(
                "UPDATE media SET comment = ?1, comment_updated_ms = ?2 WHERE id = ?3",
                params![comment, ts, id],
            )?;
            self.sync_fts(id)?;
        }
        Ok(())
    }

    pub fn add_tag(&self, media_ids: &[i64], raw_tag: &str) -> Result<()> {
        let tag = raw_tag.trim();
        if tag.is_empty() {
            return Ok(());
        }
        let tag_id = self.ensure_tag(tag)?;
        let ts = now_ms();
        for &id in media_ids {
            self.conn.execute(
                "INSERT OR IGNORE INTO media_tags (media_id, tag_id) VALUES (?1, ?2)",
                params![id, tag_id],
            )?;
            self.conn.execute(
                "UPDATE media SET tags_updated_ms = ?1 WHERE id = ?2",
                params![ts, id],
            )?;
            self.sync_fts(id)?;
        }
        Ok(())
    }

    pub fn remove_tag(&self, media_ids: &[i64], raw_tag: &str) -> Result<()> {
        let tag = raw_tag.trim();
        let tag_id: Option<i64> = self
            .conn
            .query_row(
                "SELECT id FROM tags WHERE name = ?1 COLLATE NOCASE",
                params![tag],
                |r| r.get(0),
            )
            .optional()?;
        let Some(tag_id) = tag_id else {
            return Ok(());
        };
        let ts = now_ms();
        for &id in media_ids {
            self.conn.execute(
                "DELETE FROM media_tags WHERE media_id = ?1 AND tag_id = ?2",
                params![id, tag_id],
            )?;
            self.conn.execute(
                "UPDATE media SET tags_updated_ms = ?1 WHERE id = ?2",
                params![ts, id],
            )?;
            self.sync_fts(id)?;
        }
        self.prune_unused_tags()?;
        Ok(())
    }

    /// Remove selected items from the catalog, optionally deleting their files on disk.
    pub fn delete_media(&self, media_ids: &[i64], delete_files: bool) -> Result<usize> {
        let mut deleted = 0usize;
        for &id in media_ids {
            if let Some(rec) = self.get_media_by_id(id)? {
                if delete_files {
                    let abs = self.abs_path_for(&rec.rel_path);
                    if abs.exists() {
                        fs::remove_file(&abs)
                            .with_context(|| format!("failed to delete {}", abs.display()))?;
                    }
                    let sidecar = crate::xmp::sidecar_path_for(&abs);
                    if sidecar.exists() {
                        let _ = fs::remove_file(&sidecar);
                    }
                }
                self.conn
                    .execute("DELETE FROM media_fts WHERE rowid = ?1", params![id])?;
                self.conn
                    .execute("DELETE FROM media WHERE id = ?1", params![id])?;
                deleted += 1;
            }
        }
        self.prune_unused_tags()?;
        Ok(deleted)
    }

    /// Move selected items into a subfolder relative to the vault root and update `rel_path`.
    pub fn move_media_to_subfolder(&self, media_ids: &[i64], subfolder: &str) -> Result<usize> {
        let clean_sub = to_posix_rel_path(Path::new(subfolder.trim()));
        if clean_sub.split('/').any(|seg| seg == "..") {
            anyhow::bail!("subfolder cannot escape vault root");
        }
        let target_dir = if clean_sub.is_empty() {
            self.root.clone()
        } else {
            self.root.join(&clean_sub)
        };
        fs::create_dir_all(&target_dir)
            .with_context(|| format!("failed to create subfolder {}", target_dir.display()))?;

        let mut moved = 0usize;
        for &id in media_ids {
            let Some(rec) = self.get_media_by_id(id)? else {
                continue;
            };
            let old_abs = self.abs_path_for(&rec.rel_path);
            let Some(file_name) = old_abs.file_name().map(|n| n.to_os_string()) else {
                continue;
            };
            let new_abs = target_dir.join(&file_name);
            let new_rel = if clean_sub.is_empty() {
                file_name.to_string_lossy().to_string()
            } else {
                format!("{}/{}", clean_sub, file_name.to_string_lossy())
            };
            if new_rel == rec.rel_path {
                continue;
            }
            if new_abs.exists() {
                anyhow::bail!("destination already exists: {}", new_rel);
            }
            if old_abs.exists() {
                fs::rename(&old_abs, &new_abs).with_context(|| {
                    format!(
                        "failed to move {} -> {}",
                        old_abs.display(),
                        new_abs.display()
                    )
                })?;
                let old_xmp = crate::xmp::sidecar_path_for(&old_abs);
                if old_xmp.exists() {
                    let new_xmp = crate::xmp::sidecar_path_for(&new_abs);
                    let _ = fs::rename(&old_xmp, &new_xmp);
                }
            }
            self.conn.execute(
                "UPDATE media SET rel_path = ?1 WHERE id = ?2",
                params![new_rel, id],
            )?;
            self.sync_fts(id)?;
            moved += 1;
        }
        Ok(moved)
    }

    pub fn sync_fts(&self, media_id: i64) -> Result<()> {
        let row: Option<(String, String, String)> = self
            .conn
            .query_row(
                "SELECT rel_path, comment, COALESCE(camera, '') FROM media WHERE id = ?1",
                params![media_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((rel_path, comment, camera)) = row else {
            return Ok(());
        };
        let tags_text = self.tags_for_media(media_id)?.join(" ");
        self.conn
            .execute("DELETE FROM media_fts WHERE rowid = ?1", params![media_id])?;
        self.conn.execute(
            "INSERT INTO media_fts (rowid, rel_path, comment, camera, tags_text)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![media_id, rel_path, comment, camera, tags_text],
        )?;
        Ok(())
    }

    pub fn ensure_tag(&self, name: &str) -> Result<i64> {
        let trimmed = name.trim();
        self.conn.execute(
            "INSERT OR IGNORE INTO tags (name) VALUES (?1)",
            params![trimmed],
        )?;
        let id: i64 = self.conn.query_row(
            "SELECT id FROM tags WHERE name = ?1 COLLATE NOCASE",
            params![trimmed],
            |r| r.get(0),
        )?;
        Ok(id)
    }

    fn prune_unused_tags(&self) -> Result<()> {
        self.conn.execute(
            "DELETE FROM tags WHERE id NOT IN (SELECT DISTINCT tag_id FROM media_tags)",
            [],
        )?;
        Ok(())
    }

    pub fn all_non_missing_rel_paths(&self) -> Result<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT rel_path FROM media WHERE is_missing = 0 ORDER BY rel_path ASC")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn all_media(&self) -> Result<Vec<MediaRecord>> {
        self.query_media(&QueryFilter {
            include_missing: true,
            ..Default::default()
        })
    }
}

pub fn init_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;

         CREATE TABLE IF NOT EXISTS media (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             rel_path TEXT NOT NULL UNIQUE,
             file_hash TEXT NOT NULL,
             file_size INTEGER NOT NULL,
             width INTEGER,
             height INTEGER,
             taken_at TEXT,
             camera TEXT,
             rating INTEGER NOT NULL DEFAULT 0,
             comment TEXT NOT NULL DEFAULT '',
             added_at TEXT NOT NULL,
             rating_updated_ms INTEGER NOT NULL DEFAULT 0,
             comment_updated_ms INTEGER NOT NULL DEFAULT 0,
             tags_updated_ms INTEGER NOT NULL DEFAULT 0,
             is_missing INTEGER NOT NULL DEFAULT 0
         );

         CREATE INDEX IF NOT EXISTS idx_media_hash ON media(file_hash);

         CREATE TABLE IF NOT EXISTS tags (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             name TEXT NOT NULL UNIQUE COLLATE NOCASE
         );

         CREATE TABLE IF NOT EXISTS media_tags (
             media_id INTEGER NOT NULL,
             tag_id INTEGER NOT NULL,
             PRIMARY KEY (media_id, tag_id),
             FOREIGN KEY (media_id) REFERENCES media(id) ON DELETE CASCADE,
             FOREIGN KEY (tag_id) REFERENCES tags(id) ON DELETE CASCADE
         );

         CREATE VIRTUAL TABLE IF NOT EXISTS media_fts USING fts5(
             rel_path,
             comment,
             camera,
             tags_text
         );",
    )?;
    Ok(())
}

fn build_fts_query(input: &str) -> String {
    input
        .split_whitespace()
        .map(|tok| {
            let cleaned: String = tok
                .chars()
                .filter(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
                .collect();
            if cleaned.is_empty() {
                String::new()
            } else {
                format!("\"{cleaned}\"*")
            }
        })
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" AND ")
}
