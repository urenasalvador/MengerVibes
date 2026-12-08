// SPDX-License-Identifier: GPL-3.0-only

//! The program's own Open and Save dialog, drawn by egui as a modal over the window. It replaces
//! the Windows file dialog: no extra thread, no COM, and the render keeps running behind it.

use std::path::{Path, PathBuf};

use egui::{Color32, Key};

/// Recent folders remembered between sessions.
const RECENT_MAX: usize = 8;
const LIST_HEIGHT: f32 = 320.0;
const RECENT_FILE: &str = "recent_folders.json";
const FAVORITES_FILE: &str = "favorite_folders.json";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Open,
    Save,
}

/// The files the dialog lists, such as `Filter { name: "MengerVibes project", extensions: &["menger"] }`.
/// Saving adds the first extension when the name has none of them.
#[derive(Clone, Copy)]
pub(crate) struct Filter {
    pub name: &'static str,
    pub extensions: &'static [&'static str],
}

impl Filter {
    fn matches(&self, path: &Path) -> bool {
        path.extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| self.extensions.iter().any(|known| known.eq_ignore_ascii_case(extension)))
    }

    fn label(&self) -> String {
        let patterns: Vec<String> = self.extensions.iter().map(|extension| format!("*.{extension}")).collect();
        format!("{} ({})", self.name, patterns.join(", "))
    }
}

pub(crate) enum Outcome {
    Chosen(PathBuf),
    Cancelled,
}

struct Entry {
    name: String,
    path: PathBuf,
    folder: bool,
}

enum Action {
    Go(PathBuf),
    Select(PathBuf, bool),
    Activate(PathBuf, bool),
    Accept,
    Replace,
    KeepFile,
    Cancel,
    ToggleFavorite,
}

/// One open dialog. `P` says what the chosen path is for; the caller gets it back with
/// `into_purpose` once `ui` returns an outcome.
pub(crate) struct FileBrowser<P> {
    purpose: P,
    mode: Mode,
    title: String,
    filter: Filter,
    dir: PathBuf,
    path_text: String,
    name: String,
    entries: Vec<Entry>,
    selected: Option<PathBuf>,
    drives: Vec<PathBuf>,
    recent: Vec<PathBuf>,
    favorites: Vec<PathBuf>,
    error: Option<String>,
    replace: Option<PathBuf>,
    focus_name: bool,
}

impl<P> FileBrowser<P> {
    /// `start` is a folder, or a file whose folder opens with its name in the name field. Without
    /// one (or when it does not exist) the dialog opens in the most recent folder, else in the
    /// executable's folder.
    pub(crate) fn open(purpose: P, mode: Mode, title: &str, filter: Filter, start: Option<&Path>) -> Self {
        let recent: Vec<PathBuf> = load_folders(RECENT_FILE).into_iter().filter(|folder| folder.is_dir()).collect();
        let (dir, name) = match start {
            Some(path) if path.is_dir() => (Some(path.to_path_buf()), String::new()),
            Some(path) => (path.parent().filter(|parent| parent.is_dir()).map(Path::to_path_buf), file_name(path)),
            None => (None, String::new()),
        };
        let dir = dir
            .or_else(|| recent.first().cloned())
            .or_else(executable_dir)
            .or_else(home_dir)
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("/"));
        let mut browser = Self {
            purpose,
            mode,
            title: title.to_owned(),
            filter,
            dir: dir.clone(),
            path_text: String::new(),
            name,
            entries: Vec::new(),
            selected: None,
            drives: drives(),
            recent,
            favorites: load_folders(FAVORITES_FILE),
            error: None,
            replace: None,
            focus_name: true,
        };
        browser.go(dir);
        browser
    }

    pub(crate) fn into_purpose(self) -> P {
        self.purpose
    }

    /// Draws the dialog for this frame. `Some` when it ends: a path chosen, or cancelled
    /// (Cancel or Escape). A click outside does not close it.
    pub(crate) fn ui(&mut self, ctx: &egui::Context) -> Option<Outcome> {
        let mut action = None;
        egui::Modal::new(egui::Id::new("mengervibes_file_browser")).show(ctx, |ui| {
            ui.set_width((ctx.screen_rect().width() - 40.0).clamp(320.0, 640.0));
            ui.heading(&self.title);

            ui.horizontal(|ui| {
                egui::ComboBox::from_id_salt("file_browser_drive")
                    .width(70.0)
                    .selected_text(drive_label(&self.dir))
                    .show_ui(ui, |ui| {
                        for drive in &self.drives {
                            if ui.selectable_label(self.dir.starts_with(drive), drive.display().to_string()).clicked() {
                                action = Some(Action::Go(drive.clone()));
                            }
                        }
                    });
                let parent = self.dir.parent().map(Path::to_path_buf);
                if ui.add_enabled(parent.is_some(), egui::Button::new("Up")).on_hover_text("Up one folder").clicked()
                    && let Some(parent) = parent
                {
                    action = Some(Action::Go(parent));
                }
                let path = ui.add(egui::TextEdit::singleline(&mut self.path_text).desired_width(f32::INFINITY));
                if path.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter)) {
                    action = Some(Action::Go(PathBuf::from(self.path_text.trim().trim_matches('"'))));
                }
            });

            ui.horizontal(|ui| {
                let width = ((ui.available_width() - 150.0) / 2.0).max(80.0);
                for (label, salt, folders) in [
                    ("Favorites", "file_browser_favorites", &self.favorites),
                    ("Recent", "file_browser_recent", &self.recent),
                ] {
                    ui.add_enabled_ui(!folders.is_empty(), |ui| {
                        egui::ComboBox::from_id_salt(salt).width(width).selected_text(label).show_ui(ui, |ui| {
                            for folder in folders {
                                if ui.selectable_label(*folder == self.dir, folder.display().to_string()).clicked() {
                                    action = Some(Action::Go(folder.clone()));
                                }
                            }
                        });
                    });
                }
                let favorite = self.favorites.contains(&self.dir);
                if ui.button(if favorite { "Remove favorite" } else { "Add favorite" })
                    .on_hover_text("Add or remove the current folder in Favorites")
                    .clicked()
                {
                    action = Some(Action::ToggleFavorite);
                }
            });

            ui.separator();
            let row_height = ui.spacing().interact_size.y;
            egui::ScrollArea::vertical()
                .max_height(LIST_HEIGHT)
                .min_scrolled_height(LIST_HEIGHT)
                .auto_shrink([false, false])
                .show_rows(ui, row_height, self.entries.len().max(1), |ui, rows| {
                    if self.entries.is_empty() {
                        ui.weak("No folders or matching files here");
                        return;
                    }
                    for entry in &self.entries[rows.start..rows.end.min(self.entries.len())] {
                        let text = if entry.folder { format!("📁 {}", entry.name) } else { entry.name.clone() };
                        let response = ui.selectable_label(self.selected.as_ref() == Some(&entry.path), text);
                        if response.double_clicked() {
                            action = Some(Action::Activate(entry.path.clone(), entry.folder));
                        } else if response.clicked() {
                            action = Some(Action::Select(entry.path.clone(), entry.folder));
                        }
                    }
                });

            ui.separator();
            ui.horizontal(|ui| {
                ui.label("File name:");
                let name = ui.add(egui::TextEdit::singleline(&mut self.name).desired_width(f32::INFINITY));
                if std::mem::take(&mut self.focus_name) {
                    name.request_focus();
                }
                if name.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter)) {
                    action = Some(Action::Accept);
                }
            });
            ui.weak(format!("Type: {}", self.filter.label()));
            if let Some(error) = &self.error {
                ui.colored_label(Color32::from_rgb(230, 90, 80), error);
            }

            ui.separator();
            if let Some(path) = &self.replace {
                ui.label(format!("{} already exists. Replace it?", file_name(path)));
                ui.horizontal(|ui| {
                    if ui.button("Replace").clicked() {
                        action = Some(Action::Replace);
                    }
                    if ui.button("No").clicked() {
                        action = Some(Action::KeepFile);
                    }
                });
            } else {
                ui.horizontal(|ui| {
                    let accept = match self.mode {
                        Mode::Open => "Open",
                        Mode::Save => "Save",
                    };
                    if ui.button(accept).clicked() {
                        action = Some(Action::Accept);
                    }
                    if ui.button("Cancel").clicked() {
                        action = Some(Action::Cancel);
                    }
                });
            }
        });
        if ctx.input(|input| input.key_pressed(Key::Escape)) {
            action = Some(if self.replace.is_some() { Action::KeepFile } else { Action::Cancel });
        }

        match action? {
            Action::Go(dir) => self.go(dir),
            Action::Select(path, folder) => {
                if !folder {
                    self.name = file_name(&path);
                }
                self.selected = Some(path);
            }
            Action::Activate(path, true) => self.go(path),
            Action::Activate(path, false) => {
                self.name = file_name(&path);
                return self.accept();
            }
            Action::Accept => return self.accept(),
            Action::Replace => {
                if let Some(path) = self.replace.take() {
                    return Some(self.finish(path));
                }
            }
            Action::KeepFile => self.replace = None,
            Action::Cancel => return Some(Outcome::Cancelled),
            Action::ToggleFavorite => {
                if let Some(index) = self.favorites.iter().position(|folder| *folder == self.dir) {
                    self.favorites.remove(index);
                } else {
                    self.favorites.push(self.dir.clone());
                }
                save_folders(FAVORITES_FILE, &self.favorites);
            }
        }
        None
    }

    fn go(&mut self, dir: PathBuf) {
        match list(&dir, &self.filter) {
            Ok(entries) => {
                self.entries = entries;
                self.path_text = dir.display().to_string();
                self.dir = dir;
                self.selected = None;
                self.replace = None;
                self.error = None;
            }
            Err(error) => {
                self.error = Some(format!("Cannot open {}: {error}", dir.display()));
                self.path_text = self.dir.display().to_string();
            }
        }
    }

    fn accept(&mut self) -> Option<Outcome> {
        let typed = self.name.trim().trim_matches('"');
        if typed.is_empty() {
            self.error = Some(match self.mode {
                Mode::Open => "Choose a file".into(),
                Mode::Save => "Type a file name".into(),
            });
            return None;
        }
        // An absolute name replaces the folder.
        let mut path = self.dir.join(typed);
        if path.is_dir() {
            self.name.clear();
            self.go(path);
            return None;
        }
        match self.mode {
            Mode::Open => {
                if !path.is_file() {
                    self.error = Some(format!("{} was not found", path.display()));
                    return None;
                }
            }
            Mode::Save => {
                if !self.filter.matches(&path)
                    && let Some(extension) = self.filter.extensions.first()
                {
                    let mut named = path.into_os_string();
                    named.push(format!(".{extension}"));
                    path = named.into();
                }
                if path.parent().is_none_or(|parent| !parent.is_dir()) {
                    self.error = Some(format!("The folder of {} does not exist", path.display()));
                    return None;
                }
                if path.exists() {
                    self.error = None;
                    self.replace = Some(path);
                    return None;
                }
            }
        }
        Some(self.finish(path))
    }

    fn finish(&mut self, path: PathBuf) -> Outcome {
        if let Some(folder) = path.parent() {
            self.remember(folder);
        }
        Outcome::Chosen(path)
    }

    /// Moves the folder to the front of the recent list and saves the list.
    fn remember(&mut self, folder: &Path) {
        self.recent.retain(|known| known != folder);
        self.recent.insert(0, folder.to_path_buf());
        self.recent.truncate(RECENT_MAX);
        save_folders(RECENT_FILE, &self.recent);
    }
}

/// Folders first, then the files the filter accepts, each by name ignoring case. Hidden and
/// system entries are left out.
fn list(dir: &Path, filter: &Filter) -> std::io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for item in std::fs::read_dir(dir)? {
        let Ok(item) = item else { continue };
        if hidden(&item) {
            continue;
        }
        let path = item.path();
        // Follows links, so a linked folder lists as a folder.
        let Ok(metadata) = std::fs::metadata(&path) else { continue };
        let folder = metadata.is_dir();
        if folder || filter.matches(&path) {
            entries.push(Entry { name: item.file_name().to_string_lossy().into_owned(), path, folder });
        }
    }
    entries.sort_by(|a, b| b.folder.cmp(&a.folder).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    Ok(entries)
}

#[cfg(windows)]
fn hidden(item: &std::fs::DirEntry) -> bool {
    use std::os::windows::fs::MetadataExt;
    const HIDDEN_OR_SYSTEM: u32 = 0x2 | 0x4;
    item.metadata().is_ok_and(|metadata| metadata.file_attributes() & HIDDEN_OR_SYSTEM != 0)
}

#[cfg(not(windows))]
fn hidden(item: &std::fs::DirEntry) -> bool {
    item.file_name().to_string_lossy().starts_with('.')
}

#[cfg(windows)]
fn drives() -> Vec<PathBuf> {
    (b'C'..=b'Z')
        .map(|letter| PathBuf::from(format!("{}:\\", letter as char)))
        .filter(|root| root.exists())
        .collect()
}

#[cfg(not(windows))]
fn drives() -> Vec<PathBuf> {
    vec![PathBuf::from("/")]
}

fn drive_label(dir: &Path) -> String {
    dir.ancestors().last().map(|root| root.display().to_string()).unwrap_or_default()
}

fn executable_dir() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(Path::to_path_buf).filter(|dir| dir.is_dir())
}

fn home_dir() -> Option<PathBuf> {
    let variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(variable).map(PathBuf::from).filter(|home| home.is_dir())
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
}

/// A file in `%APPDATA%\MengerVibes` on Windows; elsewhere under the config folder.
fn config_file(name: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    let base = std::env::var_os("APPDATA").map(PathBuf::from);
    #[cfg(not(windows))]
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")));
    base.map(|base| base.join("MengerVibes").join(name))
}

fn load_folders(name: &str) -> Vec<PathBuf> {
    config_file(name)
        .and_then(|file| std::fs::read(file).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// A list that cannot be written is only lost.
fn save_folders(name: &str, folders: &[PathBuf]) {
    let Some(file) = config_file(name) else { return };
    if let Some(parent) = file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_vec_pretty(folders) {
        let _ = std::fs::write(file, json);
    }
}
