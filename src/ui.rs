use crate::scanner::scan_vault;
use crate::vault::{MediaRecord, QueryFilter, Vault};
use crate::xmp;
use eframe::egui::{
    self, Color32, ColorImage, Key, Pos2, Rect, RichText, ScrollArea, Sense, TextureHandle,
    TextureOptions, Vec2,
};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

const THUMB_TILE_SIZE: f32 = 168.0;
const THUMB_TILE_GAP: f32 = 10.0;
const MAX_CACHED_TEXTURES: usize = 400;

struct ThumbRequest {
    hash: String,
    path: PathBuf,
}

struct ThumbResult {
    hash: String,
    image: Option<ColorImage>,
}

/// Background worker that decodes 300px WebP thumbnails off the UI thread.
struct AsyncThumbLoader {
    tx: Sender<ThumbRequest>,
    rx: Receiver<ThumbResult>,
    in_flight: HashSet<String>,
    cache: HashMap<String, Option<TextureHandle>>,
    lru: VecDeque<String>,
}

impl AsyncThumbLoader {
    fn new(ctx: egui::Context) -> Self {
        let (req_tx, req_rx) = mpsc::channel::<ThumbRequest>();
        let (res_tx, res_rx) = mpsc::channel::<ThumbResult>();

        thread::Builder::new()
            .name("esper-thumb-loader".into())
            .spawn(move || {
                while let Ok(req) = req_rx.recv() {
                    let image = image::open(&req.path).ok().map(|img| {
                        let rgba = img.to_rgba8();
                        let size = [rgba.width() as usize, rgba.height() as usize];
                        ColorImage::from_rgba_unmultiplied(size, rgba.as_raw())
                    });
                    if res_tx
                        .send(ThumbResult {
                            hash: req.hash,
                            image,
                        })
                        .is_err()
                    {
                        break;
                    }
                    ctx.request_repaint();
                }
            })
            .expect("failed to spawn thumbnail loader thread");

        Self {
            tx: req_tx,
            rx: res_rx,
            in_flight: HashSet::new(),
            cache: HashMap::new(),
            lru: VecDeque::new(),
        }
    }

    fn drain_ready(&mut self, ctx: &egui::Context) {
        while let Ok(res) = self.rx.try_recv() {
            self.in_flight.remove(&res.hash);
            let handle = res
                .image
                .map(|img| ctx.load_texture(format!("thumb:{}", res.hash), img, TextureOptions::LINEAR));
            self.insert(res.hash, handle);
        }
    }

    fn insert(&mut self, hash: String, handle: Option<TextureHandle>) {
        if self.cache.len() >= MAX_CACHED_TEXTURES {
            if let Some(old) = self.lru.pop_front() {
                self.cache.remove(&old);
            }
        }
        self.lru.retain(|h| h != &hash);
        self.lru.push_back(hash.clone());
        self.cache.insert(hash, handle);
    }

    fn get_or_request(&mut self, hash: &str, thumb_path: PathBuf) -> Option<&TextureHandle> {
        if let Some(entry) = self.cache.get(hash) {
            return entry.as_ref();
        }
        if !self.in_flight.contains(hash) {
            self.in_flight.insert(hash.to_string());
            let _ = self.tx.send(ThumbRequest {
                hash: hash.to_string(),
                path: thumb_path,
            });
        }
        None
    }

    fn clear(&mut self) {
        self.cache.clear();
        self.lru.clear();
        self.in_flight.clear();
    }
}

struct LightboxState {
    media_id: i64,
    texture: Option<TextureHandle>,
    zoom: f32,
    pan: Vec2,
}

pub struct EsperApp {
    vault: Option<Vault>,
    records: Vec<MediaRecord>,
    tags: Vec<(String, usize)>,
    filter: QueryFilter,
    selected_ids: BTreeSet<i64>,
    last_clicked_index: Option<usize>,
    thumb_loader: AsyncThumbLoader,

    // Inspector inputs
    tag_input: String,
    comment_draft: String,
    comment_loaded_for: Option<i64>,
    move_subfolder_input: String,

    // Confirmation modals & Lightbox
    show_delete_confirm: bool,
    delete_files_too: bool,
    lightbox: Option<LightboxState>,

    // Status message
    status_line: String,
}

impl EsperApp {
    pub fn new(cc: &eframe::CreationContext<'_>, initial_root: Option<PathBuf>) -> Self {
        cc.egui_ctx.set_visuals(egui::Visuals::dark());
        let thumb_loader = AsyncThumbLoader::new(cc.egui_ctx.clone());

        let mut app = Self {
            vault: None,
            records: Vec::new(),
            tags: Vec::new(),
            filter: QueryFilter::default(),
            selected_ids: BTreeSet::new(),
            last_clicked_index: None,
            thumb_loader,
            tag_input: String::new(),
            comment_draft: String::new(),
            comment_loaded_for: None,
            move_subfolder_input: String::new(),
            show_delete_confirm: false,
            delete_files_too: false,
            lightbox: None,
            status_line: "Open a folder or external drive to initialize or load its .esper/ vault."
                .to_string(),
        };

        if let Some(root) = initial_root {
            app.open_vault(root);
        }

        app
    }

    fn open_vault(&mut self, root: PathBuf) {
        match Vault::open_or_init(&root) {
            Ok(v) => {
                self.status_line = format!("Opened vault: {}", root.display());
                self.vault = Some(v);
                self.selected_ids.clear();
                self.last_clicked_index = None;
                self.comment_loaded_for = None;
                self.lightbox = None;
                self.thumb_loader.clear();
                self.refresh_query();
            }
            Err(err) => {
                self.status_line = format!("Failed to open vault: {err:#}");
            }
        }
    }

    fn refresh_query(&mut self) {
        let Some(ref vault) = self.vault else {
            return;
        };
        match vault.query_media(&self.filter) {
            Ok(recs) => self.records = recs,
            Err(err) => self.status_line = format!("Query error: {err:#}"),
        }
        if let Ok(tags) = vault.list_tags_with_counts() {
            self.tags = tags;
        }
        // Keep selection valid against current results
        let valid: HashSet<i64> = self.records.iter().map(|r| r.id).collect();
        self.selected_ids.retain(|id| valid.contains(id));
    }

    fn run_scan(&mut self, relink: bool) {
        let Some(ref vault) = self.vault else {
            return;
        };
        match scan_vault(vault, relink) {
            Ok(r) => {
                self.status_line = format!(
                    "Scan complete: {} scanned, {} indexed, {} relinked, {} missing, {} errors.",
                    r.scanned, r.added_or_updated, r.relinked, r.marked_missing, r.errors
                );
                self.refresh_query();
            }
            Err(err) => {
                self.status_line = format!("Scan failed: {err:#}");
            }
        }
    }

    fn open_lightbox(&mut self, ctx: &egui::Context, media_id: i64) {
        let Some(ref vault) = self.vault else {
            return;
        };
        let Some(rec) = self.records.iter().find(|r| r.id == media_id) else {
            return;
        };
        let abs = vault.abs_path_for(&rec.rel_path);
        let tex = image::open(&abs).ok().map(|img| {
            let rgba = img.to_rgba8();
            let size = [rgba.width() as usize, rgba.height() as usize];
            let color = ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
            ctx.load_texture(format!("lightbox:{media_id}"), color, TextureOptions::LINEAR)
        });
        self.lightbox = Some(LightboxState {
            media_id,
            texture: tex,
            zoom: 1.0,
            pan: Vec2::ZERO,
        });
    }

    fn step_lightbox(&mut self, ctx: &egui::Context, delta: isize) {
        let Some(current_id) = self.lightbox.as_ref().map(|l| l.media_id) else {
            return;
        };
        let Some(pos) = self.records.iter().position(|r| r.id == current_id) else {
            return;
        };
        let next = (pos as isize + delta).clamp(0, self.records.len().saturating_sub(1) as isize) as usize;
        if next != pos {
            let next_id = self.records[next].id;
            self.selected_ids.clear();
            self.selected_ids.insert(next_id);
            self.last_clicked_index = Some(next);
            self.open_lightbox(ctx, next_id);
        }
    }

    fn handle_grid_click(&mut self, index: usize, id: i64, shift: bool, ctrl: bool) {
        if shift {
            if let Some(anchor) = self.last_clicked_index {
                let start = anchor.min(index);
                let end = anchor.max(index);
                if !ctrl {
                    self.selected_ids.clear();
                }
                for rec in &self.records[start..=end] {
                    self.selected_ids.insert(rec.id);
                }
            } else {
                self.selected_ids.clear();
                self.selected_ids.insert(id);
                self.last_clicked_index = Some(index);
            }
        } else if ctrl {
            if !self.selected_ids.remove(&id) {
                self.selected_ids.insert(id);
            }
            self.last_clicked_index = Some(index);
        } else {
            self.selected_ids.clear();
            self.selected_ids.insert(id);
            self.last_clicked_index = Some(index);
        }
        self.comment_loaded_for = None;
    }

    fn export_xmp_for_selection(&mut self, all_filtered: bool) {
        let Some(ref vault) = self.vault else {
            return;
        };
        let targets: Vec<MediaRecord> = if all_filtered {
            self.records.clone()
        } else {
            self.records
                .iter()
                .filter(|r| self.selected_ids.contains(&r.id))
                .cloned()
                .collect()
        };
        if targets.is_empty() {
            self.status_line = "No photos selected for XMP export.".to_string();
            return;
        }
        match xmp::export_sidecars(vault, &targets) {
            Ok(count) => {
                self.status_line = format!("Exported {count} XMP sidecar file(s).");
            }
            Err(err) => {
                self.status_line = format!("XMP export failed: {err:#}");
            }
        }
    }
}

impl eframe::App for EsperApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.thumb_loader.drain_ready(ctx);

        // Top toolbar
        egui::TopBottomPanel::top("top_bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading(RichText::new("ESPER").strong());
                ui.separator();

                if ui.button("Open Vault...").clicked() {
                    if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                        self.open_vault(dir);
                    }
                }
                if ui
                    .add_enabled(self.vault.is_some(), egui::Button::new("Scan"))
                    .clicked()
                {
                    self.run_scan(true);
                }

                ui.separator();
                ui.label("Search:");
                let search_resp = ui.add(
                    egui::TextEdit::singleline(&mut self.filter.search)
                        .hint_text("path, tag, comment, camera...")
                        .desired_width(220.0),
                );
                if search_resp.changed() {
                    self.refresh_query();
                }

                ui.label("Min ★:");
                for r in 0..=5 {
                    let label = if r == 0 { "All".to_string() } else { r.to_string() };
                    if ui
                        .selectable_label(self.filter.min_rating == r, label)
                        .clicked()
                    {
                        self.filter.min_rating = r;
                        self.refresh_query();
                    }
                }

                if ui
                    .checkbox(&mut self.filter.include_missing, "Show missing")
                    .changed()
                {
                    self.refresh_query();
                }
            });
        });

        // Bottom status bar
        egui::TopBottomPanel::bottom("status_bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(&self.status_line);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(format!(
                        "{} shown · {} selected",
                        self.records.len(),
                        self.selected_ids.len()
                    ));
                });
            });
        });

        // Left tag sidebar
        egui::SidePanel::left("tag_sidebar")
            .default_width(200.0)
            .show(ctx, |ui| {
                ui.heading("Tags");
                ui.separator();
                if ui
                    .selectable_label(self.filter.tag.is_none(), "All Photos")
                    .clicked()
                {
                    self.filter.tag = None;
                    self.refresh_query();
                }
                ScrollArea::vertical().show(ui, |ui| {
                    let tags_snapshot = self.tags.clone();
                    for (name, count) in tags_snapshot {
                        let is_selected = self
                            .filter
                            .tag
                            .as_deref()
                            .map(|t| t.eq_ignore_ascii_case(&name))
                            .unwrap_or(false);
                        if ui
                            .selectable_label(is_selected, format!("{name} ({count})"))
                            .clicked()
                        {
                            self.filter.tag = Some(name);
                            self.refresh_query();
                        }
                    }
                });
            });

        // Right inspector panel
        egui::SidePanel::right("inspector")
            .default_width(260.0)
            .show(ctx, |ui| {
                ui.heading("Inspector");
                ui.separator();

                let sel_ids: Vec<i64> = self.selected_ids.iter().copied().collect();
                if sel_ids.is_empty() {
                    ui.label("Select one or more photos.");
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("Tips:\n• Shift-click for range select\n• Ctrl/Cmd-click to toggle\n• Double-click to open Lightbox")
                            .weak(),
                    );
                    if self.vault.is_some() {
                        ui.add_space(12.0);
                        if ui.button("Export XMP for All Shown").clicked() {
                            self.export_xmp_for_selection(true);
                        }
                    }
                    return;
                }

                if sel_ids.len() == 1 {
                    if let Some(rec) = self.records.iter().find(|r| r.id == sel_ids[0]) {
                        ui.label(RichText::new(&rec.rel_path).strong());
                        if let (Some(w), Some(h)) = (rec.width, rec.height) {
                            ui.label(format!("{w}×{h} · {:.1} KB", rec.file_size as f64 / 1024.0));
                        }
                        if let Some(ref cam) = rec.camera {
                            ui.label(format!("Camera: {cam}"));
                        }
                        if let Some(ref dt) = rec.taken_at {
                            ui.label(format!("Taken: {dt}"));
                        }
                        ui.label(
                            RichText::new(format!(
                                "BLAKE3: {}…",
                                &rec.file_hash[..rec.file_hash.len().min(12)]
                            ))
                            .weak(),
                        );
                        if self.comment_loaded_for != Some(rec.id) {
                            self.comment_draft = rec.comment.clone();
                            self.comment_loaded_for = Some(rec.id);
                        }
                    }
                } else {
                    ui.label(RichText::new(format!("{} photos selected", sel_ids.len())).strong());
                }

                ui.separator();
                ui.label("Rating:");
                ui.horizontal(|ui| {
                    for r in 0..=5 {
                        let label = if r == 0 { "0".to_string() } else { format!("{r}★") };
                        if ui.small_button(label).clicked() {
                            if let Some(ref vault) = self.vault {
                                let _ = vault.set_rating(&sel_ids, r);
                                self.refresh_query();
                            }
                        }
                    }
                });

                ui.separator();
                ui.label("Tags (batch):");
                ui.horizontal(|ui| {
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.tag_input)
                            .hint_text("add tag...")
                            .desired_width(140.0),
                    );
                    let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    if (ui.button("Add").clicked() || enter) && !self.tag_input.trim().is_empty() {
                        let tag = self.tag_input.trim().to_string();
                        if let Some(ref vault) = self.vault {
                            let _ = vault.add_tag(&sel_ids, &tag);
                            self.tag_input.clear();
                            self.refresh_query();
                        }
                    }
                });

                if sel_ids.len() == 1 {
                    let current_tags = self
                        .records
                        .iter()
                        .find(|r| r.id == sel_ids[0])
                        .map(|r| r.tags.clone())
                        .unwrap_or_default();
                    ui.horizontal_wrapped(|ui| {
                        for tag in current_tags {
                            if ui.small_button(format!("{tag} ×")).clicked() {
                                if let Some(ref vault) = self.vault {
                                    let _ = vault.remove_tag(&sel_ids, &tag);
                                    self.refresh_query();
                                }
                            }
                        }
                    });
                }

                ui.separator();
                ui.label("Comment:");
                ui.add(
                    egui::TextEdit::multiline(&mut self.comment_draft)
                        .desired_rows(3)
                        .desired_width(f32::INFINITY),
                );
                if ui.button("Save Comment").clicked() {
                    if let Some(ref vault) = self.vault {
                        let _ = vault.set_comment(&sel_ids, &self.comment_draft);
                        self.status_line = format!("Saved comment on {} photo(s).", sel_ids.len());
                        self.refresh_query();
                    }
                }

                ui.separator();
                ui.label("Move to subfolder:");
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.move_subfolder_input)
                            .hint_text("e.g. 2026-selects")
                            .desired_width(145.0),
                    );
                    if ui.button("Move").clicked() {
                        let dest = self.move_subfolder_input.trim().to_string();
                        if let Some(ref vault) = self.vault {
                            match vault.move_media_to_subfolder(&sel_ids, &dest) {
                                Ok(n) => {
                                    self.status_line = format!("Moved {n} photo(s) to '{dest}'.");
                                    self.move_subfolder_input.clear();
                                    self.refresh_query();
                                }
                                Err(err) => self.status_line = format!("Move failed: {err:#}"),
                            }
                        }
                    }
                });

                ui.separator();
                if ui.button("Export XMP Sidecar(s)").clicked() {
                    self.export_xmp_for_selection(false);
                }
                if ui
                    .button(RichText::new("Delete Selected...").color(Color32::from_rgb(240, 110, 110)))
                    .clicked()
                {
                    self.show_delete_confirm = true;
                }
            });

        // Central virtualized thumbnail grid
        egui::CentralPanel::default().show(ctx, |ui| {
            if self.vault.is_none() {
                ui.centered_and_justified(|ui| {
                    ui.label("Click \"Open Vault...\" to open a photo folder or external drive.");
                });
                return;
            }
            if self.records.is_empty() {
                ui.centered_and_justified(|ui| {
                    ui.label("No matching photos. Click \"Scan\" to index this folder in place.");
                });
                return;
            }

            let avail_width = ui.available_width().max(THUMB_TILE_SIZE);
            let cols = ((avail_width + THUMB_TILE_GAP) / (THUMB_TILE_SIZE + THUMB_TILE_GAP))
                .floor()
                .max(1.0) as usize;
            let total_rows = self.records.len().div_ceil(cols);
            let row_height = THUMB_TILE_SIZE + 30.0 + THUMB_TILE_GAP;

            let mut clicked: Option<(usize, i64, bool, bool)> = None;
            let mut double_clicked: Option<i64> = None;

            ScrollArea::vertical().show_rows(ui, row_height, total_rows, |ui, row_range| {
                for row in row_range {
                    ui.horizontal(|ui| {
                        for col in 0..cols {
                            let idx = row * cols + col;
                            if idx >= self.records.len() {
                                break;
                            }
                            let rec = &self.records[idx];
                            let selected = self.selected_ids.contains(&rec.id);
                            let (rect, resp) = ui.allocate_exact_size(
                                Vec2::new(THUMB_TILE_SIZE, THUMB_TILE_SIZE + 26.0),
                                Sense::click(),
                            );

                            let bg = if selected {
                                Color32::from_rgb(52, 92, 148)
                            } else if rec.is_missing {
                                Color32::from_rgb(78, 42, 42)
                            } else {
                                Color32::from_rgb(38, 38, 42)
                            };
                            ui.painter().rect_filled(rect, 6.0, bg);

                            let img_rect = Rect::from_min_size(
                                rect.min + Vec2::new(4.0, 4.0),
                                Vec2::splat(THUMB_TILE_SIZE - 8.0),
                            );

                            if let Some(ref vault) = self.vault {
                                let thumb_path = vault.thumb_path_for(&rec.file_hash);
                                if let Some(tex) =
                                    self.thumb_loader.get_or_request(&rec.file_hash, thumb_path)
                                {
                                    let tex_size = tex.size_vec2();
                                    let scale = (img_rect.width() / tex_size.x)
                                        .min(img_rect.height() / tex_size.y);
                                    let draw_size = tex_size * scale;
                                    let draw_rect = Rect::from_center_size(img_rect.center(), draw_size);
                                    ui.painter().image(
                                        tex.id(),
                                        draw_rect,
                                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                        Color32::WHITE,
                                    );
                                } else {
                                    ui.painter().rect_filled(
                                        img_rect,
                                        4.0,
                                        Color32::from_rgb(52, 52, 58),
                                    );
                                }
                            }

                            let file_name = rec
                                .rel_path
                                .rsplit('/')
                                .next()
                                .unwrap_or(&rec.rel_path);
                            let label = if rec.rating > 0 {
                                format!("{} · {}★", file_name, rec.rating)
                            } else {
                                file_name.to_string()
                            };
                            ui.painter().text(
                                Pos2::new(rect.left() + 6.0, rect.bottom() - 12.0),
                                egui::Align2::LEFT_CENTER,
                                label,
                                egui::FontId::proportional(11.5),
                                Color32::from_rgb(230, 230, 235),
                            );

                            if resp.clicked() {
                                let mods = ui.input(|i| i.modifiers);
                                clicked = Some((
                                    idx,
                                    rec.id,
                                    mods.shift,
                                    mods.command || mods.ctrl,
                                ));
                            }
                            if resp.double_clicked() {
                                double_clicked = Some(rec.id);
                            }
                        }
                    });
                    ui.add_space(THUMB_TILE_GAP);
                }
            });

            if let Some((idx, id, shift, ctrl)) = clicked {
                self.handle_grid_click(idx, id, shift, ctrl);
            }
            if let Some(id) = double_clicked {
                self.open_lightbox(ctx, id);
            }
        });

        // Delete confirmation modal
        if self.show_delete_confirm {
            let count = self.selected_ids.len();
            egui::Window::new("Confirm Delete")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.label(format!("Remove {count} selected photo(s) from the catalog?"));
                    ui.checkbox(&mut self.delete_files_too, "Also delete files (and .xmp) from disk");
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("Cancel").clicked() {
                            self.show_delete_confirm = false;
                            self.delete_files_too = false;
                        }
                        if ui
                            .button(RichText::new("Confirm").color(Color32::from_rgb(245, 100, 100)))
                            .clicked()
                        {
                            let ids: Vec<i64> = self.selected_ids.iter().copied().collect();
                            if let Some(ref vault) = self.vault {
                                match vault.delete_media(&ids, self.delete_files_too) {
                                    Ok(n) => {
                                        self.status_line = format!("Removed {n} photo(s).");
                                        self.selected_ids.clear();
                                        self.refresh_query();
                                    }
                                    Err(err) => self.status_line = format!("Delete failed: {err:#}"),
                                }
                            }
                            self.show_delete_confirm = false;
                            self.delete_files_too = false;
                        }
                    });
                });
        }

        // Lightbox overlay
        if self.lightbox.is_some() {
            let mut close = false;
            let mut step = 0isize;
            if ctx.input(|i| i.key_pressed(Key::Escape)) {
                close = true;
            }
            if ctx.input(|i| i.key_pressed(Key::ArrowLeft)) {
                step = -1;
            }
            if ctx.input(|i| i.key_pressed(Key::ArrowRight)) {
                step = 1;
            }

            egui::Window::new("Lightbox")
                .collapsible(false)
                .resizable(true)
                .default_size(Vec2::new(980.0, 680.0))
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        if ui.button("← Prev").clicked() {
                            step = -1;
                        }
                        if ui.button("Next →").clicked() {
                            step = 1;
                        }
                        if let Some(ref mut lb) = self.lightbox {
                            if ui.button("Reset Zoom").clicked() {
                                lb.zoom = 1.0;
                                lb.pan = Vec2::ZERO;
                            }
                            ui.label(format!("{:.0}%", lb.zoom * 100.0));
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Close (Esc)").clicked() {
                                close = true;
                            }
                        });
                    });
                    ui.separator();

                    if let Some(ref mut lb) = self.lightbox {
                        let avail = ui.available_size();
                        let (rect, resp) = ui.allocate_exact_size(avail, Sense::drag());
                        if resp.dragged() {
                            lb.pan += resp.drag_delta();
                        }
                        if resp.hovered() {
                            let scroll = ui.input(|i| i.raw_scroll_delta.y);
                            if scroll != 0.0 {
                                lb.zoom = (lb.zoom * (1.0 + scroll * 0.002)).clamp(0.2, 8.0);
                            }
                        }
                        ui.painter()
                            .rect_filled(rect, 4.0, Color32::from_rgb(18, 18, 22));
                        if let Some(ref tex) = lb.texture {
                            let tex_size = tex.size_vec2();
                            let fit = (rect.width() / tex_size.x).min(rect.height() / tex_size.y);
                            let draw_size = tex_size * fit * lb.zoom;
                            let draw_rect =
                                Rect::from_center_size(rect.center() + lb.pan, draw_size);
                            ui.painter().image(
                                tex.id(),
                                draw_rect,
                                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                Color32::WHITE,
                            );
                        } else {
                            ui.painter().text(
                                rect.center(),
                                egui::Align2::CENTER_CENTER,
                                "Unable to load full-resolution image.",
                                egui::FontId::proportional(16.0),
                                Color32::LIGHT_GRAY,
                            );
                        }
                    }
                });

            if close {
                self.lightbox = None;
            } else if step != 0 {
                self.step_lightbox(ctx, step);
            }
        }
    }
}
