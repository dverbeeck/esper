use crate::vault::{Vault, DB_FILE, ESPER_DIR, MANIFEST_FILE, THUMBS_DIR};
use anyhow::{Context, Result};
use chrono::Utc;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use tar::{Archive, Builder, Header};

const ARCHIVE_MANIFEST: &str = "archive_manifest.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PackMode {
    Catalog,
    Full,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchiveManifest {
    pub archive_version: u32,
    pub mode: PackMode,
    pub source_vault_id: String,
    pub created_at: String,
    pub media_count: usize,
}

#[derive(Debug, Clone, Default)]
pub struct UnpackReport {
    pub mode: Option<PackMode>,
    pub merged_into_existing: bool,
    pub dry_run: bool,
    pub inserted_records: usize,
    pub matched_by_hash: usize,
    pub matched_by_path: usize,
    pub tags_added: usize,
    pub ratings_updated: usize,
    pub comments_updated: usize,
    pub thumbs_copied: usize,
    pub media_files_copied: usize,
    pub media_files_skipped: usize,
}

/// Pack a vault into a streaming `.tar.zst` archive.
pub fn pack_vault(vault: &Vault, out_path: &Path, mode: PackMode) -> Result<ArchiveManifest> {
    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    // Flush WAL into main DB file so the archived snapshot is self-consistent.
    let _ = vault
        .conn
        .execute_batch("PRAGMA wal_checkpoint(FULL);");

    let rel_paths = vault.all_non_missing_rel_paths()?;
    let manifest = ArchiveManifest {
        archive_version: 1,
        mode,
        source_vault_id: vault.manifest.vault_id.clone(),
        created_at: Utc::now().to_rfc3339(),
        media_count: rel_paths.len(),
    };

    let out_file =
        File::create(out_path).with_context(|| format!("failed to create {}", out_path.display()))?;
    let encoder = zstd::Encoder::new(out_file, 3)?;
    let mut tar = Builder::new(encoder);

    // 1. archive_manifest.json
    let manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
    let mut header = Header::new_gnu();
    header.set_size(manifest_bytes.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    tar.append_data(&mut header, ARCHIVE_MANIFEST, manifest_bytes.as_slice())?;

    // 2. .esper/manifest.json & .esper/library.db
    let vault_manifest_path = vault.esper_dir.join(MANIFEST_FILE);
    if vault_manifest_path.exists() {
        tar.append_path_with_name(&vault_manifest_path, format!("{ESPER_DIR}/{MANIFEST_FILE}"))?;
    }
    let db_path = vault.db_path();
    if db_path.exists() {
        tar.append_path_with_name(&db_path, format!("{ESPER_DIR}/{DB_FILE}"))?;
    }

    // 3. .esper/thumbs/
    let thumbs_dir = vault.thumbs_dir();
    if thumbs_dir.exists() {
        for entry in fs::read_dir(&thumbs_dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_file() {
                if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                    tar.append_path_with_name(&path, format!("{ESPER_DIR}/{THUMBS_DIR}/{name}"))?;
                }
            }
        }
    }

    // 4. Full mode: indexed media files preserving relative paths
    if mode == PackMode::Full {
        for rel in &rel_paths {
            let abs = vault.abs_path_for(rel);
            if abs.is_file() {
                tar.append_path_with_name(&abs, rel)?;
            }
        }
    }

    let encoder = tar.into_inner()?;
    encoder.finish()?;

    Ok(manifest)
}

/// Unpack a `.tar.zst` archive into an empty folder or smart-merge into an existing `.esper/` vault.
pub fn unpack_archive(
    archive_path: &Path,
    dest_root: &Path,
    dry_run: bool,
    overwrite: bool,
) -> Result<UnpackReport> {
    let dest_exists = Vault::exists_at(dest_root);
    let mut report = UnpackReport {
        merged_into_existing: dest_exists,
        dry_run,
        ..Default::default()
    };

    if !dest_exists {
        // Extract in place preserving relative directory structure.
        if dry_run {
            let file = File::open(archive_path)?;
            let decoder = zstd::Decoder::new(file)?;
            let mut archive = Archive::new(decoder);
            for entry in archive.entries()? {
                let entry = entry?;
                let path = entry.path()?.to_path_buf();
                if path == Path::new(ARCHIVE_MANIFEST) {
                    let m: ArchiveManifest = serde_json::from_reader(entry)?;
                    report.mode = Some(m.mode);
                    report.inserted_records = m.media_count;
                } else if path.starts_with(format!("{ESPER_DIR}/{THUMBS_DIR}")) {
                    report.thumbs_copied += 1;
                } else if !path.starts_with(ESPER_DIR) {
                    report.media_files_copied += 1;
                }
            }
            return Ok(report);
        }

        fs::create_dir_all(dest_root)?;
        let file = File::open(archive_path)?;
        let decoder = zstd::Decoder::new(file)?;
        let mut archive = Archive::new(decoder);
        archive.unpack(dest_root)?;

        // Clean up the archive manifest file from the vault root if present.
        let extracted_manifest = dest_root.join(ARCHIVE_MANIFEST);
        if extracted_manifest.exists() {
            if let Ok(raw) = fs::read_to_string(&extracted_manifest) {
                if let Ok(m) = serde_json::from_str::<ArchiveManifest>(&raw) {
                    report.mode = Some(m.mode);
                    report.inserted_records = m.media_count;
                }
            }
            let _ = fs::remove_file(&extracted_manifest);
        }
        return Ok(report);
    }

    // Smart merge into an existing .esper/ vault via a temp staging dir.
    let stage_dir = std::env::temp_dir().join(format!("esper_stage_{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&stage_dir)?;
    let merge_result = (|| -> Result<UnpackReport> {
        let file = File::open(archive_path)?;
        let decoder = zstd::Decoder::new(file)?;
        let mut archive = Archive::new(decoder);
        archive.unpack(&stage_dir)?;

        let manifest_path = stage_dir.join(ARCHIVE_MANIFEST);
        if manifest_path.exists() {
            let raw = fs::read_to_string(&manifest_path)?;
            if let Ok(m) = serde_json::from_str::<ArchiveManifest>(&raw) {
                report.mode = Some(m.mode);
            }
        }

        let target = Vault::open_or_init(dest_root)?;
        let incoming = Vault::open_or_init(&stage_dir)?;

        let incoming_media = incoming.all_media()?;
        for inc in incoming_media {
            let matched = if let Some(id) = target.find_id_by_hash(&inc.file_hash)? {
                report.matched_by_hash += 1;
                Some(id)
            } else if let Some(id) = target.find_id_by_rel_path(&inc.rel_path)? {
                report.matched_by_path += 1;
                Some(id)
            } else {
                None
            };

            if let Some(target_id) = matched {
                if let Some(existing) = target.get_media_by_id(target_id)? {
                    // Rating: last-writer-wins by millisecond timestamp
                    if inc.rating_updated_ms > existing.rating_updated_ms {
                        report.ratings_updated += 1;
                        if !dry_run {
                            target.conn.execute(
                                "UPDATE media SET rating = ?1, rating_updated_ms = ?2 WHERE id = ?3",
                                params![inc.rating, inc.rating_updated_ms, target_id],
                            )?;
                        }
                    }
                    // Comment: last-writer-wins by millisecond timestamp
                    if inc.comment_updated_ms > existing.comment_updated_ms {
                        report.comments_updated += 1;
                        if !dry_run {
                            target.conn.execute(
                                "UPDATE media SET comment = ?1, comment_updated_ms = ?2 WHERE id = ?3",
                                params![inc.comment, inc.comment_updated_ms, target_id],
                            )?;
                        }
                    }
                    // Tags: set union
                    for tag in &inc.tags {
                        let already_has = existing
                            .tags
                            .iter()
                            .any(|t| t.eq_ignore_ascii_case(tag));
                        if !already_has {
                            report.tags_added += 1;
                            if !dry_run {
                                let tid = target.ensure_tag(tag)?;
                                target.conn.execute(
                                    "INSERT OR IGNORE INTO media_tags (media_id, tag_id) VALUES (?1, ?2)",
                                    params![target_id, tid],
                                )?;
                            }
                        }
                    }
                    if !dry_run {
                        target.sync_fts(target_id)?;
                    }
                }
            } else {
                report.inserted_records += 1;
                if !dry_run {
                    let is_missing = if report.mode == Some(PackMode::Full) {
                        let staged_file = stage_dir.join(&inc.rel_path);
                        let target_file = target.abs_path_for(&inc.rel_path);
                        !(staged_file.exists() || target_file.exists())
                    } else {
                        !target.abs_path_for(&inc.rel_path).exists()
                    };

                    target.conn.execute(
                        "INSERT OR IGNORE INTO media
                         (rel_path, file_hash, file_size, width, height, taken_at, camera,
                          rating, comment, added_at, rating_updated_ms, comment_updated_ms, tags_updated_ms, is_missing)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                        params![
                            inc.rel_path,
                            inc.file_hash,
                            inc.file_size,
                            inc.width.map(|v| v as i64),
                            inc.height.map(|v| v as i64),
                            inc.taken_at,
                            inc.camera,
                            inc.rating,
                            inc.comment,
                            inc.added_at,
                            inc.rating_updated_ms,
                            inc.comment_updated_ms,
                            inc.tags_updated_ms,
                            if is_missing { 1 } else { 0 }
                        ],
                    )?;
                    if let Some(new_id) = target.find_id_by_rel_path(&inc.rel_path)? {
                        for tag in &inc.tags {
                            let tid = target.ensure_tag(tag)?;
                            target.conn.execute(
                                "INSERT OR IGNORE INTO media_tags (media_id, tag_id) VALUES (?1, ?2)",
                                params![new_id, tid],
                            )?;
                            report.tags_added += 1;
                        }
                        target.sync_fts(new_id)?;
                    }
                }
            }

            // Copy media file in full mode
            if report.mode == Some(PackMode::Full) {
                let staged_file = stage_dir.join(&inc.rel_path);
                if staged_file.is_file() {
                    let target_file = target.abs_path_for(&inc.rel_path);
                    if target_file.exists() && !overwrite {
                        report.media_files_skipped += 1;
                    } else {
                        report.media_files_copied += 1;
                        if !dry_run {
                            if let Some(parent) = target_file.parent() {
                                fs::create_dir_all(parent)?;
                            }
                            fs::copy(&staged_file, &target_file)?;
                        }
                    }
                }
            }
        }

        // Copy missing thumbnails
        let staged_thumbs = incoming.thumbs_dir();
        let target_thumbs = target.thumbs_dir();
        if staged_thumbs.exists() {
            for entry in fs::read_dir(&staged_thumbs)? {
                let entry = entry?;
                let path = entry.path();
                if path.is_file() {
                    let dest: PathBuf = target_thumbs.join(entry.file_name());
                    if !dest.exists() {
                        report.thumbs_copied += 1;
                        if !dry_run {
                            fs::copy(&path, &dest)?;
                        }
                    }
                }
            }
        }

        Ok(report)
    })();

    let _ = fs::remove_dir_all(&stage_dir);
    merge_result
}
