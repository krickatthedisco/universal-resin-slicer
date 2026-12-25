//! Asking for files and folders.
//!
//! On a computer this is the system's own dialog, which waits for an
//! answer. Android has none that may wait: the system would hold for Amber
//! while Amber held for it. There Amber shows a browser of its own. Asking
//! opens it and returns nothing for now; once something is chosen the app
//! does the same thing again, and this time the answer is there. [`Ask`]
//! says which question an answer belongs to.

use crate::printer::PrintFormat;
use eframe::egui;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// What a file is being asked for.
#[derive(Clone, Debug, PartialEq)]
pub enum Ask {
    CameraPicture(String),
    CaseSave,
    ExportModel(u64),
    ExportPrint(Option<PrintFormat>),
    Font,
    LayerPicture,
    LithoFolder,
    LithoPicture(Option<usize>),
    LithoPictures,
    MeshExport,
    OpenModels,
    OpenPlate,
    OpenPrint,
    PlatesFolder,
    SavePlate,
    SvgNew,
    SvgReplace,
    TexturePicture,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    File,
    Files,
    Folder,
    Save,
}

struct Filter {
    name: String,
    /// Suffixes in lower case, without the dot.
    kinds: Vec<String>,
}

/// A question for a file or a folder, put together step by step.
pub struct FileDialog {
    ask: Ask,
    title: String,
    filters: Vec<Filter>,
    name: String,
    folder: Option<PathBuf>,
}

impl FileDialog {
    pub fn new(ask: Ask) -> Self {
        Self {
            ask,
            title: String::new(),
            filters: Vec::new(),
            name: String::new(),
            folder: None,
        }
    }

    pub fn set_title(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    pub fn add_filter(mut self, name: impl Into<String>, kinds: &[impl ToString]) -> Self {
        let mut list: Vec<String> = Vec::new();
        for kind in kinds {
            let kind = kind.to_string().to_ascii_lowercase();
            if !list.contains(&kind) {
                list.push(kind);
            }
        }
        self.filters.push(Filter {
            name: name.into(),
            kinds: list,
        });
        self
    }

    pub fn set_file_name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    pub fn set_directory(mut self, folder: impl Into<PathBuf>) -> Self {
        self.folder = Some(folder.into());
        self
    }

    pub fn pick_file(self) -> Option<PathBuf> {
        self.choose(Kind::File)?.into_iter().next()
    }

    pub fn pick_files(self) -> Option<Vec<PathBuf>> {
        self.choose(Kind::Files)
    }

    pub fn pick_folder(self) -> Option<PathBuf> {
        self.choose(Kind::Folder)?.into_iter().next()
    }

    pub fn save_file(self) -> Option<PathBuf> {
        self.choose(Kind::Save)?.into_iter().next()
    }

    #[cfg(not(target_os = "android"))]
    fn choose(self, kind: Kind) -> Option<Vec<PathBuf>> {
        if own_browser() {
            return self.browse(kind);
        }
        let mut dialog = rfd::FileDialog::new();
        if !self.title.is_empty() {
            dialog = dialog.set_title(self.title);
        }
        if !self.name.is_empty() {
            dialog = dialog.set_file_name(self.name);
        }
        if let Some(folder) = self.folder {
            dialog = dialog.set_directory(folder);
        }
        for filter in self.filters {
            // Some systems tell "STL" from "stl".
            let mut kinds = filter.kinds.clone();
            kinds.extend(filter.kinds.iter().map(|k| k.to_ascii_uppercase()));
            dialog = dialog.add_filter(filter.name, &kinds);
        }
        match kind {
            Kind::File => dialog.pick_file().map(|path| vec![path]),
            Kind::Files => dialog.pick_files(),
            Kind::Folder => dialog.pick_folder().map(|path| vec![path]),
            Kind::Save => dialog.save_file().map(|path| vec![path]),
        }
    }

    #[cfg(target_os = "android")]
    fn choose(self, kind: Kind) -> Option<Vec<PathBuf>> {
        self.browse(kind)
    }

    /// The answer when it is waiting, or else opens the browser.
    fn browse(self, kind: Kind) -> Option<Vec<PathBuf>> {
        STATE.with_borrow_mut(|state| {
            if let Some(path) = state.ready.take() {
                return Some(vec![path]);
            }
            if let Some(answer) = state.answer.take()
                && answer.ask == self.ask
            {
                return Some(answer.paths);
            }
            let folder = self
                .folder
                .clone()
                .or_else(|| state.last.clone())
                .filter(|dir| dir.is_dir())
                .unwrap_or_else(first_folder);
            state.open = Some(Browser {
                kind,
                name: self.name.clone(),
                dialog: self,
                folder,
                listed: None,
                filter: 0,
                chosen: Vec::new(),
                new_folder: None,
                trouble: None,
            });
            None
        })
    }
}

/// Whether to try the browser Android gets. `AMBER_FILE_BROWSER` turns it on
/// on a computer.
#[cfg(not(target_os = "android"))]
fn own_browser() -> bool {
    std::env::var_os("AMBER_FILE_BROWSER").is_some()
}

struct Answer {
    ask: Ask,
    paths: Vec<PathBuf>,
    /// Frames it has waited. One nothing asks for again is let go.
    waited: u8,
}

#[derive(Default)]
struct State {
    open: Option<Browser>,
    answer: Option<Answer>,
    /// The folder last chosen from.
    last: Option<PathBuf>,
    /// Given to the next question at once, when Amber is driven.
    ready: Option<PathBuf>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

/// Answers the next question for a file or folder before it is asked.
pub fn answer_next(path: PathBuf) {
    STATE.with_borrow_mut(|state| state.ready = Some(path));
}

/// Whether an answer to `ask` is waiting, for a button whose work goes on
/// where it was drawn.
pub fn ready(ask: &Ask) -> bool {
    STATE.with_borrow(|state| state.answer.as_ref().is_some_and(|a| a.ask == *ask))
}

/// Draws the browser when it is open. Returns the question just answered,
/// so the app can do again what asked it.
pub fn show(ctx: &egui::Context) -> Option<Ask> {
    STATE.with_borrow_mut(|state| {
        if let Some(answer) = &mut state.answer {
            answer.waited += 1;
            if answer.waited > 3 {
                state.answer = None;
            }
        }
        let browser = state.open.as_mut()?;
        let done = browser.show(ctx)?;
        let browser = state.open.take()?;
        ctx.request_repaint();
        let paths = done?;
        state.last = Some(browser.folder);
        let ask = browser.dialog.ask;
        state.answer = Some(Answer {
            ask: ask.clone(),
            paths,
            waited: 0,
        });
        Some(ask)
    })
}

struct Entry {
    name: String,
    folder: bool,
    size: u64,
}

struct Browser {
    kind: Kind,
    dialog: FileDialog,
    /// The name being typed for a file to save.
    name: String,
    folder: PathBuf,
    /// The folder's contents, and when they were read.
    listed: Option<(Instant, Result<Vec<Entry>, String>)>,
    filter: usize,
    chosen: Vec<String>,
    new_folder: Option<String>,
    trouble: Option<String>,
}

impl Browser {
    fn go(&mut self, folder: PathBuf) {
        self.folder = folder;
        self.listed = None;
        self.chosen.clear();
        self.new_folder = None;
        self.trouble = None;
    }

    fn list(&mut self) {
        let fresh = self
            .listed
            .as_ref()
            .is_some_and(|(at, _)| at.elapsed().as_secs() < 3);
        if !fresh {
            let found = entries(&self.folder);
            self.listed = Some((Instant::now(), found));
        }
    }

    /// Draws one frame: `Some(Some(paths))` once chosen, `Some(None)` when
    /// closed without choosing.
    fn show(&mut self, ctx: &egui::Context) -> Option<Option<Vec<PathBuf>>> {
        use egui_phosphor::regular as icon;
        self.list();
        let area = ctx.content_rect().size();
        let size = egui::vec2((area.x - 60.0).min(720.0), (area.y - 60.0).min(620.0));
        let mut done = None;
        let mut go = None;
        let modal = egui::Modal::new(egui::Id::unique("file-browser")).show(ctx, |ui| {
            ui.set_width(size.x);
            ui.set_height(size.y);
            ui.spacing_mut().interact_size.y = 30.0;
            ui.heading(self.heading());
            ui.horizontal_wrapped(|ui| {
                for (name, place) in places() {
                    if ui.selectable_label(self.folder == place, name).clicked() {
                        go = Some(place);
                    }
                }
            });
            ui.horizontal(|ui| {
                let up = self.folder.parent().map(Path::to_path_buf);
                if ui
                    .add_enabled(up.is_some(), egui::Button::new(icon::ARROW_UP))
                    .on_hover_text("Up a folder")
                    .clicked()
                {
                    go = up;
                }
                if matches!(self.kind, Kind::Save | Kind::Folder)
                    && ui
                        .button(icon::FOLDER_PLUS)
                        .on_hover_text("New folder")
                        .clicked()
                {
                    self.new_folder = Some(String::new());
                }
                ui.add(egui::Label::new(self.folder.display().to_string()).truncate());
            });
            if let Some(name) = &mut self.new_folder {
                let mut make = false;
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(name).hint_text("New folder's name"));
                    make = ui.button("Make").clicked();
                });
                if make {
                    let folder = self.folder.join(name.trim());
                    if good_name(name) && std::fs::create_dir(&folder).is_ok() {
                        go = Some(folder);
                    } else {
                        self.trouble = Some("Could not make that folder".into());
                    }
                }
            }
            #[cfg(target_os = "android")]
            if !crate::android::all_files_allowed() {
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    "Android has not let Amber see your files yet.",
                );
                if ui.button("Allow file access…").clicked() {
                    crate::android::ask_for_all_files();
                }
            }
            let bottom = if self.kind == Kind::Save { 118.0 } else { 52.0 };
            egui::ScrollArea::vertical()
                .max_height((ui.available_height() - bottom).max(60.0))
                .auto_shrink(false)
                .show(ui, |ui| self.rows(ui, &mut go));
            ui.separator();
            if self.kind == Kind::Save {
                ui.horizontal(|ui| {
                    ui.label("Name");
                    ui.add(egui::TextEdit::singleline(&mut self.name).desired_width(f32::INFINITY));
                });
            }
            self.filter_choice(ui);
            if let Some(trouble) = &self.trouble {
                ui.colored_label(ui.visuals().error_fg_color, trouble);
            }
            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked() {
                    done = Some(None);
                }
                let paths = self.paths();
                let replaces = self.kind == Kind::Save && paths.iter().any(|p| p.exists());
                let word = match self.kind {
                    Kind::Save if replaces => "Replace",
                    Kind::Save => "Save",
                    Kind::Folder => "Use this folder",
                    Kind::File | Kind::Files => "Open",
                };
                if ui
                    .add_enabled(!paths.is_empty(), egui::Button::new(word))
                    .clicked()
                {
                    done = Some(Some(paths));
                }
            });
        });
        if let Some(folder) = go {
            self.go(folder);
        }
        if done.is_none() && modal.should_close() {
            done = Some(None);
        }
        // Files come and go, and access may be granted while this is open.
        ctx.request_repaint_after(std::time::Duration::from_secs(3));
        done
    }

    fn heading(&self) -> &str {
        match self.kind {
            _ if !self.dialog.title.is_empty() => &self.dialog.title,
            Kind::File => "Open a file",
            Kind::Files => "Open files",
            Kind::Folder => "Choose a folder",
            Kind::Save => "Save as",
        }
    }

    fn rows(&mut self, ui: &mut egui::Ui, go: &mut Option<PathBuf>) {
        use egui_phosphor::regular as icon;
        let kinds = self.kinds_shown();
        let Some((_, listed)) = &self.listed else {
            return;
        };
        let list = match listed {
            Ok(list) => list,
            Err(why) => {
                ui.weak(format!("Cannot look in this folder: {why}"));
                return;
            }
        };
        let mut any = false;
        for entry in list {
            if !entry.folder && !kinds.is_empty() && !has_kind(&entry.name, &kinds) {
                continue;
            }
            any = true;
            let icon = if entry.folder {
                icon::FOLDER
            } else {
                icon::FILE
            };
            let picked = self.chosen.contains(&entry.name);
            let text = if entry.folder {
                format!("{icon}  {}", entry.name)
            } else {
                format!("{icon}  {}  ·  {}", entry.name, size_text(entry.size))
            };
            let row = egui::Button::selectable(picked, text)
                .truncate()
                .min_size(egui::vec2(ui.available_width(), 30.0));
            let enabled = entry.folder || self.kind != Kind::Folder;
            if !ui.add_enabled(enabled, row).clicked() {
                continue;
            }
            if entry.folder {
                *go = Some(self.folder.join(&entry.name));
            } else if self.kind == Kind::Save {
                self.name = entry.name.clone();
            } else if self.kind == Kind::File {
                self.chosen = vec![entry.name.clone()];
            } else if picked {
                self.chosen.retain(|name| *name != entry.name);
            } else {
                self.chosen.push(entry.name.clone());
            }
        }
        if !any {
            ui.weak(match self.kind {
                Kind::File | Kind::Files => "Nothing here to open",
                Kind::Folder | Kind::Save => "Nothing here yet",
            });
        }
    }

    /// The suffixes to list. Opening lists every kind asked for at once;
    /// saving lists the kind being written.
    fn kinds_shown(&self) -> Vec<String> {
        let filters = &self.dialog.filters;
        match self.kind {
            Kind::Save => filters
                .get(self.filter)
                .map_or(Vec::new(), |f| f.kinds.clone()),
            _ => filters.iter().flat_map(|f| f.kinds.clone()).collect(),
        }
    }

    fn filter_choice(&mut self, ui: &mut egui::Ui) {
        if self.kind != Kind::Save || self.dialog.filters.len() < 2 {
            return;
        }
        let before = self.filter;
        egui::ComboBox::from_id_salt("file-kind")
            .width(300.0)
            .selected_text(&self.dialog.filters[self.filter].name)
            .show_ui(ui, |ui| {
                for (i, filter) in self.dialog.filters.iter().enumerate() {
                    ui.selectable_value(&mut self.filter, i, &filter.name);
                }
            });
        if self.filter != before {
            let known: Vec<String> = self
                .dialog
                .filters
                .iter()
                .flat_map(|f| f.kinds.clone())
                .collect();
            if has_kind(&self.name, &known)
                && let Some((stem, _)) = self.name.rsplit_once('.')
            {
                self.name = stem.to_string();
            }
            self.name = with_kind(&self.name, &self.dialog.filters[self.filter].kinds);
        }
    }

    /// What pressing the button would choose.
    fn paths(&self) -> Vec<PathBuf> {
        match self.kind {
            Kind::Folder => vec![self.folder.clone()],
            Kind::File | Kind::Files => self.chosen.iter().map(|n| self.folder.join(n)).collect(),
            Kind::Save if !good_name(&self.name) => Vec::new(),
            Kind::Save => {
                let all: Vec<String> = self
                    .dialog
                    .filters
                    .iter()
                    .flat_map(|f| f.kinds.clone())
                    .collect();
                let name = self.name.trim();
                let name = if has_kind(name, &all) {
                    name.to_string()
                } else {
                    with_kind(name, &self.kinds_shown())
                };
                vec![self.folder.join(name)]
            }
        }
    }
}

/// Whether `name` can name a file inside a folder.
fn good_name(name: &str) -> bool {
    let name = name.trim();
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', '\0'])
}

fn has_kind(name: &str, kinds: &[String]) -> bool {
    let name = name.to_ascii_lowercase();
    kinds.iter().any(|kind| {
        name.strip_suffix(kind)
            .is_some_and(|stem| stem.ends_with('.'))
    })
}

/// `name` ending in the first of `kinds`, unless it ends in one already.
fn with_kind(name: &str, kinds: &[String]) -> String {
    match kinds.first() {
        Some(kind) if !has_kind(name, kinds) => format!("{name}.{kind}"),
        _ => name.to_string(),
    }
}

fn size_text(bytes: u64) -> String {
    if bytes >= 1_000_000 {
        format!("{:.1} MB", bytes as f64 / 1e6)
    } else {
        format!("{} kB", bytes.div_ceil(1000))
    }
}

/// What is in `folder`: folders first, each by name, without hidden ones.
fn entries(folder: &Path) -> Result<Vec<Entry>, String> {
    let mut list: Vec<Entry> = std::fs::read_dir(folder)
        .map_err(|err| err.to_string())?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            // Follows links, so a linked folder opens like any other.
            let about = std::fs::metadata(entry.path()).ok()?;
            (!name.starts_with('.')).then_some(Entry {
                name,
                folder: about.is_dir(),
                size: about.len(),
            })
        })
        .collect();
    list.sort_by_cached_key(|e| (!e.folder, e.name.to_lowercase()));
    Ok(list)
}

fn home() -> PathBuf {
    if cfg!(target_os = "android") {
        "/storage/emulated/0".into()
    } else {
        std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"))
    }
}

/// Folders one tap away.
fn places() -> Vec<(String, PathBuf)> {
    let home = home();
    let mut places: Vec<(String, PathBuf)> = Vec::new();
    for (name, folder) in [
        ("Downloads", "Download"),
        ("Downloads", "Downloads"),
        ("Documents", "Documents"),
        ("Pictures", "Pictures"),
    ] {
        let path = home.join(folder);
        if path.is_dir() && places.iter().all(|(shown, _)| shown != name) {
            places.push((name.to_string(), path));
        }
    }
    places.push(("All files".to_string(), home));
    places
}

fn first_folder() -> PathBuf {
    places().into_iter().next().map_or_else(home, |(_, p)| p)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn browser(kind: Kind, name: &str, filter: usize) -> Browser {
        let dialog = FileDialog::new(Ask::MeshExport)
            .add_filter("3MF", &["3mf"])
            .add_filter("Meshes", &["stl", "STL", "obj"]);
        Browser {
            kind,
            dialog,
            name: name.into(),
            folder: "/prints".into(),
            listed: None,
            filter,
            chosen: vec!["a.stl".into()],
            new_folder: None,
            trouble: None,
        }
    }

    #[test]
    fn a_saved_name_gets_the_suffix_of_its_kind() {
        let path = |name, filter| browser(Kind::Save, name, filter).paths();
        assert_eq!(path("ring", 0), [PathBuf::from("/prints/ring.3mf")]);
        assert_eq!(path("ring", 1), [PathBuf::from("/prints/ring.stl")]);
        // A suffix typed for another kind on offer is meant.
        assert_eq!(path("ring.OBJ", 0), [PathBuf::from("/prints/ring.OBJ")]);
        assert_eq!(path("v1.2", 0), [PathBuf::from("/prints/v1.2.3mf")]);
    }

    #[test]
    fn a_saved_name_cannot_leave_the_folder() {
        for name in ["", "  ", "..", "../x", "a/b", "a\\b"] {
            assert!(browser(Kind::Save, name, 0).paths().is_empty(), "{name:?}");
        }
    }

    #[test]
    fn an_answer_goes_to_its_own_question_once() {
        let put = |ask| {
            STATE.with_borrow_mut(|s| {
                s.answer = Some(Answer {
                    ask,
                    paths: vec!["/prints/a.stl".into()],
                    waited: 0,
                });
            });
        };
        put(Ask::ExportModel(7));
        assert!(ready(&Ask::ExportModel(7)) && !ready(&Ask::ExportModel(8)));
        let ask = || FileDialog::new(Ask::ExportModel(7)).browse(Kind::Save);
        assert_eq!(ask(), Some(vec![PathBuf::from("/prints/a.stl")]));
        assert_eq!(ask(), None);
        assert!(STATE.with_borrow(|s| s.open.is_some()));
        put(Ask::Font);
        assert_eq!(ask(), None);
    }

    #[test]
    fn folders_come_first_and_hidden_files_stay_hidden() {
        let dir = std::env::temp_dir().join(format!("amber-files-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("zeta")).unwrap();
        for name in ["b.stl", "A.stl", ".hidden"] {
            std::fs::write(dir.join(name), "x").unwrap();
        }
        let names: Vec<String> = entries(&dir).unwrap().into_iter().map(|e| e.name).collect();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(names, ["zeta", "A.stl", "b.stl"]);
    }
}
