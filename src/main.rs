mod packer;
mod scanner;
mod ui;
mod vault;
mod xmp;

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};
use packer::{pack_vault, unpack_archive, PackMode};
use scanner::scan_vault;
use std::path::PathBuf;
use vault::{QueryFilter, Vault};

#[derive(Parser)]
#[command(
    name = "esper",
    version,
    about = "Lightweight, portable, external-drive-first photo library manager"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Launch the ESPER GUI on a vault folder (optional)
    Open {
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// Manually scan a folder in place and update .esper/library.db + thumbnails
    Scan {
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Relink moved/renamed files by matching BLAKE3 hash
        #[arg(long, default_value_t = true)]
        relink: bool,
    },
    /// Print status summary for a .esper/ vault
    Status {
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// Pack a vault into a .tar.zst archive
    Pack {
        path: PathBuf,
        #[arg(short, long)]
        out: PathBuf,
        #[arg(long, value_enum, default_value_t = CliPackMode::Catalog)]
        mode: CliPackMode,
    },
    /// Unpack a .tar.zst archive or smart-merge into an existing vault
    Unpack {
        archive: PathBuf,
        #[arg(short, long)]
        dest: PathBuf,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        overwrite: bool,
    },
    /// Export XMP sidecar files on demand (does not modify original images)
    ExportXmp {
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Export only items matching this tag
        #[arg(long)]
        tag: Option<String>,
        /// Export all non-missing items
        #[arg(long)]
        all: bool,
    },
}

#[derive(Copy, Clone, ValueEnum)]
enum CliPackMode {
    Catalog,
    Full,
}

impl From<CliPackMode> for PackMode {
    fn from(m: CliPackMode) -> Self {
        match m {
            CliPackMode::Catalog => PackMode::Catalog,
            CliPackMode::Full => PackMode::Full,
        }
    }
}

fn launch_gui(initial_root: Option<PathBuf>) -> Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui_viewport(),
        ..Default::default()
    };
    eframe::run_native(
        "ESPER",
        options,
        Box::new(move |cc| Ok(Box::new(ui::EsperApp::new(cc, initial_root)))),
    )
    .map_err(|e| anyhow::anyhow!("GUI error: {e}"))?;
    Ok(())
}

fn egui_viewport() -> eframe::egui::ViewportBuilder {
    eframe::egui::ViewportBuilder::default()
        .with_title("ESPER")
        .with_inner_size([1280.0, 820.0])
        .with_min_inner_size([860.0, 560.0])
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        None => launch_gui(None),
        Some(Commands::Open { path }) => launch_gui(Some(path)),
        Some(Commands::Scan { path, relink }) => {
            let vault = Vault::open_or_init(&path)?;
            let report = scan_vault(&vault, relink)?;
            println!(
                "Scanned {} files ({} added/updated, {} relinked, {} marked missing, {} errors).",
                report.scanned,
                report.added_or_updated,
                report.relinked,
                report.marked_missing,
                report.errors
            );
            Ok(())
        }
        Some(Commands::Status { path }) => {
            let vault = Vault::open_or_init(&path)?;
            let s = vault.status()?;
            println!("Vault ID:    {}", s.manifest.vault_id);
            println!("Format v:    {}", s.manifest.format_version);
            println!("Hash algo:   {}", s.manifest.hash_algo);
            println!("Created:     {}", s.manifest.created_at);
            println!("Media:       {} ({} missing)", s.total_media, s.missing_media);
            println!("Tags:        {}", s.total_tags);
            println!(
                "Thumbnails:  {} ({:.2} MB)",
                s.thumb_count,
                s.thumb_bytes as f64 / (1024.0 * 1024.0)
            );
            Ok(())
        }
        Some(Commands::Pack { path, out, mode }) => {
            let vault = Vault::open_or_init(&path)?;
            let manifest = pack_vault(&vault, &out, mode.into())?;
            println!(
                "Packed {} items ({:?}) -> {}",
                manifest.media_count,
                manifest.mode,
                out.display()
            );
            Ok(())
        }
        Some(Commands::Unpack {
            archive,
            dest,
            dry_run,
            overwrite,
        }) => {
            let report = unpack_archive(&archive, &dest, dry_run, overwrite)?;
            let prefix = if report.dry_run { "[DRY RUN] " } else { "" };
            println!(
                "{prefix}Unpack complete (mode={:?}, merged={}):\n\
                 - inserted records:  {}\n\
                 - matched by hash:   {}\n\
                 - matched by path:   {}\n\
                 - tags added:        {}\n\
                 - ratings updated:   {}\n\
                 - comments updated:  {}\n\
                 - thumbs copied:     {}\n\
                 - media copied:      {}\n\
                 - media skipped:     {}",
                report.mode,
                report.merged_into_existing,
                report.inserted_records,
                report.matched_by_hash,
                report.matched_by_path,
                report.tags_added,
                report.ratings_updated,
                report.comments_updated,
                report.thumbs_copied,
                report.media_files_copied,
                report.media_files_skipped
            );
            Ok(())
        }
        Some(Commands::ExportXmp { path, tag, all }) => {
            if !all && tag.is_none() {
                anyhow::bail!("specify --all or --tag <name>");
            }
            let vault = Vault::open_or_init(&path)?;
            let records = vault.query_media(&QueryFilter {
                tag,
                include_missing: false,
                ..Default::default()
            })?;
            let count = xmp::export_sidecars(&vault, &records)?;
            println!("Exported {count} XMP sidecar file(s).");
            Ok(())
        }
    }
}
