use crate::vault::{to_posix_rel_path, NewMediaItem, Vault, ESPER_DIR};
use anyhow::{Context, Result};
use exif::{In, Reader, Tag};
use image::imageops::FilterType;
use image::ImageFormat;
use rayon::prelude::*;
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

const THUMB_MAX_EDGE: u32 = 300;
const SUPPORTED_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "png", "webp", "gif", "tif", "tiff", "bmp",
];

#[derive(Debug, Clone, Default)]
pub struct ScanReport {
    pub scanned: usize,
    pub added_or_updated: usize,
    pub relinked: usize,
    pub marked_missing: usize,
    pub errors: usize,
}

fn is_supported_image(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|ext| SUPPORTED_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

fn is_hidden_esper_entry(path: &Path) -> bool {
    path.components()
        .any(|c| c.as_os_str().to_str() == Some(ESPER_DIR))
}

/// Manually scan the vault folder in place using parallel hashing and thumbnailing.
pub fn scan_vault(vault: &Vault, relink: bool) -> Result<ScanReport> {
    let root = &vault.root;
    let candidates: Vec<PathBuf> = WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| !is_hidden_esper_entry(e.path()))
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file() && is_supported_image(e.path()))
        .map(|e| e.into_path())
        .collect();

    let thumbs_dir = vault.thumbs_dir();
    let results: Vec<Result<NewMediaItem>> = candidates
        .par_iter()
        .map(|abs_path| inspect_and_thumb(root, abs_path, &thumbs_dir))
        .collect();

    let mut report = ScanReport {
        scanned: candidates.len(),
        ..Default::default()
    };
    let mut present_paths = BTreeSet::new();

    for res in results {
        match res {
            Ok(item) => {
                present_paths.insert(item.rel_path.clone());
                let (_id, was_relinked) = vault.upsert_scanned_item(&item, relink)?;
                if was_relinked {
                    report.relinked += 1;
                } else {
                    report.added_or_updated += 1;
                }
            }
            Err(err) => {
                eprintln!("esper scan warning: {err:#}");
                report.errors += 1;
            }
        }
    }

    report.marked_missing = vault.mark_missing_if_absent(&present_paths)?;
    Ok(report)
}

fn inspect_and_thumb(root: &Path, abs_path: &Path, thumbs_dir: &Path) -> Result<NewMediaItem> {
    let rel = abs_path
        .strip_prefix(root)
        .with_context(|| format!("path outside vault root: {}", abs_path.display()))?;
    let rel_path = to_posix_rel_path(rel);
    let file_size = fs::metadata(abs_path)?.len() as i64;
    let file_hash = blake3_file(abs_path)?;
    let (taken_at, camera) = read_exif(abs_path);

    let thumb_path = thumbs_dir.join(format!("{file_hash}.webp"));
    let (width, height) = if thumb_path.exists() {
        match image::image_dimensions(abs_path) {
            Ok((w, h)) => (Some(w), Some(h)),
            Err(_) => (None, None),
        }
    } else {
        match image::open(abs_path) {
            Ok(img) => {
                let w = img.width();
                let h = img.height();
                let thumb = img.resize(THUMB_MAX_EDGE, THUMB_MAX_EDGE, FilterType::Lanczos3);
                let _ = thumb.save_with_format(&thumb_path, ImageFormat::WebP);
                (Some(w), Some(h))
            }
            Err(_) => (None, None),
        }
    };

    Ok(NewMediaItem {
        rel_path,
        file_hash,
        file_size,
        width,
        height,
        taken_at,
        camera,
    })
}

pub fn blake3_file(path: &Path) -> Result<String> {
    let mut file = File::open(path).with_context(|| format!("failed to open {}", path.display()))?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

fn read_exif(path: &Path) -> (Option<String>, Option<String>) {
    let Ok(file) = File::open(path) else {
        return (None, None);
    };
    let mut bufreader = BufReader::new(file);
    let Ok(exif) = Reader::new().read_from_container(&mut bufreader) else {
        return (None, None);
    };

    let taken_at = exif
        .get_field(Tag::DateTimeOriginal, In::PRIMARY)
        .or_else(|| exif.get_field(Tag::DateTime, In::PRIMARY))
        .map(|f| f.display_value().to_string().trim().to_string());

    let make = exif
        .get_field(Tag::Make, In::PRIMARY)
        .map(|f| f.display_value().with_unit(&exif).to_string());
    let model = exif
        .get_field(Tag::Model, In::PRIMARY)
        .map(|f| f.display_value().with_unit(&exif).to_string());

    let camera = match (make, model) {
        (Some(mk), Some(md)) => {
            let mk = mk.trim().trim_matches('"');
            let md = md.trim().trim_matches('"');
            if md.starts_with(mk) {
                Some(md.to_string())
            } else {
                Some(format!("{mk} {md}").trim().to_string())
            }
        }
        (None, Some(md)) => Some(md.trim().trim_matches('"').to_string()),
        (Some(mk), None) => Some(mk.trim().trim_matches('"').to_string()),
        (None, None) => None,
    };

    (taken_at, camera)
}
