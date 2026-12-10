//! Native editor and inspection surface for the R04 sealed society registry.
//! Compilation never executes source. All actual runs use the existing worker
//! and explicit run-approval dialog.
use crate::document::Document;
use camel_audio_runtime::{
    kernel::{
        contract::SocietyId,
        society::{
            Action as JournalAction, Budget, Check, Event, Flow, Input, Member, Publication,
            Registry, Report, Role, SocietyStatus, SocietyStore, Summary, Task,
        },
    },
    language::{CompiledProgram, Declaration},
};
use eframe::egui::{self, Color32};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

pub const LESSON_SOURCE: &str = include_str!("../templates/release_society.camel");
pub const LESSON_FLOW: &str = include_str!("../templates/release_society.flow.json");
const MAX_FLOW_BYTES: usize = 256 * 1024;

pub fn is_flow(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.to_ascii_lowercase().ends_with(".flow.json"))
}

pub fn companion_flow(source: &Path) -> PathBuf {
    source.with_extension("flow.json")
}

pub fn companion_source(flow: &Path) -> Option<PathBuf> {
    let name = flow.file_name()?.to_str()?;
    if !is_flow(flow) {
        return None;
    }
    Some(flow.with_file_name(format!(
        "{}.camel",
        &name[..name.len() - ".flow.json".len()]
    )))
}

pub fn parse_flow(text: &str) -> Result<Flow, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if text.len() > MAX_FLOW_BYTES {
        return Err("Society flow exceeds 256 KiB.".into());
    }
    serde_json::from_str(text).map_err(|error| {
        format!(
            "Invalid society JSON: {error}. A flow is a JSON object, not Camel source. Use the template or fix the indicated line."
        )
    })
}

pub fn matches_lesson(declarations: &[Declaration]) -> bool {
    [
        "AssessCorrectness",
        "AssessSecurity",
        "AssessPerformance",
        "AssessReliability",
        "AssessMaintainability",
        "Coordinate",
        "VerifyRelease",
    ]
    .iter()
    .all(|name| {
        declarations
            .iter()
            .any(|d| d.kind == "workflow" && d.name == *name)
    })
}

fn budget() -> Budget {
    Budget {
        steps: 3000,
        tasks: 2,
        tool_calls: 8,
        tokens: 1024,
    }
}

pub fn starter_flow() -> String {
    pretty(&Flow {
        version: 1,
        name: "new-society".into(),
        supervisor: "supervisor".into(),
        members: vec![Member {
            id: "supervisor".into(),
            role: Role::Supervisor,
            parent: None,
            agent: None,
            capabilities: Vec::new(),
            budget: Budget {
                steps: 24000,
                tasks: 16,
                tool_calls: 64,
                tokens: 30000,
            },
        }],
        tasks: Vec::new(),
        parallelism: 2,
        max_fan_out: 6,
        max_actions: 32,
        max_rejections: 0,
        wall_timeout_ms: 120000,
        publication: Publication {
            source_task: String::new(),
            supervisor_task: String::new(),
            evidence_tasks: Vec::new(),
            checks: Vec::new(),
        },
    })
}

fn pretty<T: serde::Serialize>(value: &T) -> String {
    // All flow/registry values are serde JSON data and finite integer fields.
    serde_json::to_string_pretty(value).unwrap_or_default()
}

fn write_new_json<T: serde::Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
    serde_json::to_writer_pretty(&mut file, value).map_err(|e| e.to_string())?;
    file.write_all(b"\n").map_err(|e| e.to_string())?;
    file.as_file().sync_all().map_err(|e| e.to_string())?;
    file.persist_noclobber(path)
        .map_err(|e| e.error.to_string())?;
    Ok(())
}

#[derive(Clone)]
pub struct CompileReceipt {
    pub source: PathBuf,
    pub flow: PathBuf,
    pub registry: PathBuf,
    pub registry_id: String,
    pub database: PathBuf,
    pub source_text: String,
    pub flow_text: String,
}

impl CompileReceipt {
    pub fn check_files(&self) -> Result<(), String> {
        check_saved(&self.source, &self.source_text)?;
        check_saved(&self.flow, &self.flow_text)?;
        let registry = Registry::read(&self.registry).map_err(|e| e.to_string())?;
        if registry.id != self.registry_id || registry.flow != parse_flow(&self.flow_text)? {
            return Err("Compiled registry changed; compile again.".into());
        }
        Ok(())
    }
}

fn check_saved(path: &Path, expected: &str) -> Result<(), String> {
    let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if bytes != expected.as_bytes() {
        return Err(format!(
            "{} changed on disk. Save/reopen and compile again.",
            path.display()
        ));
    }
    Ok(())
}

fn compile_saved(
    source: PathBuf,
    flow: PathBuf,
    database: PathBuf,
    source_text: String,
    flow_text: String,
) -> Result<CompileReceipt, String> {
    check_saved(&source, &source_text)?;
    check_saved(&flow, &flow_text)?;
    let definition = parse_flow(&flow_text)?;
    let program = CompiledProgram::load(&source).map_err(|e| e.to_string())?;
    let registry = Registry::compile(&program, definition).map_err(|e| e.to_string())?;
    check_saved(&source, &source_text)?;
    check_saved(&flow, &flow_text)?;
    let parent = source.parent().ok_or("Missing source directory")?;
    let directory = parent.join(".camel");
    fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
    let path = directory.join(format!("{}.registry.json", registry.id));
    if path.exists() {
        let existing = Registry::read(&path).map_err(|e| e.to_string())?;
        if existing != registry {
            return Err("Registry filename is occupied by different data; remove or relocate that file explicitly.".into());
        }
    } else if let Err(error) = write_new_json(&path, &registry) {
        // Concurrent identical compilation is safe, but never overwrite.
        if !path.exists() || Registry::read(&path).ok().as_ref() != Some(&registry) {
            return Err(error);
        }
    }
    if let Some(parent) = database.parent() {
        if !parent.as_os_str().is_empty() && !parent.is_dir() {
            return Err("The private society database directory does not exist.".into());
        }
    }
    Ok(CompileReceipt {
        source,
        flow,
        registry: path,
        registry_id: registry.id,
        database,
        source_text,
        flow_text,
    })
}

#[derive(Clone, Copy)]
pub enum ManagerAction {
    ChooseSource,
    ChooseFlow,
    OpenFiles,
    NewFlow,
    NewLesson,
    Models,
    Compile { launch: bool },
    Stop,
}

enum WorkResult {
    Compiled(Result<CompileReceipt, String>, bool),
    Exported(Result<PathBuf, String>),
}

#[derive(Clone, Copy)]
enum Section {
    Inputs(usize),
    Checks(usize),
    Publication,
}

struct SectionDraft {
    target: Section,
    base: String,
    text: String,
}

#[derive(Default)]
struct History {
    summaries: Vec<Summary>,
    selected: Option<SocietyId>,
    events: Vec<Event>,
    report: Option<Report>,
}

fn inspect_history(database: &Path, selected: Option<SocietyId>) -> Result<History, String> {
    if !database.is_file() {
        return Ok(History::default());
    }
    let store = SocietyStore::open_inspection(database).map_err(|e| e.to_string())?;
    let summaries = store.list(100).map_err(|e| e.to_string())?;
    let selected = selected.or_else(|| summaries.first().map(|run| run.id.clone()));
    let (events, report) = if let Some(id) = &selected {
        let summary = store.inspect(id).map_err(|e| e.to_string())?;
        let events = store.events(id, 0, 1000).map_err(|e| e.to_string())?;
        let report = if summary.status == SocietyStatus::Running {
            None
        } else {
            Some(store.report(id).map_err(|e| e.to_string())?)
        };
        (events, report)
    } else {
        (Vec::new(), None)
    };
    Ok(History {
        summaries,
        selected,
        events,
        report,
    })
}

struct HistoryReply {
    database: PathBuf,
    selected: Option<SocietyId>,
    result: Result<History, String>,
}

#[derive(Default)]
pub struct SocietyManager {
    pub open: bool,
    pub source: Option<PathBuf>,
    pub flow: Option<PathBuf>,
    pub database: String,
    pub message: Option<String>,
    work: Option<Receiver<WorkResult>>,
    receipt: Option<CompileReceipt>,
    launch: Option<CompileReceipt>,
    section: Option<SectionDraft>,
    confirm_template: bool,
    bulk_model: String,
    history: History,
    history_receiver: Option<Receiver<HistoryReply>>,
    history_error: Option<String>,
    history_path: Option<PathBuf>,
    selected: Option<SocietyId>,
    refresh_at: Option<Instant>,
    history_visible: bool,
}

impl SocietyManager {
    pub fn open_for(&mut self, active: Option<&Path>) {
        self.open = true;
        if self.work.is_some() {
            return;
        }
        if let Some(path) = active {
            if is_flow(path) {
                self.set_flow(path.to_path_buf());
            } else if path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("camel"))
            {
                self.set_source(path.to_path_buf());
            }
        }
    }

    pub fn set_source(&mut self, path: PathBuf) {
        if self.source.as_ref() == Some(&path) {
            return;
        }
        self.flow = Some(companion_flow(&path));
        self.database = path
            .parent()
            .unwrap_or(Path::new("."))
            .join(".camel")
            .join(format!(
                "{}.society.sqlite",
                path.file_stem().unwrap_or_default().to_string_lossy()
            ))
            .to_string_lossy()
            .into_owned();
        self.source = Some(path);
        self.reset_selection();
    }

    pub fn set_flow(&mut self, path: PathBuf) {
        if self.flow.as_ref() == Some(&path) {
            return;
        }
        if let Some(source) = companion_source(&path).and_then(|source| source.canonicalize().ok())
        {
            self.set_source(source);
        }
        self.flow = Some(path);
        self.reset_selection();
    }

    fn reset_selection(&mut self) {
        self.receipt = None;
        self.launch = None;
        self.section = None;
        self.confirm_template = false;
        self.bulk_model.clear();
        self.message = None;
        self.history = History::default();
        self.history_error = None;
        self.history_path = None;
        self.selected = None;
        self.refresh_at = None;
    }

    pub fn busy(&self) -> bool {
        self.work.is_some()
    }

    pub fn database_path(&self) -> Result<PathBuf, String> {
        if self.database.trim().is_empty() || self.database.trim() == ":memory:" {
            return Err("Enter a persistent, private society SQLite path.".into());
        }
        let path = PathBuf::from(self.database.trim());
        if path.is_absolute() {
            Ok(path)
        } else {
            Ok(self
                .source
                .as_deref()
                .and_then(Path::parent)
                .unwrap_or(Path::new("."))
                .join(path))
        }
    }

    pub fn compile(
        &mut self,
        source: PathBuf,
        flow: PathBuf,
        source_text: String,
        flow_text: String,
        launch: bool,
    ) {
        if self.busy() || self.section.is_some() {
            return;
        }
        let database = match self.database_path() {
            Ok(path) => path,
            Err(error) => {
                self.message = Some(error);
                return;
            }
        };
        self.receipt = None;
        self.message = Some("Validating source, typed handoffs, budgets and graph…".into());
        let (tx, rx) = mpsc::channel();
        match thread::Builder::new()
            .name("studio-society-compile".into())
            .spawn(move || {
                let result = compile_saved(source, flow, database, source_text, flow_text);
                let _ = tx.send(WorkResult::Compiled(result, launch));
            }) {
            Ok(_) => self.work = Some(rx),
            Err(error) => self.message = Some(error.to_string()),
        }
    }

    pub fn take_launch(&mut self) -> Option<CompileReceipt> {
        self.launch.take()
    }

    pub fn follow_new_run(&mut self) {
        self.selected = None;
        self.history = History::default();
        self.refresh_at = None;
        self.history_error = None;
        self.history_visible = true;
    }

    fn poll_work(&mut self) {
        let Some(receiver) = &self.work else {
            return;
        };
        match receiver.try_recv() {
            Ok(WorkResult::Compiled(result, launch)) => {
                self.work = None;
                match result {
                    Ok(receipt) => {
                        self.message = Some(format!(
                            "Compiled and sealed registry: {}",
                            receipt.registry.display()
                        ));
                        if launch {
                            self.launch = Some(receipt.clone());
                        }
                        self.receipt = Some(receipt);
                    }
                    Err(error) => self.message = Some(format!("Compile failed: {error}")),
                }
            }
            Ok(WorkResult::Exported(result)) => {
                self.work = None;
                self.message = Some(match result {
                    Ok(path) => format!("Verified artifact exported to {}", path.display()),
                    Err(error) => format!("Export failed: {error}"),
                });
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => {
                self.work = None;
                self.message = Some("Society operation stopped unexpectedly.".into());
            }
        }
    }

    fn poll_history(&mut self) {
        if let Some(receiver) = &self.history_receiver {
            match receiver.try_recv() {
                Ok(reply) => {
                    self.history_receiver = None;
                    if self.history_path.as_ref() == Some(&reply.database)
                        && self.selected == reply.selected
                    {
                        match reply.result {
                            Ok(history) => {
                                self.history = history;
                                self.history_error = None;
                            }
                            Err(error) => self.history_error = Some(error),
                        }
                    } else {
                        self.refresh_at = None;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.history_receiver = None;
                    self.history_error = Some("History reader stopped unexpectedly.".into());
                }
            }
        }
    }

    fn refresh_history(&mut self) {
        let database = match self.database_path() {
            Ok(path) => path,
            Err(error) => {
                self.history_error = Some(error);
                return;
            }
        };
        if self.history_path.as_ref() != Some(&database) {
            self.history_path = Some(database.clone());
            self.history = History::default();
            self.selected = None;
            self.refresh_at = None;
            self.history_error = None;
        }
        if self.history_receiver.is_some()
            || self
                .refresh_at
                .is_some_and(|time| time.elapsed() < Duration::from_secs(1))
        {
            return;
        }
        self.refresh_at = Some(Instant::now());
        let selected = self.selected.clone();
        let (tx, rx) = mpsc::channel();
        match thread::Builder::new()
            .name("studio-society-history".into())
            .spawn(move || {
                let result = inspect_history(&database, selected.clone());
                let _ = tx.send(HistoryReply {
                    database,
                    selected,
                    result,
                });
            }) {
            Ok(_) => self.history_receiver = Some(rx),
            Err(error) => self.history_error = Some(error.to_string()),
        }
    }

    fn export_artifact(&mut self, destination: PathBuf) {
        if self.busy() {
            return;
        }
        let Some(id) = self.history.selected.clone() else {
            return;
        };
        let Ok(database) = self.database_path() else {
            return;
        };
        if self.history_path.as_ref() != Some(&database) {
            self.message =
                Some("Refresh history for the selected database before exporting.".into());
            return;
        }
        let (tx, rx) = mpsc::channel();
        match thread::Builder::new()
            .name("studio-society-export".into())
            .spawn(move || {
                let result = (|| {
                    let store =
                        SocietyStore::open_inspection(&database).map_err(|e| e.to_string())?;
                    let artifact = store.artifact(&id).map_err(|e| e.to_string())?;
                    write_new_json(&destination, &artifact)?;
                    Ok(destination)
                })();
                let _ = tx.send(WorkResult::Exported(result));
            }) {
            Ok(_) => {
                self.work = Some(rx);
                self.message = Some("Rechecking artifact receipts and durable evidence…".into());
            }
            Err(error) => self.message = Some(error.to_string()),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        root: &Path,
        flow_doc: Option<&mut Document>,
        declarations: &[Declaration],
        agent_models: &mut BTreeMap<String, String>,
        models: &[String],
        endpoint: &mut String,
        running: bool,
    ) -> Option<ManagerAction> {
        self.poll_work();
        self.poll_history();
        if self.busy() || self.history_receiver.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if !self.open {
            return None;
        }
        if running || self.history_visible {
            self.refresh_history();
            ctx.request_repaint_after(Duration::from_secs(1));
        }
        let mut open = self.open;
        let mut action = None;
        let editable = !running && !self.busy();
        egui::Window::new("Society Manager")
            .open(&mut open)
            .default_size([980.0, 730.0])
            .min_size([650.0, 450.0])
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().id_salt("society-manager-scroll").show(ui, |ui| {
                    ui.heading("Source and flow");
                    ui.weak("Camel source executes; flow JSON defines the organization. Compile validates both without calling agents.");
                    ui.horizontal_wrapped(|ui| {
                        if ui.add_enabled(editable, egui::Button::new("Choose Camel source…")).clicked() {
                            action = Some(ManagerAction::ChooseSource);
                        }
                        if ui.add_enabled(editable, egui::Button::new("Choose flow JSON…")).clicked() {
                            action = Some(ManagerAction::ChooseFlow);
                        }
                        if ui.add_enabled(editable, egui::Button::new("Open selected files")).clicked() {
                            action = Some(ManagerAction::OpenFiles);
                        }
                        if ui.add_enabled(editable && self.source.is_some(), egui::Button::new("New companion flow")).clicked() {
                            action = Some(ManagerAction::NewFlow);
                        }
                        if ui.add_enabled(editable, egui::Button::new("Create Lesson 7 example…")).clicked() {
                            action = Some(ManagerAction::NewLesson);
                        }
                    });
                    ui.label(format!("Source: {}", path_label(self.source.as_deref())));
                    ui.label(format!("Flow: {}", path_label(self.flow.as_deref())));
                    let mut endpoint_changed = false;
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Model service");
                        endpoint_changed = ui.add_enabled(editable, egui::TextEdit::singleline(endpoint).desired_width(260.0)).changed();
                        if ui.add_enabled(editable, egui::Button::new("Manage models…")).clicked() {
                            action = Some(ManagerAction::Models);
                        }
                    });
                    ui.weak("All agents use the configured inference server; each can select a different advertised model ID.");
                    let models = if endpoint_changed { &[] } else { models };
                    ui.horizontal(|ui| {
                        ui.label("Private society database");
                        let changed = ui.add_enabled(editable, egui::TextEdit::singleline(&mut self.database).desired_width(340.0)).changed();
                        if changed {
                            self.history = History::default();
                            self.history_path = None;
                            self.selected = None;
                            self.refresh_at = None;
                            self.history_error = None;
                        }
                        if ui.add_enabled(editable, egui::Button::new("Browse…")).clicked() {
                            if let Some(path) = rfd::FileDialog::new().set_directory(root).add_filter("SQLite database", &["sqlite", "db"]).pick_file() {
                                self.database = path.to_string_lossy().into_owned();
                                self.history = History::default();
                                self.history_path = None;
                                self.selected = None;
                                self.refresh_at = None;
                                self.history_error = None;
                            }
                        }
                    });
                    let valid_json = flow_doc.as_ref().is_some_and(|doc| parse_flow(&doc.text).is_ok());
                    ui.horizontal_wrapped(|ui| {
                        let ready = editable && valid_json && self.source.is_some() && self.section.is_none();
                        if ui.add_enabled(ready, egui::Button::new("Save & compile")).clicked() {
                            action = Some(ManagerAction::Compile { launch: false });
                        }
                        if ui.add_enabled(ready, egui::Button::new("Save, compile & run…")).clicked() {
                            action = Some(ManagerAction::Compile { launch: true });
                        }
                        if ui.add_enabled(running, egui::Button::new("Stop active run")).clicked() {
                            action = Some(ManagerAction::Stop);
                        }
                    });
                    ui.weak("Run opens the existing capability approval dialog. Society mode uses its own durable ledger, not legacy checkpoint/cassette or standalone durable-job settings.");
                    if self.busy() {
                        ui.spinner();
                    }
                    if let Some(message) = &self.message {
                        ui.label(message);
                    }
                    if let Some(receipt) = &self.receipt {
                        ui.weak(format!("Last compiled registry: {} (changes require recompilation)", receipt.registry_id));
                    }
                    ui.separator();
                    if let Some(doc) = flow_doc {
                        ui.add_enabled_ui(editable, |ui| {
                            self.edit_flow(ui, doc, declarations, agent_models, models);
                        });
                    } else {
                        ui.label("Open or create the flow file to edit it here. Unsaved editor changes stay in the same document.");
                    }
                    ui.separator();
                    egui::CollapsingHeader::new("Live execution and saved history")
                        .id_salt("society-history")
                        .default_open(true)
                        .show(ui, |ui| {
                            self.history_visible = true;
                            self.history_ui(ui, root);
                        });
                });
            });
        self.open = open;
        action
    }

    fn edit_flow(
        &mut self,
        ui: &mut egui::Ui,
        doc: &mut Document,
        declarations: &[Declaration],
        agent_models: &mut BTreeMap<String, String>,
        models: &[String],
    ) {
        ui.horizontal_wrapped(|ui| {
            ui.strong("Flow definition");
            if doc.dirty() {
                ui.weak("Unsaved changes");
            }
            if ui.button("Use Lesson 7 flow template…").clicked() {
                self.confirm_template = true;
            }
            if ui.button("Format JSON").clicked() {
                if let Ok(flow) = parse_flow(&doc.text) {
                    doc.text = pretty(&flow);
                }
            }
        });
        if self.confirm_template {
            ui.label("Replace the flow editor text with the fixed 500-check Lesson 7 template? This does not write to disk until saved.");
            if !matches_lesson(declarations) {
                ui.weak("The selected source does not currently expose every Lesson 7 workflow; use the matching example source or check the source first.");
            }
            ui.horizontal(|ui| {
                if ui.button("Replace editor text").clicked() {
                    doc.text = LESSON_FLOW.into();
                    self.section = None;
                    self.receipt = None;
                    self.confirm_template = false;
                }
                if ui.button("Keep current text").clicked() {
                    self.confirm_template = false;
                }
            });
        }
        let mut flow = match parse_flow(&doc.text) {
            Ok(flow) => flow,
            Err(error) => {
                ui.colored_label(Color32::from_rgb(165, 55, 45), error);
                ui.weak("Edit the JSON in its file tab, or use the template above. Invalid text is preserved.");
                return;
            }
        };
        if let Some(draft) = &mut self.section {
            let mut close = false;
            ui.strong("Edit typed JSON section");
            ui.weak("Apply the section to the flow before compiling. Other file edits invalidate this draft.");
            ui.add(
                egui::TextEdit::multiline(&mut draft.text)
                    .code_editor()
                    .desired_rows(10)
                    .desired_width(f32::INFINITY),
            );
            if doc.text != draft.base {
                ui.label(
                    "The flow changed outside this section editor. Discard and reopen the section.",
                );
            } else if ui.button("Apply section").clicked() {
                match apply_section(&mut flow, draft.target, &draft.text) {
                    Ok(()) => {
                        doc.text = pretty(&flow);
                        self.receipt = None;
                        close = true;
                        self.message = None;
                    }
                    Err(error) => self.message = Some(format!("Invalid section: {error}")),
                }
            }
            if ui.button("Discard section edits").clicked() {
                close = true;
            }
            if close {
                self.section = None;
            }
            return;
        }
        if flow.members.len() > 32 || flow.tasks.len() > 32 {
            ui.colored_label(Color32::from_rgb(165, 55, 45), "The engine supports at most 32 members and 32 tasks. Reduce the definition in the JSON editor.");
            return;
        }
        let before = flow.clone();
        ui.horizontal_wrapped(|ui| {
            ui.label("Set one model for all assigned agents");
            egui::ComboBox::from_id_salt("society-bulk-model")
                .selected_text(if self.bulk_model.is_empty() {
                    "Choose model"
                } else {
                    self.bulk_model.as_str()
                })
                .show_ui(ui, |ui| {
                    for model in models {
                        ui.selectable_value(&mut self.bulk_model, model.clone(), model);
                    }
                });
            ui.add(egui::TextEdit::singleline(&mut self.bulk_model).hint_text("Exact model ID"));
            if ui
                .add_enabled(
                    !self.bulk_model.trim().is_empty(),
                    egui::Button::new("Apply to all"),
                )
                .clicked()
            {
                for agent in flow
                    .members
                    .iter()
                    .filter_map(|member| member.agent.as_ref())
                {
                    agent_models.insert(agent.clone(), self.bulk_model.trim().to_owned());
                }
            }
        });
        let mut section = None;
        ui.horizontal(|ui| {
            ui.label("Name");
            ui.text_edit_singleline(&mut flow.name);
            ui.label("Root supervisor");
            ui.text_edit_singleline(&mut flow.supervisor);
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("Parallelism");
            ui.add(egui::DragValue::new(&mut flow.parallelism).range(1..=8));
            ui.label("Fan-out");
            ui.add(egui::DragValue::new(&mut flow.max_fan_out).range(1..=8));
            ui.label("Actions");
            ui.add(egui::DragValue::new(&mut flow.max_actions).range(1..=512));
            ui.label("Repairs");
            ui.add(egui::DragValue::new(&mut flow.max_rejections).range(0..=96));
            ui.label("Deadline (ms)");
            ui.add(egui::DragValue::new(&mut flow.wall_timeout_ms).range(1000..=600000));
        });
        graph(ui, &flow);
        egui::CollapsingHeader::new("Members, agent assignments and authority")
            .id_salt("society-members")
            .default_open(true)
            .show(ui, |ui| {
                members_ui(ui, &mut flow, declarations, agent_models, models)
            });
        egui::CollapsingHeader::new("Tasks, handoffs, budgets and repair")
            .id_salt("society-tasks")
            .default_open(true)
            .show(ui, |ui| {
                section = tasks_ui(ui, &mut flow, declarations);
            });
        egui::CollapsingHeader::new("Publication and independent verification")
            .id_salt("society-publication")
            .default_open(true)
            .show(ui, |ui| {
                ui.label(format!(
                    "Source: {} · Supervisor: {}",
                    flow.publication.source_task, flow.publication.supervisor_task
                ));
                ui.label(format!(
                    "{} evidence tasks · {} required checks",
                    flow.publication.evidence_tasks.len(),
                    flow.publication.checks.len()
                ));
                for gate in &flow.publication.checks {
                    ui.label(format!(
                        "{} / {}: {}",
                        gate.task,
                        gate.check.id,
                        pretty(&gate.check.predicate)
                    ));
                }
                if ui.button("Edit publication contract").clicked() {
                    section = Some(Section::Publication);
                }
            });
        if flow != before {
            doc.text = pretty(&flow);
            self.receipt = None;
        }
        if let Some(target) = section {
            let text = match target {
                Section::Inputs(index) => flow.tasks.get(index).map(|task| pretty(&task.inputs)),
                Section::Checks(index) => flow.tasks.get(index).map(|task| pretty(&task.checks)),
                Section::Publication => Some(pretty(&flow.publication)),
            };
            if let Some(text) = text {
                self.section = Some(SectionDraft {
                    target,
                    base: doc.text.clone(),
                    text,
                });
            }
        }
    }

    fn history_ui(&mut self, ui: &mut egui::Ui, root: &Path) {
        ui.weak("Read-only journal inspection. A running or blocked society has no exportable artifact. Do not restart interrupted graphs blindly.");
        ui.horizontal_wrapped(|ui| {
            if ui.button("Refresh history").clicked() {
                self.refresh_at = None;
                self.refresh_history();
            }
            if ui.button("Follow newest run").clicked() {
                self.follow_new_run();
            }
            if self.history_receiver.is_some() {
                ui.spinner();
            }
        });
        if let Some(error) = &self.history_error {
            ui.colored_label(Color32::from_rgb(165, 55, 45), error);
        }
        let mut selected = self.selected.clone();
        egui::ComboBox::from_id_salt("society-history-id")
            .selected_text(
                selected
                    .as_ref()
                    .map(ToString::to_string)
                    .unwrap_or_else(|| "Follow newest".into()),
            )
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut selected, None, "Follow newest");
                for run in &self.history.summaries {
                    ui.selectable_value(
                        &mut selected,
                        Some(run.id.clone()),
                        format!("{} · {:?}", run.id, run.status),
                    );
                }
            });
        if selected != self.selected {
            self.selected = selected;
            self.refresh_at = None;
            self.history.selected = None;
            self.history.events.clear();
            self.history.report = None;
        }
        if let Some(id) = &self.history.selected {
            ui.horizontal_wrapped(|ui| {
                ui.monospace(id.to_string());
                if ui.small_button("Copy ID").clicked() {
                    ui.ctx().copy_text(id.to_string());
                }
            });
            if let Some(run) = self.history.summaries.iter().find(|run| &run.id == id) {
                ui.strong(format!("Status: {:?}", run.status));
            }
        } else {
            ui.weak("No saved run selected.");
        }
        let mut task_states = BTreeMap::new();
        for event in &self.history.events {
            match &event.data {
                JournalAction::Dispatch { task, .. } => {
                    task_states.insert(task.as_str(), "running");
                }
                JournalAction::Verify { task, passed, .. } => {
                    task_states
                        .insert(task.as_str(), if *passed { "accepted" } else { "rejected" });
                }
                JournalAction::Repair { task, .. } => {
                    task_states.insert(task.as_str(), "repair queued");
                }
                _ => {}
            }
        }
        if !task_states.is_empty() {
            ui.horizontal_wrapped(|ui| {
                for (task, state) in task_states {
                    ui.label(format!("{task}: {state}"));
                }
            });
        }
        egui::CollapsingHeader::new(format!("Journal ({} events)", self.history.events.len()))
            .id_salt("society-event-list")
            .default_open(true)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("society-event-scroll")
                    .max_height(240.0)
                    .show(ui, |ui| {
                        for event in &self.history.events {
                            ui.label(format!(
                                "#{} · {}",
                                event.sequence,
                                event_label(&event.data)
                            ));
                        }
                    });
            });
        if let Some(report) = &self.history.report {
            ui.strong(format!("Terminal report: {:?}", report.status));
            if let Some(reason) = &report.reason {
                ui.label(reason);
            }
            for task in &report.tasks {
                egui::CollapsingHeader::new(format!(
                    "{} · {}",
                    task.task,
                    if task.accepted { "accepted" } else { "blocked" }
                ))
                .id_salt(("task-report", &task.task))
                .show(ui, |ui| {
                    for attempt in &task.attempts {
                        ui.label(format!(
                            "Attempt {} · {:?} · {}",
                            attempt.ordinal, attempt.status, attempt.job_id
                        ));
                        for check in &attempt.verification {
                            ui.label(format!(
                                "{}: {}",
                                check.check,
                                if check.passed { "PASS" } else { "FAIL" }
                            ));
                        }
                        if let Some(class) = &attempt.failure_class {
                            ui.label(format!("Failure: {class:?}"));
                        }
                    }
                });
            }
            for check in &report.publication_checks {
                ui.label(format!(
                    "Publication {} / {}: {}",
                    check.task,
                    check.check,
                    if check.passed { "PASS" } else { "FAIL" }
                ));
            }
            ui.horizontal_wrapped(|ui| {
                if ui.button("Copy report JSON").clicked() {
                    ui.ctx().copy_text(pretty(report));
                }
            });
            let accepted = report.status == SocietyStatus::Accepted;
            if ui
                .add_enabled(
                    accepted && !self.busy(),
                    egui::Button::new("Export verified artifact…"),
                )
                .clicked()
            {
                if let Some(path) = rfd::FileDialog::new()
                    .set_directory(root)
                    .set_file_name("verified-artifact.json")
                    .add_filter("JSON", &["json"])
                    .save_file()
                {
                    self.export_artifact(path);
                }
            }
        }
    }
}

fn path_label(path: Option<&Path>) -> String {
    path.map(|p| p.display().to_string())
        .unwrap_or_else(|| "Not selected".into())
}

fn apply_section(flow: &mut Flow, section: Section, text: &str) -> Result<(), String> {
    if text.len() > MAX_FLOW_BYTES {
        return Err("Section exceeds 256 KiB.".into());
    }
    match section {
        Section::Inputs(index) => {
            let value: Vec<Input> = serde_json::from_str(text).map_err(|e| e.to_string())?;
            flow.tasks
                .get_mut(index)
                .ok_or("Task no longer exists")?
                .inputs = value;
        }
        Section::Checks(index) => {
            let value: Vec<Check> = serde_json::from_str(text).map_err(|e| e.to_string())?;
            flow.tasks
                .get_mut(index)
                .ok_or("Task no longer exists")?
                .checks = value;
        }
        Section::Publication => {
            flow.publication = serde_json::from_str(text).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn event_label(action: &JournalAction) -> String {
    match action {
        JournalAction::Start { registry_id } => format!("Started registry {registry_id}"),
        JournalAction::Dispatch {
            task,
            member,
            ordinal,
            ..
        } => format!("Dispatch {task} → {member} (attempt {ordinal})"),
        JournalAction::Verify {
            task,
            ordinal,
            passed,
            ..
        } => format!(
            "Verify {task} #{ordinal}: {}",
            if *passed { "PASS" } else { "FAIL" }
        ),
        JournalAction::Repair {
            task,
            ordinal,
            failed,
        } => format!("Repair {task} #{ordinal}: {}", failed.join(", ")),
        JournalAction::Finalize { .. } => "Finalized verified artifact".into(),
        JournalAction::Block { reason } => format!("Blocked: {reason}"),
    }
}

fn edit_budget(ui: &mut egui::Ui, value: &mut Budget) {
    ui.horizontal_wrapped(|ui| {
        ui.label("Steps");
        ui.add(egui::DragValue::new(&mut value.steps).range(1..=100000));
        ui.label("Tasks");
        ui.add(egui::DragValue::new(&mut value.tasks).range(1..=64));
        ui.label("Tool calls");
        ui.add(egui::DragValue::new(&mut value.tool_calls).range(1..=256));
        ui.label("Tokens");
        ui.add(egui::DragValue::new(&mut value.tokens).range(1..=32768));
    });
}

fn members_ui(
    ui: &mut egui::Ui,
    flow: &mut Flow,
    declarations: &[Declaration],
    agent_models: &mut BTreeMap<String, String>,
    models: &[String],
) {
    let ids: Vec<String> = flow.members.iter().map(|m| m.id.clone()).collect();
    let mut remove = None;
    for (index, member) in flow.members.iter_mut().enumerate() {
        egui::CollapsingHeader::new(format!("{} · {:?}", member.id, member.role))
            .id_salt(("member", index))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label("Identity");
                    ui.text_edit_singleline(&mut member.id);
                    egui::ComboBox::from_id_salt(("member-role", index))
                        .selected_text(format!("{:?}", member.role))
                        .show_ui(ui, |ui| {
                            for role in [
                                Role::Supervisor,
                                Role::Researcher,
                                Role::Planner,
                                Role::Builder,
                                Role::Reviewer,
                                Role::Worker,
                            ] {
                                ui.selectable_value(&mut member.role, role, format!("{role:?}"));
                            }
                        });
                });
                egui::ComboBox::from_id_salt(("member-parent", index))
                    .selected_text(member.parent.as_deref().unwrap_or("None (root)"))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut member.parent, None, "None (root)");
                        for id in &ids {
                            if id != &member.id {
                                ui.selectable_value(&mut member.parent, Some(id.clone()), id);
                            }
                        }
                    });
                egui::ComboBox::from_id_salt(("member-agent", index))
                    .selected_text(member.agent.as_deref().unwrap_or("Deterministic member"))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut member.agent, None, "Deterministic member");
                        for agent in declarations.iter().filter(|d| d.kind == "agent") {
                            ui.selectable_value(
                                &mut member.agent,
                                Some(agent.name.clone()),
                                &agent.name,
                            );
                        }
                    });
                if let Some(agent) = &member.agent {
                    let selected = agent_models.entry(agent.clone()).or_default();
                    ui.label("Model override (same as workflow inspector)");
                    egui::ComboBox::from_id_salt(("member-model", index))
                        .selected_text(if selected.is_empty() {
                            "Use source model"
                        } else {
                            selected.as_str()
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(selected, String::new(), "Use source model");
                            for model in models {
                                ui.selectable_value(selected, model.clone(), model);
                            }
                        });
                    ui.add(egui::TextEdit::singleline(selected).hint_text("Exact model ID"));
                }
                ui.label("Delegated capabilities (still require run approval)");
                ui.horizontal_wrapped(|ui| {
                    for capability in [
                        "model",
                        "file-read",
                        "file-write",
                        "network",
                        "shell",
                        "microphone",
                        "memory-read",
                        "memory-write",
                    ] {
                        let mut granted = member.capabilities.iter().any(|cap| cap == capability);
                        if ui.checkbox(&mut granted, capability).changed() {
                            if granted {
                                member.capabilities.push(capability.into());
                            } else {
                                member.capabilities.retain(|cap| cap != capability);
                            }
                        }
                    }
                });
                ui.weak("Member allocation, including all delegated child allocations");
                edit_budget(ui, &mut member.budget);
                if ui.small_button("Remove member").clicked() {
                    remove = Some(index);
                }
            });
    }
    if let Some(index) = remove {
        flow.members.remove(index);
    }
    if ui
        .add_enabled(flow.members.len() < 32, egui::Button::new("Add member"))
        .clicked()
    {
        let id = unique_id("member", &ids);
        flow.members.push(Member {
            id,
            role: Role::Worker,
            parent: Some(flow.supervisor.clone()),
            agent: None,
            capabilities: Vec::new(),
            budget: budget(),
        });
    }
    if let Some(root) = flow.members.iter().find(|m| m.id == flow.supervisor) {
        let mut reserved = [0u64; 4];
        for task in &flow.tasks {
            let count = u64::from(task.max_repairs) + 1;
            for (sum, value) in reserved.iter_mut().zip([
                task.budget.steps,
                task.budget.tasks,
                task.budget.tool_calls,
                task.budget.tokens,
            ]) {
                *sum += u64::from(value) * count;
            }
        }
        ui.label(format!(
            "Whole-society task attempts reserve steps {}/{}, tasks {}/{}, tools {}/{}, tokens {}/{}.",
            reserved[0], root.budget.steps, reserved[1], root.budget.tasks,
            reserved[2], root.budget.tool_calls, reserved[3], root.budget.tokens
        ));
        ui.weak("Compiler also checks each parent/child reservation, authority, and worst-case repairs.");
    }
}

fn tasks_ui(ui: &mut egui::Ui, flow: &mut Flow, declarations: &[Declaration]) -> Option<Section> {
    let ids: Vec<String> = flow.tasks.iter().map(|task| task.id.clone()).collect();
    let mut remove = None;
    let mut section = None;
    for (index, task) in flow.tasks.iter_mut().enumerate() {
        egui::CollapsingHeader::new(format!("{} → {}", task.id, task.entry))
            .id_salt(("society-task", index))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label("Task ID");
                    ui.text_edit_singleline(&mut task.id);
                    egui::ComboBox::from_id_salt(("task-member", index))
                        .selected_text(&task.member)
                        .show_ui(ui, |ui| {
                            for member in &flow.members {
                                ui.selectable_value(
                                    &mut task.member,
                                    member.id.clone(),
                                    &member.id,
                                );
                            }
                        });
                    egui::ComboBox::from_id_salt(("task-entry", index))
                        .selected_text(&task.entry)
                        .show_ui(ui, |ui| {
                            for declaration in declarations.iter().filter(|d| d.kind == "workflow")
                            {
                                ui.selectable_value(
                                    &mut task.entry,
                                    declaration.name.clone(),
                                    &declaration.name,
                                );
                            }
                        });
                });
                if let Some(declaration) = declarations
                    .iter()
                    .find(|d| d.kind == "workflow" && d.name == task.entry)
                {
                    let params = declaration
                        .parameters
                        .iter()
                        .map(|p| format!("{} {}", p.ty, p.name))
                        .collect::<Vec<_>>();
                    ui.weak(format!("Expected inputs: ({})", params.join(", ")));
                }
                ui.label("Dependencies");
                ui.horizontal_wrapped(|ui| {
                    for id in &ids {
                        if id == &task.id {
                            continue;
                        }
                        let mut depends = task.depends_on.contains(id);
                        if ui.checkbox(&mut depends, id).changed() {
                            if depends {
                                task.depends_on.push(id.clone());
                            } else {
                                task.depends_on.retain(|d| d != id);
                            }
                        }
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .button(format!("Edit {} inputs", task.inputs.len()))
                        .clicked()
                    {
                        section = Some(Section::Inputs(index));
                    }
                    if ui
                        .button(format!("Edit {} checks", task.checks.len()))
                        .clicked()
                    {
                        section = Some(Section::Checks(index));
                    }
                });
                for input in &task.inputs {
                    ui.weak(match input {
                        Input::Literal { value } => format!("Literal: {value}"),
                        Input::FromTask { task } => format!("Handoff from {task}"),
                    });
                }
                for check in &task.checks {
                    ui.weak(format!("Check {}: {}", check.id, pretty(&check.predicate)));
                }
                ui.weak("Per-attempt allocation");
                edit_budget(ui, &mut task.budget);
                ui.horizontal_wrapped(|ui| {
                    ui.label("Max repairs");
                    ui.add(egui::DragValue::new(&mut task.max_repairs).range(0..=3));
                    if task.max_repairs == 0 {
                        task.repair_entry = None;
                    } else {
                        let repair = task.repair_entry.get_or_insert_with(String::new);
                        egui::ComboBox::from_id_salt(("task-repair", index))
                            .selected_text(repair.as_str())
                            .show_ui(ui, |ui| {
                                for declaration in
                                    declarations.iter().filter(|d| d.kind == "workflow")
                                {
                                    ui.selectable_value(
                                        repair,
                                        declaration.name.clone(),
                                        &declaration.name,
                                    );
                                }
                            });
                    }
                });
                if ui.small_button("Remove task").clicked() {
                    remove = Some(index);
                }
            });
    }
    if let Some(index) = remove {
        flow.tasks.remove(index);
        section = None;
    }
    if ui
        .add_enabled(flow.tasks.len() < 32, egui::Button::new("Add task"))
        .clicked()
    {
        flow.tasks.push(Task {
            id: unique_id("task", &ids),
            member: flow.supervisor.clone(),
            entry: String::new(),
            depends_on: Vec::new(),
            inputs: Vec::new(),
            budget: budget(),
            checks: Vec::new(),
            repair_entry: None,
            max_repairs: 0,
        });
    }
    section
}

fn unique_id(prefix: &str, ids: &[String]) -> String {
    (1..=33)
        .map(|index| format!("{prefix}-{index}"))
        .find(|name| !ids.contains(name))
        .unwrap_or_else(|| format!("{prefix}-new"))
}

/// Dependency layers, not runtime waves. No graph drawing on cyclic/invalid graphs.
fn layers(flow: &Flow) -> Result<Vec<Vec<&Task>>, String> {
    if flow.tasks.len() > 32 {
        return Err("More than 32 tasks.".into());
    }
    let ids: BTreeSet<_> = flow.tasks.iter().map(|t| t.id.as_str()).collect();
    if ids.len() != flow.tasks.len()
        || flow
            .tasks
            .iter()
            .any(|task| task.depends_on.iter().any(|id| !ids.contains(id.as_str())))
    {
        return Err("Duplicate task or unknown dependency.".into());
    }
    let mut done = BTreeSet::new();
    let mut result = Vec::new();
    while done.len() < flow.tasks.len() {
        let mut ready: Vec<_> = flow
            .tasks
            .iter()
            .filter(|t| {
                !done.contains(t.id.as_str())
                    && t.depends_on.iter().all(|id| done.contains(id.as_str()))
            })
            .collect();
        if ready.is_empty() {
            return Err("Dependency cycle.".into());
        }
        ready.sort_by(|a, b| a.id.cmp(&b.id));
        done.extend(ready.iter().map(|task| task.id.as_str()));
        result.push(ready);
    }
    Ok(result)
}

fn graph(ui: &mut egui::Ui, flow: &Flow) {
    ui.strong("Dependency graph");
    let layers = match layers(flow) {
        Ok(layers) => layers,
        Err(error) => {
            ui.colored_label(Color32::from_rgb(165, 55, 45), error);
            return;
        }
    };
    if layers.is_empty() {
        ui.weak("Add tasks to build a graph.");
        return;
    }
    ui.weak("Dependency layers; actual execution also respects parallelism, one task per member and verification.");
    let minimum_width = ui.available_width();
    let minimum_width = if minimum_width.is_finite() {
        minimum_width.max(0.0)
    } else {
        0.0
    };
    egui::ScrollArea::both()
        .id_salt("society-graph")
        .max_height(280.0)
        .show(ui, |ui| {
            let width = (layers.iter().map(Vec::len).max().unwrap_or(1) as f32 * 155.0 + 12.0)
                .max(minimum_width);
            let height = layers.len() as f32 * 78.0 + 8.0;
            let (rect, _) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
            let mut nodes = BTreeMap::new();
            for (row, layer) in layers.iter().enumerate() {
                let left = rect.center().x - (layer.len() as f32 * 155.0) / 2.0;
                for (col, task) in layer.iter().enumerate() {
                    let pos = egui::pos2(
                        left + col as f32 * 155.0 + 5.0,
                        rect.top() + row as f32 * 78.0 + 4.0,
                    );
                    let node = egui::Rect::from_min_size(pos, egui::vec2(145.0, 48.0));
                    nodes.insert(task.id.as_str(), node);
                }
            }
            let painter = ui.painter();
            let line = egui::Stroke::new(1.0, ui.visuals().weak_text_color());
            for task in &flow.tasks {
                if let Some(node) = nodes.get(task.id.as_str()) {
                    for dep in &task.depends_on {
                        if let Some(parent) = nodes.get(dep.as_str()) {
                            painter.line_segment([parent.center_bottom(), node.center_top()], line);
                        }
                    }
                }
            }
            for task in &flow.tasks {
                if let Some(node) = nodes.get(task.id.as_str()) {
                    painter.rect_filled(*node, 5.0, ui.visuals().widgets.inactive.bg_fill);
                    painter.text(
                        node.center_top() + egui::vec2(0.0, 13.0),
                        egui::Align2::CENTER_CENTER,
                        short_label(&task.id),
                        egui::FontId::proportional(13.0),
                        ui.visuals().text_color(),
                    );
                    painter.text(
                        node.center_bottom() - egui::vec2(0.0, 13.0),
                        egui::Align2::CENTER_CENTER,
                        short_label(&task.member),
                        egui::FontId::proportional(11.0),
                        ui.visuals().weak_text_color(),
                    );
                }
            }
        });
}

fn short_label(value: &str) -> String {
    if value.chars().count() > 20 {
        format!("{}…", value.chars().take(19).collect::<String>())
    } else {
        value.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flow_file_association_and_json_errors() {
        let source = Path::new("lab.camel");
        assert_eq!(companion_flow(source), PathBuf::from("lab.flow.json"));
        assert_eq!(
            companion_source(Path::new("lab.flow.json")).as_deref(),
            Some(source)
        );
        assert!(!is_flow(Path::new("lab.registry.json")));
        assert!(parse_flow("// Camel workflow")
            .unwrap_err()
            .contains("line 1"));
        assert!(parse_flow(&format!("\u{feff}{LESSON_FLOW}")).is_ok());
    }

    #[test]
    fn lesson_template_compiles_and_registry_is_reused_without_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("release_society.camel");
        let flow = companion_flow(&source);
        fs::write(&source, LESSON_SOURCE).unwrap();
        fs::write(&flow, LESSON_FLOW).unwrap();
        let db = dir.path().join(".camel").join("society.sqlite");
        let compile = || {
            compile_saved(
                source.clone(),
                flow.clone(),
                db.clone(),
                LESSON_SOURCE.into(),
                LESSON_FLOW.into(),
            )
        };
        let receipt = compile().unwrap();
        assert_eq!(receipt.registry, compile().unwrap().registry);
        assert!(receipt.check_files().is_ok());
        assert!(!db.exists());
        fs::write(&flow, "{}").unwrap();
        assert!(receipt.check_files().is_err());
        assert!(compile().is_err());
    }

    #[test]
    fn graph_and_section_editor_preserve_typed_contracts() {
        let mut flow = parse_flow(LESSON_FLOW).unwrap();
        let graph = layers(&flow).unwrap();
        assert_eq!(
            graph.iter().map(Vec::len).collect::<Vec<_>>(),
            vec![5, 1, 1]
        );
        assert!(apply_section(&mut flow, Section::Inputs(0), "{}").is_err());
        assert_eq!(flow.tasks[0].inputs.len(), 2);
        apply_section(&mut flow, Section::Inputs(0), "[]").unwrap();
        assert!(flow.tasks[0].inputs.is_empty());
        flow.tasks[0].depends_on.push("verify".into());
        assert!(layers(&flow).is_err());
    }

    #[test]
    fn accepted_history_and_export_use_native_evidence_gate() {
        use camel_audio_runtime::{kernel::society::SocietyRunner, language::Host};

        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("offline.camel");
        fs::write(&source, "version \"0.2\"; workflow int Build() { return 42; } workflow bool Verify(int answer) { return answer == 42; }").unwrap();
        let mut flow = parse_flow(&starter_flow()).unwrap();
        flow.members.push(Member {
            id: "builder".into(),
            role: Role::Builder,
            parent: Some("supervisor".into()),
            agent: None,
            capabilities: Vec::new(),
            budget: budget(),
        });
        flow.tasks = vec![
            Task {
                id: "build".into(),
                member: "builder".into(),
                entry: "Build".into(),
                depends_on: Vec::new(),
                inputs: Vec::new(),
                budget: budget(),
                checks: Vec::new(),
                repair_entry: None,
                max_repairs: 0,
            },
            Task {
                id: "verify".into(),
                member: "supervisor".into(),
                entry: "Verify".into(),
                depends_on: vec!["build".into()],
                inputs: vec![Input::FromTask {
                    task: "build".into(),
                }],
                budget: budget(),
                checks: Vec::new(),
                repair_entry: None,
                max_repairs: 0,
            },
        ];
        flow.publication = serde_json::from_value(serde_json::json!({
            "source_task": "build",
            "supervisor_task": "verify",
            "evidence_tasks": ["verify"],
            "checks": [
                {"task": "build", "check": {"id": "answer", "predicate": {"kind": "equals", "pointer": "", "expected": 42}}},
                {"task": "verify", "check": {"id": "review", "predicate": {"kind": "equals", "pointer": "", "expected": true}}}
            ]
        })).unwrap();
        let database = dir.path().join("society.sqlite");
        let program = CompiledProgram::load(&source).unwrap();
        let registry = Registry::compile(&program, flow.clone()).unwrap();
        let mut runner = SocietyRunner::new(
            program,
            registry,
            Host::default(),
            SocietyStore::open(&database).unwrap(),
        );
        let report = runner.run().unwrap();
        assert_eq!(report.status, SocietyStatus::Accepted);
        let history = inspect_history(&database, Some(report.id.clone())).unwrap();
        assert_eq!(history.report.unwrap().id, report.id);
        assert!(history
            .events
            .iter()
            .any(|event| matches!(&event.data, JournalAction::Finalize { .. })));
        let artifact = SocietyStore::open_inspection(&database)
            .unwrap()
            .artifact(&report.id)
            .unwrap();
        let destination = dir.path().join("verified.json");
        write_new_json(&destination, &artifact).unwrap();
        assert!(write_new_json(&destination, &artifact).is_err());

        flow.publication.checks[0].check.predicate =
            camel_audio_runtime::kernel::society::Predicate::Equals {
                pointer: String::new(),
                expected: serde_json::json!(41),
            };
        let program = CompiledProgram::load(&source).unwrap();
        let registry = Registry::compile(&program, flow).unwrap();
        let mut runner = SocietyRunner::new(
            program,
            registry,
            Host::default(),
            SocietyStore::open(&database).unwrap(),
        );
        let report = runner.run().unwrap();
        assert_eq!(report.status, SocietyStatus::Blocked);
        assert!(SocietyStore::open_inspection(&database)
            .unwrap()
            .artifact(&report.id)
            .is_err());
        assert!(inspect_history(&database, Some(report.id))
            .unwrap()
            .report
            .is_some());
    }

    #[test]
    fn missing_history_does_not_create_a_database() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("missing.sqlite");
        assert!(inspect_history(&db, None).unwrap().summaries.is_empty());
        assert!(!db.exists());
    }
}
