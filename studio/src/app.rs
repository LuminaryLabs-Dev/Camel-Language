use crate::{
    document::{self, Document},
    editor,
    library_manager::LibraryManager,
    model_manager::ModelManager,
    runner::{Runner, RunnerSettings, Update},
    society_manager::{self, CompileReceipt, ManagerAction, SocietyManager},
    worker::{DurableRunOptions, Message, RunArtifacts, SocietyRunOptions},
};
use camel_audio_runtime::language::{
    analyze_buffer, AnalysisResult, CompiledProgram, Declaration, Diagnostic, DiagnosticPhase,
    Error, ExecutionEvent, Limits, Severity,
};
use eframe::egui::{self, Color32, FontId, Key, Modifiers, RichText};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};

type CheckResult = (u64, AnalysisResult);

#[derive(Default)]
struct ProjectNode {
    directories: BTreeMap<String, ProjectNode>,
    files: Vec<PathBuf>,
}
impl ProjectNode {
    fn from_files(root: &Path, files: &[PathBuf]) -> Self {
        let mut tree = Self::default();
        for file in files {
            let relative = file.strip_prefix(root).unwrap_or(file);
            let mut components = relative.components().peekable();
            let mut node = &mut tree;
            while let Some(component) = components.next() {
                let name = component.as_os_str().to_string_lossy().into_owned();
                if components.peek().is_some() {
                    node = node.directories.entry(name).or_default();
                } else {
                    node.files.push(file.clone());
                }
            }
        }
        tree
    }

    fn show(
        &self,
        ui: &mut egui::Ui,
        relative: &Path,
        selected: Option<&Path>,
        open: &mut Option<PathBuf>,
    ) {
        for (name, directory) in &self.directories {
            let path = relative.join(name);
            egui::CollapsingHeader::new(name.as_str())
                .id_salt(("project-directory", path.clone()))
                .default_open(true)
                .show(ui, |ui| directory.show(ui, &path, selected, open));
        }
        for file in &self.files {
            let label = file
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            if ui
                .selectable_label(selected == Some(file.as_path()), label)
                .clicked()
            {
                *open = Some(file.clone());
            }
        }
    }
}

struct Argument {
    name: String,
    ty: String,
    text: String,
    default: Option<String>,
    use_default: bool,
}
fn literal_argument_default(ty: &str, source: &str) -> Option<String> {
    if ty == "string" {
        serde_json::from_str::<String>(source).ok()
    } else {
        serde_json::from_str::<serde_json::Value>(source)
            .ok()
            .map(|_| source.to_owned())
    }
}

impl Argument {
    fn reset(&mut self) {
        if let Some(default) = &self.default {
            self.text = literal_argument_default(&self.ty, default).unwrap_or_default();
            self.use_default = true;
        }
    }

    fn set_override(&mut self, value: String) {
        self.text = value;
        self.use_default = false;
    }

    fn stepped_integer(&self, delta: i64) -> Option<i64> {
        self.text.parse::<i64>().ok()?.checked_add(delta)
    }

    fn step_integer(&mut self, delta: i64) {
        if let Some(value) = self.stepped_integer(delta) {
            self.set_override(value.to_string());
        }
    }

    fn edit_text(&mut self, ui: &mut egui::Ui, width: f32, hint: &str) {
        let response = ui.add(
            egui::TextEdit::singleline(&mut self.text)
                .desired_width(width)
                .hint_text(hint),
        );
        if response.changed() {
            self.use_default = false;
        }
    }

    fn show(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(&self.name);
            ui.weak(display_type(&self.ty));
        });
        let dynamic_default = self.use_default
            && self
                .default
                .as_deref()
                .is_some_and(|d| literal_argument_default(&self.ty, d).is_none());
        match self.ty.as_str() {
            "int" => {
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(self.stepped_integer(-1).is_some(), egui::Button::new("−"))
                        .on_hover_text("Decrease by 1")
                        .clicked()
                    {
                        self.step_integer(-1);
                    }
                    let width = (ui.available_width() - 34.0).max(24.0);
                    let hint = if dynamic_default {
                        "Default at run"
                    } else {
                        "Whole number"
                    };
                    self.edit_text(ui, width, hint);
                    if ui
                        .add_enabled(self.stepped_integer(1).is_some(), egui::Button::new("+"))
                        .on_hover_text("Increase by 1")
                        .clicked()
                    {
                        self.step_integer(1);
                    }
                });
                if !self.use_default && self.text.parse::<i64>().is_err() {
                    ui.colored_label(ui.visuals().error_fg_color, "Enter a valid whole number.");
                }
            }
            "bool" => {
                ui.horizontal(|ui| {
                    if ui.selectable_label(self.text == "true", "True").clicked() {
                        self.set_override("true".into());
                    }
                    if ui.selectable_label(self.text == "false", "False").clicked() {
                        self.set_override("false".into());
                    }
                });
                if !self.use_default && self.text.parse::<bool>().is_err() {
                    ui.weak("Select True or False.");
                }
            }
            _ => {
                let hint = if dynamic_default {
                    "Default evaluated when run"
                } else {
                    match self.ty.as_str() {
                        "string" => "Enter text",
                        "double" => "Enter a number",
                        _ => "Enter JSON",
                    }
                };
                self.edit_text(ui, f32::INFINITY, hint);
                if self.ty == "double"
                    && !self.use_default
                    && !self.text.parse::<f64>().is_ok_and(f64::is_finite)
                {
                    ui.colored_label(ui.visuals().error_fg_color, "Enter a finite number.");
                }
            }
        }
        if self.default.is_some() {
            if self.use_default {
                if dynamic_default {
                    ui.weak("Using default (evaluated when run)");
                } else {
                    ui.weak("Using default");
                }
            } else {
                ui.horizontal(|ui| {
                    ui.weak("Custom input");
                    if ui
                        .small_button("Reset")
                        .on_hover_text("Restore source default")
                        .clicked()
                    {
                        self.reset();
                    }
                });
            }
            // Display source text, never execute a default expression in the editor.
            if let Some(default) = &self.default {
                ui.weak(format!("Default: {default}"));
            }
        } else {
            ui.weak("Required input");
        }
        ui.add_space(6.0);
    }
}

struct Tab {
    id: u64,
    doc: Document,
    revision: u64,
    checked: Option<u64>,
    changed: Instant,
    analysis: Vec<Declaration>,
    diagnostics: Vec<Diagnostic>,
    error: Option<Error>,
    checking: Option<Receiver<CheckResult>>,
    workflow: String,
    arguments: Vec<Argument>,
    agent_models: BTreeMap<String, String>,
    jump: Option<(usize, usize)>,
    cursor: (usize, usize),
}
impl Tab {
    fn new(id: u64, doc: Document) -> Self {
        Self {
            id,
            doc,
            revision: 0,
            checked: None,
            changed: Instant::now() - Duration::from_secs(1),
            analysis: Vec::new(),
            diagnostics: Vec::new(),
            error: None,
            checking: None,
            workflow: "Main".into(),
            arguments: Vec::new(),
            agent_models: BTreeMap::new(),
            jump: None,
            cursor: (1, 1),
        }
    }
    fn select_workflow(&mut self, name: String) {
        let same_workflow = self.workflow == name;
        self.workflow = name;
        let params = self
            .analysis
            .iter()
            .find(|d| d.kind == "workflow" && d.name == self.workflow)
            .map(|d| d.parameters.clone())
            .unwrap_or_default();
        let old = std::mem::take(&mut self.arguments);
        self.arguments = params
            .into_iter()
            .map(|p| {
                let previous = old
                    .iter()
                    .find(|a| same_workflow && a.name == p.name && a.ty == p.ty && !a.use_default);
                let literal = p
                    .default
                    .as_deref()
                    .and_then(|d| literal_argument_default(&p.ty, d));
                Argument {
                    name: p.name,
                    ty: p.ty,
                    text: previous
                        .map(|a| a.text.clone())
                        .unwrap_or_else(|| literal.unwrap_or_default()),
                    default: p.default,
                    use_default: previous.is_none() && p.optional,
                }
            })
            .collect();
    }
    fn raw_arguments(&self) -> Result<Vec<String>, String> {
        let count = self
            .arguments
            .iter()
            .rposition(|a| !a.use_default)
            .map(|n| n + 1)
            .unwrap_or(0);
        self.arguments[..count]
            .iter()
            .map(|a| {
                if a.use_default {
                    let d = a.default.as_deref().ok_or("Missing default")?;
                    literal_argument_default(&a.ty, d).ok_or_else(|| {
                        format!("Enter {} explicitly before supplying later inputs.", a.name)
                    })
                } else {
                    Ok(a.text.clone())
                }
            })
            .collect()
    }
    fn invalidate_analysis(&mut self) {
        self.checked = None;
        self.diagnostics.clear();
        self.error = None;
    }
}
#[derive(Clone, Copy)]
enum Action {
    New,
    Open,
    Folder,
    Save,
    SaveAs,
    Check,
    Run,
    Stop,
    FinishRecording,
    Close(usize),
    Quit,
    Refresh,
    About,
}
#[derive(Clone, Copy)]
enum Pending {
    Close(usize),
    Quit,
}
#[derive(Clone, Copy, PartialEq)]
enum OutputTab {
    Timeline,
    Console,
    Result,
    Problems,
}
struct Row {
    id: u64,
    kind: String,
    name: String,
    detail: String,
    started: Instant,
    outcome: Option<(bool, u64)>,
}
struct RuntimeDiagnostic {
    run_file: PathBuf,
    error: Error,
}

#[derive(Clone, Copy)]
struct RunBudget {
    tokens_used: usize,
    tokens_limit: usize,
    tool_calls_used: usize,
    tool_calls_limit: usize,
    elapsed_ms: u64,
    deadline_ms: u64,
}
impl RunBudget {
    fn from_limits(limits: &Limits) -> Self {
        Self {
            tokens_used: 0,
            tokens_limit: limits.tokens,
            tool_calls_used: 0,
            tool_calls_limit: limits.tool_calls,
            elapsed_ms: 0,
            deadline_ms: limits.deadline.as_millis().min(u64::MAX as u128) as u64,
        }
    }

    fn progress(used: u64, limit: u64) -> f32 {
        if limit == 0 {
            0.0
        } else {
            (used as f64 / limit as f64).clamp(0.0, 1.0) as f32
        }
    }
}

impl RuntimeDiagnostic {
    fn belongs_to(&self, file: &Path) -> bool {
        canonical_path(&self.run_file) == canonical_path(file)
    }
}

fn canonical_path(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn is_python_file(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("py"))
}

fn runtime_error_for_file<'a>(
    diagnostic: Option<&'a RuntimeDiagnostic>,
    file: Option<&Path>,
) -> Option<&'a Error> {
    let file = file?;
    diagnostic
        .filter(|diagnostic| diagnostic.belongs_to(file))
        .map(|diagnostic| &diagnostic.error)
}

pub struct Studio {
    #[cfg(feature = "capture")]
    capture: crate::capture::Capture,
    root: PathBuf,
    files: Vec<PathBuf>,
    tabs: Vec<Tab>,
    active: usize,
    next_id: u64,
    runner: Option<Runner>,
    rows: Vec<Row>,
    console: VecDeque<String>,
    result: Option<String>,
    run_error: Option<RuntimeDiagnostic>,
    last_run_file: Option<PathBuf>,
    run_name: String,
    run_status: String,
    run_budget: RunBudget,
    run_started: Option<Instant>,
    approval_dialog: bool,
    approval_confirmed: bool,
    approved_capabilities: BTreeSet<String>,
    checkpoint_path: String,
    resume_checkpoint: bool,
    durable_enabled: bool,
    society_enabled: bool,
    society_registry: String,
    society_database: String,
    memory_enabled: bool,
    memory_database: String,
    durable_database: String,
    durable_resume_job: String,
    durable_suspend: bool,
    durable_wait_ms: u64,
    cassette_path: String,
    replay_cassette: bool,
    evaluation_report_path: String,
    output: OutputTab,
    endpoint: String,
    library_manager: LibraryManager,
    model_manager: ModelManager,
    society_manager: SocietyManager,
    managed_society_launch: Option<CompileReceipt>,
    notice: Option<String>,
    pending: Option<Pending>,
    allow_close: bool,
    about: bool,
    find_open: bool,
    find_focus: bool,
    find: String,
}
impl Studio {
    pub fn new(cc: &eframe::CreationContext<'_>, initial: Option<PathBuf>) -> Self {
        configure(&cc.egui_ctx);
        let mut app = Self::empty(discover_root(initial.as_deref()));
        if let Some(path) = initial {
            if path.is_dir() {
                app.root = path.canonicalize().unwrap_or(path);
                app.files = document::scripts(&app.root);
                if let Some(source) = app
                    .files
                    .iter()
                    .find(|file| is_python_file(file))
                    .or_else(|| app.files.first())
                {
                    let source = source.clone();
                    app.open(&source);
                }
            } else {
                app.open(&path);
            }
        }
        if app.tabs.is_empty() {
            app.new_document();
        }
        app
    }
    fn empty(root: PathBuf) -> Self {
        let run_budget = RunBudget::from_limits(&Limits::default());
        Self {
            #[cfg(feature = "capture")]
            capture: Default::default(),
            files: document::scripts(&root),
            root,
            tabs: Vec::new(),
            active: 0,
            next_id: 1,
            runner: None,
            rows: Vec::new(),
            console: VecDeque::new(),
            result: None,
            run_error: None,
            last_run_file: None,
            run_name: "No run yet".into(),
            run_status: "Ready".into(),
            run_budget,
            run_started: None,
            approval_dialog: false,
            approval_confirmed: false,
            approved_capabilities: BTreeSet::new(),
            checkpoint_path: String::new(),
            resume_checkpoint: false,
            durable_enabled: false,
            society_enabled: false,
            society_registry: String::new(),
            society_database: String::new(),
            memory_enabled: false,
            memory_database: String::new(),
            durable_database: String::new(),
            durable_resume_job: String::new(),
            durable_suspend: false,
            durable_wait_ms: 0,
            cassette_path: String::new(),
            replay_cassette: false,
            evaluation_report_path: String::new(),
            output: OutputTab::Timeline,
            endpoint: std::env::var("CAMEL_LM_ENDPOINT")
                .unwrap_or_else(|_| "http://localhost:1234".into()),
            library_manager: LibraryManager::default(),
            model_manager: ModelManager::default(),
            society_manager: SocietyManager::default(),
            managed_society_launch: None,
            notice: None,
            pending: None,
            allow_close: false,
            about: false,
            find_open: false,
            find_focus: false,
            find: String::new(),
        }
    }
    fn new_document(&mut self) {
        let doc = Document::new(
            "// Camel workflow\nworkflow void Main() {\n    log(\"Hello from Camel\");\n}\n".into(),
        );
        self.tabs.push(Tab::new(self.next_id, doc));
        self.next_id += 1;
        self.active = self.tabs.len() - 1;
    }
    fn open(&mut self, path: &Path) {
        match Document::open(path) {
            Ok(doc) => {
                if let Some(i) = self.tabs.iter().position(|t| t.doc.path == doc.path) {
                    self.active = i;
                    return;
                }
                self.tabs.push(Tab::new(self.next_id, doc));
                self.next_id += 1;
                self.active = self.tabs.len() - 1;
            }
            Err(e) => self.notice = Some(e),
        }
    }
    fn save(&mut self, index: usize, save_as: bool) -> bool {
        let existing = self.tabs[index].doc.path.clone();
        let target = if save_as || existing.is_none() {
            let dialog = rfd::FileDialog::new()
                .set_directory(&self.root)
                .set_file_name(self.tabs[index].doc.name());
            if self.tabs[index].doc.is_camel() {
                dialog.add_filter("Camel script", &["camel"]).save_file()
            } else if self.tabs[index].doc.is_python() {
                dialog.add_filter("Python source", &["py"]).save_file()
            } else if self.tabs[index].doc.is_json() {
                dialog.add_filter("JSON", &["json"]).save_file()
            } else {
                dialog.save_file()
            }
        } else {
            existing
        };
        let Some(mut target) = target else {
            return false;
        };
        if target.extension().is_none() {
            if self.tabs[index].doc.is_camel() {
                target.set_extension("camel");
            } else if self.tabs[index].doc.is_python() {
                target.set_extension("py");
            } else if self.tabs[index].doc.is_json() {
                target.set_extension("json");
            }
        }
        match self.tabs[index].doc.save(&target) {
            Ok(()) => {
                self.files = document::scripts(&self.root);
                self.tabs[index].invalidate_analysis();
                self.tabs[index].revision += 1;
                true
            }
            Err(e) => {
                self.notice = Some(e);
                false
            }
        }
    }
    fn analyze(&mut self, force: bool) {
        for (index, tab) in self.tabs.iter_mut().enumerate() {
            if !tab.doc.is_camel() {
                tab.checking = None;
                tab.checked = Some(tab.revision);
                tab.analysis.clear();
                tab.diagnostics.clear();
                tab.error = None;
                continue;
            }
            if let Some(rx) = &tab.checking {
                match rx.try_recv() {
                    Ok((revision, result)) => {
                        tab.checking = None;
                        if revision == tab.revision {
                            tab.checked = Some(revision);
                            tab.analysis = result.declarations().to_vec();
                            tab.diagnostics = result.diagnostics().to_vec();
                            tab.error = tab
                                .diagnostics
                                .iter()
                                .find(|diagnostic| diagnostic.severity == Severity::Error)
                                .map(Diagnostic::to_error);
                            if tab.error.is_none() && result.is_valid() {
                                let name = if tab
                                    .analysis
                                    .iter()
                                    .any(|d| d.kind == "workflow" && d.name == tab.workflow)
                                {
                                    tab.workflow.clone()
                                } else {
                                    tab.analysis
                                        .iter()
                                        .find(|d| d.kind == "workflow")
                                        .map(|d| d.name.clone())
                                        .unwrap_or_default()
                                };
                                tab.select_workflow(name);
                            } else {
                                tab.analysis.clear();
                            }
                        }
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        tab.checking = None;
                        self.notice = Some("Source checker stopped unexpectedly".into());
                    }
                    Err(_) => {}
                }
            }
            if tab.checking.is_none()
                && tab.checked != Some(tab.revision)
                && (force && index == self.active
                    || tab.changed.elapsed() > Duration::from_millis(400))
            {
                let path = tab
                    .doc
                    .path
                    .clone()
                    .unwrap_or_else(|| self.root.join("Untitled.camel"));
                let source = tab.doc.text.clone();
                let revision = tab.revision;
                let (tx, rx) = mpsc::channel();
                match std::thread::Builder::new()
                    .name("studio-check".into())
                    .spawn(move || {
                        let result = analyze_buffer(&path, &source);
                        let _ = tx.send((revision, result));
                    }) {
                    Ok(_) => tab.checking = Some(rx),
                    Err(e) => self.notice = Some(e.to_string()),
                }
            }
        }
    }
    fn run(&mut self) {
        if self.tabs[self.active].doc.is_flow() {
            self.open_society_manager();
            return;
        }
        if !self.tabs[self.active].doc.is_camel() {
            self.notice = Some(
                "This source file is viewable in Studio; only Camel scripts can run here.".into(),
            );
            return;
        }
        if self.runner.is_some() {
            return;
        }
        if !self.approval_confirmed {
            self.approved_capabilities.clear();
            self.approval_dialog = true;
            return;
        }
        self.approval_confirmed = false;
        if let Some(receipt) = &self.managed_society_launch {
            if !self.society_enabled
                || self.tabs[self.active].doc.path.as_ref() != Some(&receipt.source)
                || Path::new(&self.society_registry) != receipt.registry.as_path()
                || Path::new(&self.society_database) != receipt.database.as_path()
            {
                self.notice = Some("Manager run configuration changed. Compile and run from Society Manager again.".into());
                return;
            }
            if let Err(error) = receipt.check_files() {
                self.notice = Some(error);
                return;
            }
        }
        let index = self.active;
        if self.managed_society_launch.is_none()
            && (self.tabs[index].checked != Some(self.tabs[index].revision)
                || self.tabs[index].error.is_some())
        {
            self.notice = Some(
                "Wait for the current source check, and fix any problems before running.".into(),
            );
            return;
        }
        if self.tabs[index].doc.dirty() && !self.save(index, false) {
            return;
        }
        if self
            .tabs
            .iter()
            .enumerate()
            .any(|(i, t)| i != index && t.doc.path.is_some() && t.doc.dirty())
        {
            self.notice = Some(
                "Save other edited scripts before running; imported modules are read from disk."
                    .into(),
            );
            return;
        }
        let tab = &self.tabs[index];
        let Some(path) = tab.doc.path.clone() else {
            return;
        };
        if !tab.doc.unchanged_on_disk() {
            self.notice=Some("Script changed on disk. Reopen it before running; Studio will not execute a different source than the editor.".into());
            return;
        }
        let raw = if self.society_enabled {
            vec![]
        } else {
            match tab.raw_arguments() {
                Ok(a) => a,
                Err(e) => {
                    self.notice = Some(e);
                    return;
                }
            }
        };
        let entry = tab.workflow.clone();
        let agent_models = tab
            .agent_models
            .iter()
            .filter(|(_, model)| !model.trim().is_empty())
            .map(|(agent, model)| (agent.clone(), model.trim().to_owned()))
            .collect();
        // Validate the exact saved entry before replacing any prior run output.
        if !self.society_enabled {
            if let Err(e) = CompiledProgram::load(&path)
                .and_then(|p| p.parse_arguments(&entry, &raw).map(|_| ()))
            {
                self.notice = Some(e.to_string());
                return;
            }
        }
        let executable = match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => {
                self.notice = Some(e.to_string());
                return;
            }
        };
        let checkpoint = self.checkpoint_path.trim();
        if self.resume_checkpoint && checkpoint.is_empty() {
            self.notice = Some("Enter the checkpoint path to resume.".into());
            return;
        }
        let cassette = self.cassette_path.trim();
        if !self.evaluation_report_path.trim().is_empty()
            && (!self.replay_cassette || cassette.is_empty())
        {
            self.notice =
                Some("Evaluation reports require a replay cassette and an output path.".into());
            return;
        }
        if self.replay_cassette && cassette.is_empty() {
            self.notice = Some("Enter a cassette path before replaying.".into());
            return;
        }
        let durable = if self.durable_enabled {
            if self.durable_database.trim().is_empty() {
                self.notice = Some("Enter a private durable SQLite database path.".into());
                return;
            }
            if self.resume_checkpoint
                || !checkpoint.is_empty()
                || self.replay_cassette
                || !cassette.is_empty()
                || !self.evaluation_report_path.trim().is_empty()
            {
                self.notice = Some(
                    "Clear legacy checkpoint and cassette options before running a durable job."
                        .into(),
                );
                return;
            }
            let resume_job = if self.durable_resume_job.trim().is_empty() {
                None
            } else {
                match self.durable_resume_job.trim().parse() {
                    Ok(id) => Some(id),
                    Err(_) => {
                        self.notice = Some("Invalid durable job ID.".into());
                        return;
                    }
                }
            };
            Some(DurableRunOptions {
                database: PathBuf::from(self.durable_database.trim()),
                resume_job,
                suspend_ms: self.durable_suspend.then_some(self.durable_wait_ms),
                policy: Default::default(),
            })
        } else {
            None
        };
        let memory_database = if self.memory_enabled {
            if self.memory_database.trim().is_empty()
                || self.resume_checkpoint
                || !checkpoint.is_empty()
                || self.replay_cassette
                || !cassette.is_empty()
                || !self.evaluation_report_path.trim().is_empty()
            {
                self.notice=Some("Enter a provisioned memory database and clear legacy checkpoint/cassette options.".into());
                return;
            }
            Some(PathBuf::from(self.memory_database.trim()))
        } else {
            None
        };
        let society = if self.society_enabled {
            if self.society_registry.trim().is_empty()
                || self.society_database.trim().is_empty()
                || self.durable_enabled
                || self.resume_checkpoint
                || !checkpoint.is_empty()
                || self.replay_cassette
                || !cassette.is_empty()
                || !self.evaluation_report_path.trim().is_empty()
            {
                self.notice=Some("Supply society registry and database; clear standalone durable/checkpoint/cassette options.".into());
                return;
            }
            Some(SocietyRunOptions {
                registry: PathBuf::from(self.society_registry.trim()),
                database: PathBuf::from(self.society_database.trim()),
            })
        } else {
            None
        };
        let artifacts = RunArtifacts {
            society,
            memory_database,
            durable,
            checkpoint: (!self.resume_checkpoint && !checkpoint.is_empty())
                .then(|| PathBuf::from(checkpoint)),
            resume: self.resume_checkpoint.then(|| PathBuf::from(checkpoint)),
            record_cassette: (!cassette.is_empty() && !self.replay_cassette)
                .then(|| PathBuf::from(cassette)),
            replay_cassette: (self.replay_cassette && !cassette.is_empty())
                .then(|| PathBuf::from(cassette)),
            evaluation_report: (!self.evaluation_report_path.trim().is_empty())
                .then(|| PathBuf::from(self.evaluation_report_path.trim())),
        };
        let approvals = std::mem::take(&mut self.approved_capabilities)
            .into_iter()
            .collect::<Vec<_>>();
        match Runner::start_with_artifacts(
            &executable,
            &path,
            &entry,
            &raw,
            RunnerSettings {
                endpoint: &self.endpoint,
                agent_models: &agent_models,
                approvals: &approvals,
                artifacts: &artifacts,
            },
        ) {
            Ok(runner) => {
                self.runner = Some(runner);
                self.rows.clear();
                self.console.clear();
                self.result = None;
                self.run_error = None;
                self.last_run_file = Some(path.clone());
                let workflow_file = tab
                    .doc
                    .path
                    .as_deref()
                    .and_then(Path::file_stem)
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "Workflow".into());
                self.run_name = if self.society_enabled {
                    format!("{workflow_file} / Society")
                } else {
                    format!("{workflow_file} / {entry}")
                };
                self.run_status = "Running".into();
                self.run_budget = RunBudget::from_limits(&Limits::default());
                self.run_started = Some(Instant::now());
                self.output = OutputTab::Timeline;
            }
            Err(e) => self.notice = Some(format!("Could not start runtime: {e}")),
        }
    }
    fn push_console(&mut self, text: String) {
        if self.console.len() >= 2000 {
            self.console.pop_front();
        }
        let text = if text.chars().count() > 16_384 {
            format!(
                "{} … [line truncated]",
                text.chars().take(16_384).collect::<String>()
            )
        } else {
            text
        };
        self.console.push_back(text);
    }
    fn poll(&mut self) {
        let Some(runner) = self.runner.as_mut() else {
            return;
        };
        let stopped = runner.stopped;
        match runner.poll() {
            Ok((updates, done)) => {
                for update in updates {
                    match update {
                        Update::Message(Message::Event { data }) => match data {
                            ExecutionEvent::Started {
                                id,
                                kind,
                                name,
                                detail,
                                site: _,
                            } => {
                                if self.rows.len() < 2000 {
                                    self.rows.push(Row {
                                        id,
                                        kind,
                                        name,
                                        detail,
                                        started: Instant::now(),
                                        outcome: None,
                                    });
                                }
                            }
                            ExecutionEvent::Finished {
                                id,
                                success,
                                elapsed_ms,
                            } => {
                                if let Some(row) = self.rows.iter_mut().find(|r| r.id == id) {
                                    row.outcome = Some((success, elapsed_ms));
                                }
                            }
                            ExecutionEvent::Budget {
                                tokens_used,
                                tokens_limit,
                                tool_calls_used,
                                tool_calls_limit,
                                elapsed_ms,
                                deadline_ms,
                            } => {
                                self.run_budget = RunBudget {
                                    tokens_used,
                                    tokens_limit,
                                    tool_calls_used,
                                    tool_calls_limit,
                                    elapsed_ms,
                                    deadline_ms,
                                };
                            }
                            ExecutionEvent::Log { text } => self.push_console(text),
                        },
                        Update::Message(Message::Result { value }) => {
                            self.result =
                                Some(serde_json::to_string_pretty(&value).unwrap_or_default())
                        }
                        Update::Message(Message::Diagnostic { error }) => {
                            self.push_console(error.to_string());
                            if let Some(run_file) = self.last_run_file.clone() {
                                self.run_error = Some(RuntimeDiagnostic { run_file, error });
                            }
                        }
                        Update::Console(text) => self.push_console(text),
                        Update::Closed => {}
                    }
                }
                if let Some(success) = done {
                    self.freeze_run_elapsed();
                    self.runner = None;
                    self.run_status = if stopped {
                        "Stopped"
                    } else if success
                        && self.result.as_ref().is_some_and(|result| {
                            serde_json::from_str::<serde_json::Value>(result)
                                .ok()
                                .is_some_and(|value| {
                                    value.get("durable_job").is_some()
                                        && value.get("status").and_then(serde_json::Value::as_str)
                                            == Some("suspended")
                                })
                        })
                    {
                        "Suspended"
                    } else if success
                        && self.result.as_ref().is_some_and(|result| {
                            serde_json::from_str::<serde_json::Value>(result)
                                .ok()
                                .is_some_and(|value| {
                                    value.get("registry_id").is_some()
                                        && value.get("status").and_then(serde_json::Value::as_str)
                                            == Some("blocked")
                                })
                        })
                    {
                        "Blocked"
                    } else if success && self.result.is_some() {
                        "Completed"
                    } else {
                        "Failed"
                    }
                    .into();
                    if !success && !stopped && self.run_error.is_none() {
                        self.push_console(
                            "Worker exited without a successful result; see Console.".into(),
                        );
                    }
                }
            }
            Err(e) => {
                self.freeze_run_elapsed();
                self.notice = Some(e);
                self.runner = None;
                self.run_status = "Failed".into();
            }
        }
    }
    fn freeze_run_elapsed(&mut self) {
        if let Some(started) = self.run_started {
            self.run_budget.elapsed_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
        }
    }
    fn action(&mut self, action: Action, ctx: &egui::Context) {
        match action {
            Action::New => self.new_document(),
            Action::Open => {
                if let Some(p) = rfd::FileDialog::new().set_directory(&self.root).pick_file() {
                    self.open(&p);
                }
            }
            Action::Folder => {
                if let Some(p) = rfd::FileDialog::new()
                    .set_directory(&self.root)
                    .pick_folder()
                {
                    self.root = p;
                    self.files = document::scripts(&self.root);
                    if let Some(source) = self
                        .files
                        .iter()
                        .find(|file| is_python_file(file))
                        .or_else(|| self.files.first())
                        .cloned()
                    {
                        self.open(&source);
                    }
                }
            }
            Action::Save => {
                self.save(self.active, false);
            }
            Action::SaveAs => {
                self.save(self.active, true);
            }
            Action::Check => {
                let doc = &self.tabs[self.active].doc;
                if doc.is_json() {
                    let result = if doc.is_flow() {
                        society_manager::parse_flow(&doc.text).map(|_| ())
                    } else {
                        serde_json::from_str::<serde_json::Value>(
                            doc.text.strip_prefix('\u{feff}').unwrap_or(&doc.text),
                        )
                        .map(|_| ())
                        .map_err(|error| error.to_string())
                    };
                    self.notice = Some(match result {
                        Ok(()) if doc.is_flow() => "Flow JSON structure is valid. Open Society Manager to validate the graph against its Camel source.".into(),
                        Ok(()) => "JSON syntax is valid.".into(),
                        Err(error) => error,
                    });
                    return;
                }
                if !doc.is_camel() {
                    self.notice = Some(
                        "This source file is viewable in Studio; Camel checks only .camel files."
                            .into(),
                    );
                    return;
                }
                self.tabs[self.active].invalidate_analysis();
                self.analyze(true);
                self.output = OutputTab::Problems;
            }
            Action::Run => self.run(),
            Action::Stop => {
                if let Some(r) = &mut self.runner {
                    if let Err(e) = r.stop() {
                        self.notice = Some(e);
                    }
                }
            }
            Action::FinishRecording => {
                if let Some(r) = &mut self.runner {
                    if let Err(e) = r.finish_recording() {
                        self.notice = Some(e);
                    }
                }
            }
            Action::Refresh => self.files = document::scripts(&self.root),
            Action::About => self.about = true,
            Action::Close(i) => {
                if self.tabs[i].doc.dirty() {
                    self.pending = Some(Pending::Close(i));
                } else {
                    self.close_tab(i);
                }
            }
            Action::Quit => {
                if self.tabs.iter().any(|t| t.doc.dirty()) || self.runner.is_some() {
                    self.pending = Some(Pending::Quit);
                } else {
                    self.allow_close = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
    }
    fn close_tab(&mut self, index: usize) {
        self.tabs.remove(index);
        self.active = self.active.min(self.tabs.len().saturating_sub(1));
        if self.tabs.is_empty() {
            self.new_document();
        }
    }
    fn shortcuts(&mut self, ctx: &egui::Context) -> Option<Action> {
        ctx.input_mut(|i| {
            for (mods, key, action) in [
                (Modifiers::CTRL, Key::N, Action::New),
                (Modifiers::CTRL, Key::O, Action::Open),
                (Modifiers::CTRL | Modifiers::SHIFT, Key::S, Action::SaveAs),
                (Modifiers::CTRL, Key::S, Action::Save),
                (Modifiers::CTRL, Key::F5, Action::Check),
                (Modifiers::SHIFT, Key::F5, Action::Stop),
                (Modifiers::NONE, Key::F5, Action::Run),
            ] {
                if i.consume_key(mods, key) {
                    return Some(action);
                }
            }
            if i.consume_key(Modifiers::NONE, Key::Escape) {
                self.find_open = false;
            }
            None
        })
    }
    fn menu(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>) {
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("File", |ui| {
                for (text, a) in [
                    ("New workflow    Ctrl+N", Action::New),
                    ("Open file…    Ctrl+O", Action::Open),
                    ("Open project folder…", Action::Folder),
                    ("Save    Ctrl+S", Action::Save),
                    ("Save As…    Ctrl+Shift+S", Action::SaveAs),
                    ("Close script", Action::Close(self.active)),
                    ("Exit", Action::Quit),
                ] {
                    if ui.button(text).clicked() {
                        *action = Some(a);
                        ui.close();
                    }
                }
            });
            ui.menu_button("Run", |ui| {
                for (text, a) in [
                    ("Validate workflow    Ctrl+F5", Action::Check),
                    ("Run workflow    F5", Action::Run),
                    ("Stop execution    Shift+F5", Action::Stop),
                ] {
                    if ui.button(text).clicked() {
                        *action = Some(a);
                        ui.close();
                    }
                }
            });
            ui.menu_button("View", |ui| {
                if ui.button("Refresh project files").clicked() {
                    *action = Some(Action::Refresh);
                    ui.close();
                }
                for (name, tab) in [
                    ("Timeline", OutputTab::Timeline),
                    ("Console", OutputTab::Console),
                    ("Result", OutputTab::Result),
                    ("Problems", OutputTab::Problems),
                ] {
                    if ui.button(name).clicked() {
                        self.output = tab;
                        ui.close();
                    }
                }
            });
            ui.menu_button("Tools", |ui| {
                if ui.button("Manage Models…").clicked() {
                    self.model_manager.open(&self.endpoint);
                    ui.close();
                }
                if ui.button("Society Manager…").clicked() {
                    self.open_society_manager();
                    ui.close();
                }
                if ui.button("Manage Libraries…").clicked() {
                    self.library_manager.open();
                    ui.close();
                }
            });
            ui.menu_button("Help", |ui| {
                if ui.button("About / shortcuts").clicked() {
                    *action = Some(Action::About);
                    ui.close();
                }
            });
        });
        ui.separator();
        ui.horizontal(|ui| {
            if ui.button("New").clicked() {
                *action = Some(Action::New);
            }
            if ui.button("Open…").clicked() {
                *action = Some(Action::Open);
            }
            if ui.button("Folder…").clicked() {
                *action = Some(Action::Folder);
            }
            if ui.button("Save").clicked() {
                *action = Some(Action::Save);
            }
            ui.separator();
            if ui
                .button("Models")
                .on_hover_text("Discover model servers and manage supported models")
                .clicked()
            {
                self.model_manager.open(&self.endpoint);
            }
            if ui
                .button("Societies")
                .on_hover_text("Create, compile, run and inspect agent societies")
                .clicked()
            {
                self.open_society_manager();
            }
            ui.separator();
            if ui
                .add_enabled(
                    self.tabs[self.active].doc.is_camel() || self.tabs[self.active].doc.is_json(),
                    egui::Button::new("Check"),
                )
                .on_hover_text(if self.tabs[self.active].doc.is_json() {
                    "Validate JSON syntax and flow structure; compile societies in Society Manager"
                } else if !self.tabs[self.active].doc.is_camel() {
                    "Non-Camel source is shown as text; Camel validation is unavailable"
                } else {
                    "Validate workflow; never runs agents or records audio"
                })
                .clicked()
            {
                *action = Some(Action::Check);
            }
            let tab = &self.tabs[self.active];
            let ready = tab.checked == Some(tab.revision)
                && tab.error.is_none()
                && !tab.workflow.is_empty()
                && tab.doc.is_camel()
                && self.runner.is_none();
            if ui
                .add_enabled(
                    ready || (tab.doc.is_flow() && self.runner.is_none()),
                    egui::Button::new(if tab.doc.is_flow() {
                        "Run society…"
                    } else {
                        "Run workflow"
                    })
                    .fill(Color32::from_rgb(220, 231, 243)),
                )
                .clicked()
            {
                *action = Some(Action::Run);
            }
            if ui
                .add_enabled(self.runner.is_some(), egui::Button::new("Stop"))
                .clicked()
            {
                *action = Some(Action::Stop);
            }
            let recording = self.runner.is_some()
                && self
                    .rows
                    .iter()
                    .any(|r| r.kind == "recording" && r.outcome.is_none());
            if recording
                && ui
                    .button("Finish recording")
                    .on_hover_text("Send Enter to a record(0) microphone session")
                    .clicked()
            {
                *action = Some(Action::FinishRecording);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    RichText::new(concat!("CAMEL STUDIO  /  v.", env!("CARGO_PKG_VERSION")))
                        .size(11.0)
                        .color(Color32::from_rgb(105, 113, 125)),
                );
            });
        });
        if let Some(notice) = self.notice.clone() {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(notice).color(Color32::from_rgb(160, 64, 46)));
                if ui.small_button("Dismiss").clicked() {
                    self.notice = None;
                }
            });
        }
    }
    fn project(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.strong("Project");
            if ui.small_button("Refresh").clicked() {
                self.files = document::scripts(&self.root);
            }
        });
        ui.label(
            RichText::new(self.root.file_name().unwrap_or_default().to_string_lossy()).size(12.0),
        )
        .on_hover_text(self.root.display().to_string());
        ui.separator();
        let mut open = None;
        let tree = ProjectNode::from_files(&self.root, &self.files);
        let selected = self.tabs[self.active].doc.path.as_deref();
        egui::ScrollArea::vertical()
            .id_salt("project_files")
            .max_height(ui.available_height() * 0.57)
            .show(ui, |ui| {
                tree.show(ui, Path::new(""), selected, &mut open);
                if self.files.is_empty() {
                    ui.weak("No .camel, .py or .flow.json files found");
                }
            });
        ui.separator();
        ui.strong("Outline");
        egui::ScrollArea::vertical()
            .id_salt("outline")
            .show(ui, |ui| {
                for declaration in &self.tabs[self.active].analysis {
                    ui.label(format!("{}  {}", declaration.kind, declaration.name));
                }
            });
        if let Some(path) = open {
            self.open(&path);
        }
    }
    fn inspector(&mut self, ui: &mut egui::Ui) {
        if self.tabs[self.active].doc.is_flow() {
            ui.strong("Society setup");
            ui.weak("Flow JSON defines members, handoffs and verification. Run it with its Camel source in Society Manager.");
            match society_manager::parse_flow(&self.tabs[self.active].doc.text) {
                Ok(flow) => {
                    ui.label(format!(
                        "{} members · {} tasks",
                        flow.members.len(),
                        flow.tasks.len()
                    ));
                    ui.label(format!("Parallelism: {}", flow.parallelism));
                    ui.weak("JSON structure valid; full graph validation requires compilation.");
                }
                Err(error) => {
                    ui.colored_label(Color32::from_rgb(165, 55, 45), error);
                }
            }
            if ui.button("Open Society Manager").clicked() {
                self.open_society_manager();
            }
            return;
        }
        ui.strong("Workflow setup");
        ui.label(RichText::new("Inputs and components").size(11.0).weak());
        ui.separator();
        egui::ScrollArea::vertical().id_salt("inspector").show(ui,|ui| {
            let tab=&mut self.tabs[self.active];
            let names:Vec<_>=tab.analysis.iter().filter(|d|d.kind=="workflow").map(|d|d.name.clone()).collect();
            ui.strong("Workflow");
            let mut selected=tab.workflow.clone();
            egui::ComboBox::from_id_salt("workflow").width(ui.available_width()-12.0).selected_text(if selected.is_empty(){"No workflow"}else{&selected}).show_ui(ui,|ui|{for name in &names{ui.selectable_value(&mut selected,name.clone(),name);}});
            if selected!=tab.workflow{tab.select_workflow(selected);}
            ui.push_id((tab.id, tab.workflow.clone()), |ui| {
                for (index, argument) in tab.arguments.iter_mut().enumerate() {
                    ui.push_id(index, |ui| argument.show(ui));
                }
            });
            if names.is_empty(){ui.weak("No runnable workflow is available.");}
            ui.add_space(10.0);ui.separator();
            ui.strong("Run budgets");
            let elapsed_ms = if self.runner.is_some() {
                self.run_started
                    .map(|started| self.run_budget.elapsed_ms.max(started.elapsed().as_millis() as u64))
                    .unwrap_or(self.run_budget.elapsed_ms)
            } else {
                self.run_budget.elapsed_ms
            };
            ui.label(format!("Tokens used: {} / {}", self.run_budget.tokens_used, self.run_budget.tokens_limit));
            ui.add(egui::ProgressBar::new(RunBudget::progress(self.run_budget.tokens_used as u64, self.run_budget.tokens_limit as u64)).show_percentage());
            ui.label(format!("Tool calls: {} / {}", self.run_budget.tool_calls_used, self.run_budget.tool_calls_limit));
            ui.add(egui::ProgressBar::new(RunBudget::progress(self.run_budget.tool_calls_used as u64, self.run_budget.tool_calls_limit as u64)).show_percentage());
            ui.label(format!("Time used: {:.1}s / {:.0}s", elapsed_ms as f64 / 1000.0, self.run_budget.deadline_ms as f64 / 1000.0));
            ui.add(egui::ProgressBar::new(RunBudget::progress(elapsed_ms, self.run_budget.deadline_ms)).show_percentage());
            ui.add_space(8.0);
            ui.separator();
            ui.strong("Model service");
            ui.add(egui::TextEdit::singleline(&mut self.endpoint).desired_width(f32::INFINITY));
            ui.label(RichText::new("Models are chosen for each agent. Discover models to check the server.").size(11.0).weak());
            if ui.button("Discover models…").clicked() {
                self.model_manager.open(&self.endpoint);
            }
            let available_models = self.model_manager.available_model_names(&self.endpoint);
            let agents: Vec<_> = tab.analysis.iter().filter(|d| d.kind == "agent").map(|d| (d.name.clone(), d.details.iter().find(|(key, _)| key == "model").map(|(_, value)| value.clone()).unwrap_or_default())).collect();
            if !agents.is_empty() {
                ui.add_space(6.0);
                ui.strong("Agent models");
                for (agent, source_model) in agents {
                    let selected = tab.agent_models.entry(agent.clone()).or_default();
                    ui.label(RichText::new(&agent).size(11.0).strong());
                    let selected_text = if selected.trim().is_empty() {
                        if source_model.is_empty() { "Use model from source".to_owned() } else { format!("Source: {source_model}") }
                    } else {
                        selected.clone()
                    };
                    egui::ComboBox::from_id_salt(("agent_model", tab.id, &agent))
                        .width(ui.available_width() - 12.0)
                        .selected_text(selected_text)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(selected, String::new(), "Use model from source");
                            for model in &available_models {
                                ui.selectable_value(selected, model.clone(), model);
                            }
                        });
                    ui.add(egui::TextEdit::singleline(selected)
                        .desired_width(f32::INFINITY)
                        .hint_text("Custom model ID (optional)"));
                }
                if available_models.is_empty() {
                    ui.weak("No models discovered for this server; discover models or enter an exact model ID above.");
                }
            }
            for kind in ["agent","tool","policy","record"] {
                let declarations:Vec<_>=tab.analysis.iter().filter(|d|d.kind==kind).collect();
                if declarations.is_empty(){continue;}
                ui.add_space(10.0);ui.separator();ui.strong(match kind{"agent"=>"Agents","tool"=>"Integrations","policy"=>"Safety rules",_=>"Data types"});
                for d in declarations {
                    egui::CollapsingHeader::new(&d.name).id_salt((&d.kind,&d.name)).default_open(kind=="agent").show(ui,|ui|{
                        for (key,value) in &d.details {
                            ui.label(RichText::new(display_detail_name(key)).size(11.0).weak());ui.label(RichText::new(display_detail_value(value)).size(12.0));ui.add_space(3.0);
                        }
                    });
                }
            }
            ui.add_space(14.0);ui.label(RichText::new("Safety rules constrain agent actions. Workflows run with the permissions of this computer.").size(11.0).weak());
        });
    }
    fn output(&mut self, ui: &mut egui::Ui) {
        let mut source_target: Option<(PathBuf, usize, usize)> = None;
        ui.horizontal(|ui| {
            for (name, tab) in [
                ("Timeline", OutputTab::Timeline),
                ("Console", OutputTab::Console),
                ("Result", OutputTab::Result),
                ("Problems", OutputTab::Problems),
            ] {
                ui.selectable_value(&mut self.output, tab, name);
            }
            ui.separator();
            ui.label(RichText::new(&self.run_status).strong());
            ui.weak(&self.run_name);
        });
        ui.separator();
        egui::ScrollArea::both().id_salt("run_output").auto_shrink([false,false]).show(ui,|ui|{match self.output {
            OutputTab::Timeline=>{
                if self.rows.is_empty(){ui.add_space(14.0);ui.weak("Run a workflow to inspect actual agent, model, tool, and microphone activity.");}
                else {
                    egui::Grid::new("timeline_grid").num_columns(5).striped(true).spacing([20.0,7.0]).show(ui,|ui| {
                        for title in ["STATE","KIND","OPERATION","DETAIL","TIME"]{ui.label(RichText::new(title).size(10.0).weak());}ui.end_row();
                        for row in &self.rows {
                            let (state,color)=match row.outcome {Some((true,_))=>("Done",Color32::from_rgb(48,112,73)),Some((false,_))=>("Failed",Color32::from_rgb(160,64,46)),None if self.runner.is_none()=>("Stopped",Color32::from_rgb(112,116,124)),None=>("Running",Color32::from_rgb(46,91,147))};
                            ui.colored_label(color,state);ui.label(&row.kind);
                            ui.label(&row.name);
                            ui.label(&row.detail);let ms=row.outcome.map(|(_,ms)|ms).unwrap_or(row.started.elapsed().as_millis() as u64);ui.monospace(format!("{:.2}s",ms as f64/1000.0));ui.end_row();
                        }
                    });
                }
            },
            OutputTab::Console=>{let mut text=self.console.iter().cloned().collect::<Vec<_>>().join("\n");if text.is_empty(){ui.weak("Script logs and runtime diagnostics appear here.");}else{ui.add(egui::TextEdit::multiline(&mut text).font(FontId::monospace(12.0)).desired_width(f32::INFINITY).interactive(false).frame(false));}},
            OutputTab::Result=>if let Some(result)=&self.result {let mut text=result.clone();ui.add(egui::TextEdit::multiline(&mut text).font(FontId::monospace(12.0)).desired_width(f32::INFINITY).interactive(false).frame(false));if ui.button("Copy JSON").clicked(){ui.ctx().copy_text(result.clone());}}else{ui.weak("The completed workflow's return value appears here as JSON.");},
            OutputTab::Problems=>{
                let tab=&self.tabs[self.active];
                for phase in [DiagnosticPhase::Syntax, DiagnosticPhase::Analysis, DiagnosticPhase::Type, DiagnosticPhase::Lint] {
                    let diagnostics = tab.diagnostics.iter().filter(|diagnostic| diagnostic.phase == phase).collect::<Vec<_>>();
                    if diagnostics.is_empty() { continue; }
                    ui.label(RichText::new(format!("{} ({})", phase_name(phase), diagnostics.len())).strong());
                    for diagnostic in diagnostics {
                        let site = &diagnostic.primary_span.start;
                        ui.horizontal(|ui| {
                            if ui.small_button(format!("{}  {}:{}:{}", diagnostic.code, site.file, site.line, site.column)).clicked() {
                                source_target = Some(diagnostic_source_target(diagnostic));
                            }
                            ui.colored_label(if diagnostic.severity == Severity::Error { Color32::from_rgb(160, 64, 46) } else { Color32::from_rgb(145, 104, 20) }, format!("{:?}", diagnostic.severity));
                        });
                        ui.label(&diagnostic.message);
                        if let Some(help) = &diagnostic.help { ui.weak(help); }
                    }
                }
                if tab.diagnostics.is_empty() && tab.checked==Some(tab.revision) {
                    ui.label("Workflow is ready to run.");
                } else if tab.checked != Some(tab.revision) && tab.error.is_none() {
                    ui.weak("Preparing workflow…");
                }
                if let Some(error) = runtime_error_for_file(
                    self.run_error.as_ref(),
                    tab.doc.path.as_deref(),
                ) {
                    ui.label(RichText::new("Runtime").strong());
                    ui.horizontal(|ui| {
                        if ui.small_button(format!("CAMEL-RUNTIME-001  {}:{}:{}", error.site.file, error.site.line, error.site.column)).clicked() {
                            source_target = Some((PathBuf::from(&error.site.file), error.site.line, error.site.column));
                        }
                        ui.colored_label(Color32::from_rgb(160, 64, 46), "Error");
                    });
                    ui.label(&error.message);
                }
            },
        }});
        if let Some((path, line, column)) = source_target {
            let canonical_target = canonical_path(&path);
            if let Some(index) = self.tabs.iter().position(|tab| {
                tab.doc
                    .path
                    .as_ref()
                    .is_some_and(|file| canonical_path(file) == canonical_target)
            }) {
                self.active = index;
            } else if path.exists() {
                self.open(&path);
            }
            if let Some(tab) = self.tabs.get_mut(self.active) {
                tab.jump = Some((line, column));
            }
        }
    }
    fn center(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>) {
        self.source_editor(ui, action);
    }
    fn source_editor(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>) {
        egui::ScrollArea::horizontal()
            .id_salt("document_tabs")
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    for (index, tab) in self.tabs.iter().enumerate() {
                        let label = format!(
                            "{}{}",
                            tab.doc.name(),
                            if tab.doc.dirty() { " *" } else { "" }
                        );
                        if ui.selectable_label(self.active == index, label).clicked() {
                            self.active = index;
                        }
                        if ui.small_button("×").on_hover_text("Close script").clicked() {
                            *action = Some(Action::Close(index));
                        }
                    }
                });
            });
        ui.separator();
        if !self.tabs[self.active].doc.is_camel() {
            if self.tabs[self.active].doc.is_flow() {
                ui.horizontal_wrapped(|ui| {
                    ui.weak("Society flow JSON · validate structure with Ctrl+F5");
                    if ui.button("Open Society Manager").clicked() {
                        self.open_society_manager();
                    }
                });
            } else {
                let source_kind = if self.tabs[self.active].doc.is_python() {
                    "Python"
                } else if self.tabs[self.active].doc.is_json() {
                    "JSON"
                } else {
                    "Text/source"
                };
                ui.label(
                    RichText::new(format!(
                        "{source_kind} file • view and edit only; Camel runs .camel files"
                    ))
                    .weak(),
                );
            }
            ui.separator();
        }
        if self.find_open {
            let mut next = false;
            ui.horizontal(|ui| {
                ui.label("Find:");
                let response =
                    ui.add(egui::TextEdit::singleline(&mut self.find).desired_width(220.0));
                if self.find_focus {
                    response.request_focus();
                    self.find_focus = false;
                }
                next = ui.button("Next").clicked()
                    || response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                if ui.small_button("Close").clicked() {
                    self.find_open = false;
                }
            });
            if next && !self.find.is_empty() {
                let tab = &mut self.tabs[self.active];
                let from = editor::character_at(&tab.doc.text, tab.cursor.0, tab.cursor.1);
                let bytes = tab
                    .doc
                    .text
                    .char_indices()
                    .nth(from + 1)
                    .map(|(i, _)| i)
                    .unwrap_or(tab.doc.text.len());
                let found = tab.doc.text[bytes..]
                    .find(&self.find)
                    .map(|i| i + bytes)
                    .or_else(|| tab.doc.text.find(&self.find));
                if let Some(i) = found {
                    let prefix = &tab.doc.text[..i];
                    tab.jump = Some((
                        prefix.bytes().filter(|b| *b == b'\n').count() + 1,
                        prefix.rsplit('\n').next().unwrap_or("").chars().count() + 1,
                    ));
                } else {
                    self.notice = Some("No matching text".into());
                }
            }
            ui.separator();
        }
        let active_file = self.tabs[self.active]
            .doc
            .path
            .as_ref()
            .map(|path| canonical_path(path))
            .or_else(|| Some(canonical_path(&self.root.join("Untitled.camel"))));
        let mut editor_diagnostics = self.tabs[self.active]
            .diagnostics
            .iter()
            .filter(|diagnostic| {
                let path = PathBuf::from(&diagnostic.primary_span.start.file);
                active_file
                    .as_ref()
                    .is_some_and(|active| canonical_path(&path) == *active)
            })
            .cloned()
            .collect::<Vec<_>>();
        if let Some(error) = self
            .run_error
            .as_ref()
            .map(|diagnostic| diagnostic.error.clone())
        {
            if active_file
                .as_ref()
                .is_some_and(|active| canonical_path(Path::new(&error.site.file)) == *active)
            {
                editor_diagnostics.push(Diagnostic::from_error(
                    "CAMEL-RUNTIME-001",
                    DiagnosticPhase::Runtime,
                    error,
                ));
            }
        }
        let tab = &mut self.tabs[self.active];
        let syntax_source = tab.doc.is_camel() || tab.doc.is_json();
        let (changed, cursor) = editor::show(
            ui,
            &mut tab.doc.text,
            egui::Id::new(("editor", tab.id)),
            tab.jump.take(),
            &editor_diagnostics,
            syntax_source,
        );
        tab.cursor = cursor;
        if changed {
            tab.invalidate_analysis();
            tab.revision += 1;
            tab.changed = Instant::now();
        }
    }
    fn dialogs(&mut self, ctx: &egui::Context) {
        if self.about {
            egui::Window::new("About Camel Studio").collapsible(false).resizable(false).open(&mut self.about).show(ctx,|ui|{
                ui.heading("Camel Studio");ui.label(concat!("v.", env!("CARGO_PKG_VERSION"), " • native Camel code editor"));ui.separator();
                ui.label("Edit a script, configure its inputs, and inspect workflow results.");ui.label("Ctrl+O: open script\nCtrl+F5: validate\nF5: run • Shift+F5: stop");ui.separator();
                ui.label("Stop ends the active run. Completed file writes are not undone.\nIt does not unload models or stop LM Studio.\nFinish recording ends an open capture.\nValidate checks setup without starting a run. Workflows use this computer's permissions.");
            });
        }
        if self.approval_dialog {
            let mut approve = false;
            let mut cancel = false;
            egui::Modal::new(egui::Id::new("run_capability_approval")).show(ctx, |ui| {
                ui.heading("Approve capabilities for this run");
                ui.label("The worker will block effects that are not selected here.");
                for (name, label) in [
                    ("model", "Model calls"),
                    ("microphone", "Microphone capture"),
                    ("file-read", "File reads"),
                    ("file-write", "File writes"),
                    ("memory-read", "Scoped memory reads"),
                    ("memory-write", "Scoped memory proposals/state writes"),
                    ("network", "Network access"),
                    ("shell", "Shell access"),
                ] {
                    let mut selected = self.approved_capabilities.contains(name);
                    if ui.checkbox(&mut selected, label).changed() {
                        if selected {
                            self.approved_capabilities.insert(name.to_owned());
                        } else {
                            self.approved_capabilities.remove(name);
                        }
                    }
                }
                ui.separator();
                ui.add_enabled_ui(self.managed_society_launch.is_none(), |ui| {
                    ui.checkbox(&mut self.society_enabled,"Run agent society (sealed task registry)");
                });
                if self.society_enabled {
                    ui.add_enabled_ui(self.managed_society_launch.is_none(), |ui| {
                        ui.add(egui::TextEdit::singleline(&mut self.society_registry).hint_text("Compiled society registry JSON").desired_width(320.0));
                        ui.add(egui::TextEdit::singleline(&mut self.society_database).hint_text("Private society SQLite path").desired_width(320.0));
                    });
                    ui.label("Registry defines all entries, arguments, permissions and artifact checks. Member jobs are durable; no automatic graph retry.");
                    ui.separator();
                }
                ui.checkbox(&mut self.memory_enabled,"Persistent agent memory (scoped grant)");
                if self.memory_enabled {
                    ui.add(egui::TextEdit::singleline(&mut self.memory_database).hint_text("Provisioned memory SQLite path").desired_width(320.0));
                    ui.label("Launch Studio with an agent-only CAMEL_MEMORY_TOKEN. Memory is never promoted by the model; use the memory CLI for owner verification and deletion.");
                    ui.separator();
                }
                ui.checkbox(&mut self.durable_enabled, "Durable job (retain sensitive checkpoints, receipts and results)");
                if self.durable_enabled {
                    ui.label("Use a private SQLite path. Confirmed effects replay; uncertain effects block.");
                    ui.add(egui::TextEdit::singleline(&mut self.durable_database).hint_text("Durable database path").desired_width(320.0));
                    ui.add(egui::TextEdit::singleline(&mut self.durable_resume_job).hint_text("Resume job ID (empty creates a job)").desired_width(320.0));
                    ui.checkbox(&mut self.durable_suspend, "Suspend at the next checkpoint");
                    if self.durable_suspend {
                        ui.horizontal(|ui| {
                            ui.label("Wait (ms)");
                            ui.add(egui::DragValue::new(&mut self.durable_wait_ms).range(0..=86_400_000));
                        });
                    }
                    ui.label("Copy the job ID from Console to resume. Same source, arguments, approvals and model settings are required.");
                    ui.separator();
                }
                ui.label("Legacy checkpoint and resume");
                ui.checkbox(&mut self.resume_checkpoint, "Resume from this checkpoint");
                ui.add(
                    egui::TextEdit::singleline(&mut self.checkpoint_path)
                        .hint_text("Checkpoint file path")
                        .desired_width(320.0),
                );
                ui.label("Replay cassette and report");
                ui.checkbox(
                    &mut self.replay_cassette,
                    "Replay cassette (otherwise record)",
                );
                ui.add(
                    egui::TextEdit::singleline(&mut self.cassette_path)
                        .hint_text("Cassette file path")
                        .desired_width(320.0),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut self.evaluation_report_path)
                        .hint_text("Optional evaluation report path")
                        .desired_width(320.0),
                );
                ui.horizontal(|ui| {
                    approve = ui.button("Approve and run").clicked();
                    cancel = ui.button("Cancel").clicked();
                });
            });
            if approve {
                self.approval_dialog = false;
                self.approval_confirmed = true;
                self.run();
                self.clear_managed_society_mode();
            } else if cancel {
                self.approval_dialog = false;
                self.clear_managed_society_mode();
            }
        }
        let Some(pending) = self.pending else {
            return;
        };
        let mut choice = None;
        egui::Modal::new(egui::Id::new("unsaved_changes")).show(ctx, |ui| {
            ui.heading(match pending {
                Pending::Quit => "Close Camel Studio?",
                Pending::Close(_) => "Close script?",
            });
            ui.label("Unsaved edits will be lost if discarded.");
            if let Some(notice) = &self.notice {
                ui.colored_label(Color32::from_rgb(160, 64, 46), notice);
            }
            if self.runner.is_some() && matches!(pending, Pending::Quit) {
                ui.label("Closing also stops the active worker; prior side effects remain.");
            }
            ui.horizontal(|ui| {
                if ui.button("Save and close").clicked() {
                    choice = Some(0);
                }
                if ui.button("Discard and close").clicked() {
                    choice = Some(1);
                }
                if ui.button("Cancel").clicked() {
                    choice = Some(2);
                }
            });
        });
        if let Some(choice) = choice {
            if choice == 2 {
                self.pending = None;
                return;
            }
            if choice == 0 {
                let indices: Vec<usize> = match pending {
                    Pending::Close(i) => vec![i],
                    Pending::Quit => self
                        .tabs
                        .iter()
                        .enumerate()
                        .filter(|(_, t)| t.doc.dirty())
                        .map(|(i, _)| i)
                        .collect(),
                };
                for i in indices {
                    if self.tabs[i].doc.dirty() && !self.save(i, false) {
                        return;
                    }
                }
            }
            self.pending = None;
            match pending {
                Pending::Close(i) => self.close_tab(i),
                Pending::Quit => {
                    self.runner = None;
                    self.allow_close = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
    }
    fn society_tab(&self, path: &Path) -> Option<usize> {
        let path = canonical_path(path);
        self.tabs
            .iter()
            .position(|tab| tab.doc.path.as_ref() == Some(&path))
    }

    fn ensure_society_tab(&mut self, path: &Path) -> Option<usize> {
        if let Some(index) = self.society_tab(path) {
            return Some(index);
        }
        if !path.is_file() {
            return None;
        }
        let previous = self.active;
        self.open(path);
        self.active = previous;
        self.society_tab(path)
    }

    fn open_society_manager(&mut self) {
        let active = self.tabs[self.active].doc.path.clone();
        if self.runner.is_none() && self.managed_society_launch.is_none() {
            self.society_manager.open_for(active.as_deref());
            self.open_society_files();
        } else {
            self.society_manager.open = true;
        }
    }

    fn open_society_files(&mut self) {
        if let Some(source) = self.society_manager.source.clone() {
            self.ensure_society_tab(&source);
        }
        if let Some(flow) = self.society_manager.flow.clone() {
            self.ensure_society_tab(&flow);
        }
    }

    fn new_society_flow(&mut self) -> Result<(), String> {
        let source = self
            .society_manager
            .source
            .clone()
            .ok_or("Select saved Camel source first.")?;
        let path = society_manager::companion_flow(&source);
        if path.exists() {
            self.society_manager.set_flow(path.clone());
            self.ensure_society_tab(&path);
            self.society_manager.message = Some("Companion already exists; opened without overwriting. Edit it or explicitly replace its editor text with a template.".into());
            return Ok(());
        }
        let declarations = self
            .ensure_society_tab(&source)
            .map(|index| self.tabs[index].analysis.clone())
            .unwrap_or_default();
        let text = if society_manager::matches_lesson(&declarations) {
            society_manager::LESSON_FLOW.to_owned()
        } else {
            society_manager::starter_flow()
        };
        let mut document = Document::new(text);
        document.save(&path)?;
        self.society_manager.set_flow(canonical_path(&path));
        self.open_society_files();
        self.files = document::scripts(&self.root);
        self.society_manager.message = Some("Companion flow created. Configure the tasks and publication contract, then save and compile.".into());
        Ok(())
    }

    fn new_society_lesson(&mut self, folder: &Path) -> Result<(), String> {
        let source = folder.join("release_society.camel");
        let flow = society_manager::companion_flow(&source);
        if source.exists() || flow.exists() {
            return Err("Example files already exist in this folder. Select an empty folder or open the existing files; nothing was overwritten.".into());
        }
        let mut source_doc = Document::new(society_manager::LESSON_SOURCE.to_owned());
        let mut flow_doc = Document::new(society_manager::LESSON_FLOW.to_owned());
        source_doc.save(&source)?;
        flow_doc.save(&flow).map_err(|error| {
            format!("Source was created, but companion flow could not be saved: {error}")
        })?;
        self.society_manager.set_source(canonical_path(&source));
        self.society_manager.set_flow(canonical_path(&flow));
        self.open_society_files();
        self.files = document::scripts(&self.root);
        self.society_manager.message = Some("Lesson 7 example created. Select your model for the six agents and save, compile & run.".into());
        Ok(())
    }

    fn compile_society(&mut self, launch: bool) -> Result<(), String> {
        if self.runner.is_some() || self.approval_dialog || self.society_manager.busy() {
            return Err("Finish the current run or approval first.".into());
        }
        let source = self
            .society_manager
            .source
            .clone()
            .ok_or("Select saved Camel source.")?;
        let flow = self
            .society_manager
            .flow
            .clone()
            .ok_or("Select a society flow.")?;
        let source_index = self
            .ensure_society_tab(&source)
            .ok_or("Open or save the Camel source first.")?;
        let flow_index = self
            .ensure_society_tab(&flow)
            .ok_or("Create or open the companion flow first.")?;
        if !self.tabs[source_index].doc.is_camel() || !self.tabs[flow_index].doc.is_flow() {
            return Err("Select a .camel source and a .flow.json file.".into());
        }
        society_manager::parse_flow(&self.tabs[flow_index].doc.text)?;
        if self.tabs.iter().enumerate().any(|(index, tab)| {
            index != source_index
                && index != flow_index
                && tab.doc.path.is_some()
                && tab.doc.dirty()
        }) {
            return Err("Save other edited files first, especially imported Camel modules.".into());
        }
        for index in [source_index, flow_index] {
            if self.tabs[index].doc.dirty() && !self.save(index, false) {
                return Err("Could not save the selected file; edits remain in the editor.".into());
            }
            if !self.tabs[index].doc.unchanged_on_disk() {
                return Err(
                    "A selected file changed outside Studio. Reopen it before compiling.".into(),
                );
            }
        }
        self.society_manager.compile(
            self.tabs[source_index]
                .doc
                .path
                .clone()
                .ok_or("Missing source path")?,
            self.tabs[flow_index]
                .doc
                .path
                .clone()
                .ok_or("Missing flow path")?,
            self.tabs[source_index].doc.text.clone(),
            self.tabs[flow_index].doc.text.clone(),
            launch,
        );
        Ok(())
    }

    fn prepare_managed_society_run(&mut self, receipt: CompileReceipt) -> Result<(), String> {
        if self.runner.is_some() || self.approval_dialog || self.pending.is_some() {
            return Err(
                "Another run or dialog is active. Compile and run again after closing it.".into(),
            );
        }
        let source = self
            .society_tab(&receipt.source)
            .ok_or("Selected Camel source was closed.")?;
        let flow = self
            .society_tab(&receipt.flow)
            .ok_or("Selected flow was closed.")?;
        if self.tabs[source].doc.text != receipt.source_text
            || self.tabs[flow].doc.text != receipt.flow_text
            || self.society_manager.source.as_ref() != Some(&receipt.source)
            || self.society_manager.flow.as_ref() != Some(&receipt.flow)
            || self.society_manager.database_path()? != receipt.database
        {
            return Err(
                "Source, flow or database selection changed during compilation. Compile again."
                    .into(),
            );
        }
        receipt.check_files()?;
        self.active = source;
        self.society_enabled = true;
        self.society_registry = receipt.registry.to_string_lossy().into_owned();
        self.society_database = receipt.database.to_string_lossy().into_owned();
        // The manager's explicit run action selects society execution, which
        // cannot combine with standalone durable or legacy replay modes.
        self.durable_enabled = false;
        self.checkpoint_path.clear();
        self.resume_checkpoint = false;
        self.cassette_path.clear();
        self.replay_cassette = false;
        self.evaluation_report_path.clear();
        self.approval_confirmed = false;
        self.managed_society_launch = Some(receipt);
        self.society_manager.follow_new_run();
        self.run();
        Ok(())
    }

    fn clear_managed_society_mode(&mut self) {
        if self.managed_society_launch.take().is_some() {
            self.society_enabled = false;
            self.society_registry.clear();
            self.society_database.clear();
        }
    }

    fn draw_society_manager(&mut self, ctx: &egui::Context) {
        if !self.society_manager.open && !self.society_manager.busy() {
            return;
        }
        let source_index = self
            .society_manager
            .source
            .as_deref()
            .and_then(|path| self.society_tab(path));
        let flow_index = self
            .society_manager
            .flow
            .as_deref()
            .and_then(|path| self.society_tab(path));
        let declarations = source_index
            .map(|index| self.tabs[index].analysis.clone())
            .unwrap_or_default();
        let mut models = source_index
            .map(|index| self.tabs[index].agent_models.clone())
            .unwrap_or_default();
        let available = self.model_manager.available_model_names(&self.endpoint);
        let before = flow_index.map(|index| self.tabs[index].doc.text.clone());
        let action = self.society_manager.show(
            ctx,
            &self.root,
            flow_index.map(|index| &mut self.tabs[index].doc),
            &declarations,
            &mut models,
            &available,
            &mut self.endpoint,
            self.runner.is_some() || self.approval_dialog,
        );
        if let Some(index) = source_index {
            self.tabs[index].agent_models = models;
        }
        if let Some(index) = flow_index {
            if before.as_deref() != Some(self.tabs[index].doc.text.as_str()) {
                self.tabs[index].invalidate_analysis();
                self.tabs[index].revision += 1;
                self.tabs[index].changed = Instant::now();
            }
        }
        let result = match action {
            Some(ManagerAction::ChooseSource) => {
                if let Some(path) = rfd::FileDialog::new()
                    .set_directory(&self.root)
                    .add_filter("Camel source", &["camel"])
                    .pick_file()
                {
                    self.society_manager.set_source(canonical_path(&path));
                    self.open_society_files();
                }
                Ok(())
            }
            Some(ManagerAction::ChooseFlow) => {
                if let Some(path) = rfd::FileDialog::new()
                    .set_directory(&self.root)
                    .add_filter("Flow JSON", &["json"])
                    .pick_file()
                {
                    if society_manager::is_flow(&path) {
                        self.society_manager.set_flow(canonical_path(&path));
                        self.open_society_files();
                        Ok(())
                    } else {
                        Err("Choose a .flow.json definition, not a compiled registry or arbitrary JSON.".into())
                    }
                } else {
                    Ok(())
                }
            }
            Some(ManagerAction::OpenFiles) => {
                self.open_society_files();
                Ok(())
            }
            Some(ManagerAction::NewFlow) => self.new_society_flow(),
            Some(ManagerAction::NewLesson) => {
                if let Some(folder) = rfd::FileDialog::new()
                    .set_directory(&self.root)
                    .pick_folder()
                {
                    self.new_society_lesson(&folder)
                } else {
                    Ok(())
                }
            }
            Some(ManagerAction::Models) => {
                self.model_manager.open(&self.endpoint);
                Ok(())
            }
            Some(ManagerAction::Compile { launch }) => self.compile_society(launch),
            Some(ManagerAction::Stop) => {
                self.action(Action::Stop, ctx);
                Ok(())
            }
            None => Ok(()),
        };
        if let Err(error) = result {
            self.society_manager.message = Some(error);
        }
        if let Some(receipt) = self.society_manager.take_launch() {
            if let Err(error) = self.prepare_managed_society_run(receipt) {
                self.society_manager.message = Some(error);
            }
        }
    }

    pub fn draw(&mut self, ctx: &egui::Context) {
        self.poll();
        self.analyze(false);
        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_close {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.action(Action::Quit, ctx);
        }
        let mut action = if self.pending.is_none() {
            self.shortcuts(ctx)
        } else {
            None
        };
        egui::TopBottomPanel::top("menus").show(ctx, |ui| self.menu(ui, &mut action));
        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            let tab = &self.tabs[self.active];
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(if tab.checked != Some(tab.revision) {
                        "Preparing…"
                    } else if tab.error.is_some() {
                        "Needs attention"
                    } else {
                        "Ready"
                    })
                    .size(11.0),
                );
            });
        });
        egui::TopBottomPanel::bottom("runs")
            .resizable(true)
            .default_height(210.0)
            .min_height(110.0)
            .show(ctx, |ui| self.output(ui));
        egui::SidePanel::left("project")
            .resizable(true)
            .default_width(215.0)
            .width_range(160.0..=360.0)
            .show(ctx, |ui| self.project(ui));
        egui::SidePanel::right("orchestration")
            .resizable(true)
            .default_width(285.0)
            .width_range(240.0..=450.0)
            .show(ctx, |ui| self.inspector(ui));
        egui::CentralPanel::default()
            .frame(egui::Frame::central_panel(&ctx.style()).fill(Color32::WHITE))
            .show(ctx, |ui| self.center(ui, &mut action));
        if self.pending.is_none() {
            if let Some(a) = action {
                self.action(a, ctx);
            }
        }
        self.dialogs(ctx);
        self.library_manager.show(ctx);
        self.model_manager.show(ctx);
        if let Some(endpoint) = self.model_manager.take_endpoint_for_runs() {
            self.endpoint = endpoint;
            self.notice = Some("Model server selected for the next workflow run.".into());
        }
        self.draw_society_manager(ctx);
        let tab = &self.tabs[self.active];
        let workflow_title = tab
            .doc
            .path
            .as_deref()
            .and_then(Path::file_stem)
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Workflow".into());
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!(
            "{workflow_title} — Camel Studio{}",
            if tab.doc.dirty() { " *" } else { "" }
        )));
        if self.runner.is_some() || self.tabs.iter().any(|t| t.checked != Some(t.revision)) {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
        #[cfg(feature = "capture")]
        if self.capture.active() {
            let checked = self.tabs[self.active].checked == Some(self.tabs[self.active].revision);
            if self.capture.run_pending && checked {
                self.capture.run_pending = false;
                self.run();
            }
            if self.capture.tick(
                ctx,
                checked && !self.capture.run_pending && self.runner.is_none(),
            ) {
                self.allow_close = true;
            }
        }
    }
}
impl eframe::App for Studio {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.draw(ctx);
    }
    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        self.runner = None;
    }
}
fn discover_root(initial: Option<&Path>) -> PathBuf {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let exe = std::env::current_exe().ok();
    if let Some(path) = initial.and_then(|p| p.canonicalize().ok()) {
        if path.is_dir() {
            return path;
        }
        let parent = path.parent().unwrap();
        return parent
            .ancestors()
            .find(|p| p.join("Camel/examples").is_dir())
            .unwrap_or(parent)
            .into();
    }
    for start in [
        exe.as_deref().and_then(Path::parent),
        Some(cwd.as_path()),
        Some(Path::new(env!("CARGO_MANIFEST_DIR"))),
    ]
    .into_iter()
    .flatten()
    {
        for p in start.ancestors() {
            if p.join("Camel/examples").is_dir() {
                return p.canonicalize().unwrap_or_else(|_| p.into());
            }
            if p.join("Camel-Language/Camel/examples").is_dir() {
                let root = p.join("Camel-Language");
                return root.canonicalize().unwrap_or(root);
            }
        }
    }
    initial.and_then(Path::parent).unwrap_or(&cwd).into()
}
fn display_type(ty: &str) -> String {
    if let Some(inner) = ty.strip_suffix("[]") {
        return format!("List of {}", display_type(inner).to_lowercase());
    }
    match ty {
        "string" | "text" => "Text".into(),
        "int" | "integer" => "Whole number".into(),
        "float" | "number" => "Number".into(),
        "bool" | "boolean" => "Yes / no".into(),
        "any" => "Any value".into(),
        _ => "Structured value".into(),
    }
}
fn phase_name(phase: DiagnosticPhase) -> &'static str {
    match phase {
        DiagnosticPhase::Syntax => "Syntax",
        DiagnosticPhase::Analysis => "Analysis",
        DiagnosticPhase::Type => "Types",
        DiagnosticPhase::Lint => "Lint",
        DiagnosticPhase::Runtime => "Runtime",
    }
}
fn diagnostic_source_target(diagnostic: &Diagnostic) -> (PathBuf, usize, usize) {
    let site = &diagnostic.primary_span.start;
    (PathBuf::from(&site.file), site.line, site.column)
}
fn display_detail_name(name: &str) -> &str {
    match name {
        "model" => "Model",
        "system" => "Instructions",
        "maxTurns" => "Turn limit",
        "maxToolCalls" => "Tool-call limit",
        "allowNetwork" => "Network access",
        "allowFileRead" => "File access",
        "allowFileWrite" => "File changes",
        "allowMemoryRead" => "Scoped memory reads",
        "allowMemoryWrite" => "Scoped memory proposals",
        "allowShell" => "Command access",
        "policy" => "Safety rules",
        "response" => "Response format",
        "returns" => "Response format",
        _ => name,
    }
}
fn display_detail_value(value: &str) -> String {
    if value.starts_with("env(") || value.starts_with("<expression") {
        return "Configured automatically".into();
    }
    if value.starts_with('[') {
        return "Configured values".into();
    }
    if let Ok(text) = serde_json::from_str::<String>(value) {
        return text;
    }
    match value {
        "true" => "Enabled".into(),
        "false" => "Disabled".into(),
        "string" | "text" | "int" | "integer" | "float" | "number" | "bool" | "boolean" | "any" => {
            display_type(value)
        }
        _ => value.into(),
    }
}
fn configure(ctx: &egui::Context) {
    ctx.set_visuals(egui::Visuals::light());
    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(8.0, 6.0);
    style.spacing.button_padding = egui::vec2(9.0, 4.0);
    style.visuals.panel_fill = Color32::from_rgb(245, 246, 248);
    style.visuals.window_fill = Color32::from_rgb(250, 250, 251);
    style.visuals.selection.bg_fill = Color32::from_rgb(204, 223, 243);
    style.visuals.selection.stroke = egui::Stroke::new(1.0_f32, Color32::from_rgb(39, 67, 97));
    for widget in [
        &mut style.visuals.widgets.inactive,
        &mut style.visuals.widgets.hovered,
        &mut style.visuals.widgets.active,
    ] {
        widget.corner_radius = egui::CornerRadius::same(3);
    }
    style
        .text_styles
        .insert(egui::TextStyle::Body, FontId::proportional(13.0));
    style
        .text_styles
        .insert(egui::TextStyle::Button, FontId::proportional(13.0));
    style
        .text_styles
        .insert(egui::TextStyle::Heading, FontId::proportional(17.0));
    ctx.set_style(style);
    #[cfg(windows)]
    {
        let mut fonts = egui::FontDefinitions::default();
        for (name, path, family) in [
            (
                "Segoe UI",
                r"C:\Windows\Fonts\segoeui.ttf",
                egui::FontFamily::Proportional,
            ),
            (
                "Consolas",
                r"C:\Windows\Fonts\consola.ttf",
                egui::FontFamily::Monospace,
            ),
        ] {
            if let Ok(bytes) = std::fs::read(path) {
                fonts.font_data.insert(
                    name.into(),
                    std::sync::Arc::new(egui::FontData::from_owned(bytes)),
                );
                fonts
                    .families
                    .entry(family)
                    .or_default()
                    .insert(0, name.into());
            }
        }
        ctx.set_fonts(fonts);
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_problem_is_visible_only_on_its_run_file() {
        let site = camel_audio_runtime::language::Site {
            file: "workflow.camel".into(),
            line: 1,
            column: 1,
            offset: 0,
            end_line: 1,
            end_column: 1,
            end_offset: 0,
        };
        let diagnostic = RuntimeDiagnostic {
            run_file: PathBuf::from("workflow.camel"),
            error: Error::at(&site, "runtime failure"),
        };

        assert!(
            runtime_error_for_file(Some(&diagnostic), Some(Path::new("workflow.camel"))).is_some()
        );
        assert!(
            runtime_error_for_file(Some(&diagnostic), Some(Path::new("other.camel"))).is_none()
        );
        assert!(runtime_error_for_file(Some(&diagnostic), None).is_none());
    }

    #[test]
    fn ui_lays_out_a_real_checked_program() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .to_path_buf();
        let mut app = Studio::empty(root.clone());
        app.open(&root.join("Camel/examples/programming_core.camel"));
        let p = CompiledProgram::load(app.tabs[0].doc.path.as_ref().unwrap()).unwrap();
        app.tabs[0].analysis = p.declarations();
        app.tabs[0].checked = Some(0);
        app.tabs[0].select_workflow("Main".into());
        let ctx = egui::Context::default();
        configure(&ctx);
        let out = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1320.0, 880.0),
                )),
                ..Default::default()
            },
            |ctx| app.draw(ctx),
        );
        assert!(!out.shapes.is_empty());
        assert_eq!(app.tabs[0].arguments.len(), 1);
        assert!(app.runner.is_none());
    }
    #[test]
    fn imported_problem_navigation_opens_and_highlights_its_source() {
        let directory = tempfile::tempdir().unwrap();
        let entry_path = directory.path().join("main.camel");
        let imported_path = directory.path().join("support.camel");
        let entry_source = "import \"support.camel\"; workflow int Main() { return Helper(); }";
        let imported_source = "int Helper() { int invalid = \"wrong\"; return 1; }";
        std::fs::write(&entry_path, entry_source).unwrap();
        std::fs::write(&imported_path, imported_source).unwrap();
        let entry_path = entry_path.canonicalize().unwrap();
        let imported_path = imported_path.canonicalize().unwrap();
        let entry_analysis = analyze_buffer(&entry_path, entry_source);
        let diagnostic = entry_analysis
            .diagnostics()
            .iter()
            .find(|diagnostic| diagnostic.code == "CAMEL-TYPE-001")
            .expect("imported-file diagnostic");
        let (target, line, column) = diagnostic_source_target(diagnostic);
        assert_eq!(target, imported_path);
        assert_eq!(
            (line, column),
            (1, imported_source.find("\"wrong\"").unwrap() + 1)
        );

        let imported_analysis = analyze_buffer(&target, imported_source);
        let job = editor::highlight(imported_source, imported_analysis.diagnostics());
        let span = &imported_analysis.diagnostics()[0].primary_span;
        let highlighted = job.sections.iter().any(|section| {
            section.byte_range.start <= span.start.offset
                && span.start.offset < section.byte_range.end
                && section.format.background == Color32::from_rgb(255, 226, 224)
        });
        assert!(highlighted, "imported diagnostic span was not highlighted");

        let mut app = Studio::empty(directory.path().to_path_buf());
        app.open(&entry_path);
        app.open(&target);
        app.tabs[app.active].jump = Some((line, column));
        assert_eq!(app.tabs[app.active].doc.path.as_ref(), Some(&target));
        assert_eq!(app.tabs[app.active].jump, Some((line, column)));
    }
    #[test]
    fn default_arguments_are_omitted_not_executed() {
        let p = CompiledProgram::from_source(
            "test.camel",
            "workflow int Main(int x = 3) { return x; }",
        )
        .unwrap();
        let mut tab = Tab::new(1, Document::new(String::new()));
        tab.analysis = p.declarations();
        tab.select_workflow("Main".into());
        assert!(tab.raw_arguments().unwrap().is_empty());
        assert_eq!(tab.arguments[0].text, "3");
        tab.arguments[0].set_override("9".into());
        assert_eq!(tab.raw_arguments().unwrap(), vec!["9"]);
        tab.arguments[0].reset();
        assert_eq!(tab.arguments[0].text, "3");
        assert!(tab.raw_arguments().unwrap().is_empty());
    }

    fn arguments_for(source: &str) -> Tab {
        let program = CompiledProgram::from_source("test.camel", source).unwrap();
        let mut tab = Tab::new(1, Document::new(String::new()));
        tab.analysis = program.declarations();
        tab.select_workflow("Main".into());
        tab
    }

    #[test]
    fn editing_later_input_preserves_earlier_literal_default() {
        let mut tab = arguments_for(
            "workflow int Main(int checks = 100, int failures = 10) { return checks - failures; }",
        );
        assert_eq!(tab.arguments[0].text, "100");
        assert_eq!(tab.arguments[1].text, "10");
        tab.arguments[1].set_override("25".into());
        assert_eq!(tab.raw_arguments().unwrap(), vec!["100", "25"]);
        tab.arguments[1].step_integer(1);
        assert_eq!(tab.raw_arguments().unwrap(), vec!["100", "26"]);
        tab.arguments[1].reset();
        assert_eq!(tab.arguments[1].text, "10");
        assert!(tab.raw_arguments().unwrap().is_empty());
    }

    #[test]
    fn integer_steps_preserve_exact_values_and_reject_overflow() {
        let mut tab = arguments_for("workflow int Main(int n = 3) { return n; }");
        let argument = &mut tab.arguments[0];
        argument.step_integer(-1);
        assert_eq!(argument.text, "2");
        assert!(!argument.use_default);
        argument.set_override(i64::MAX.to_string());
        argument.step_integer(1);
        assert_eq!(argument.text, i64::MAX.to_string());
        argument.step_integer(-1);
        assert_eq!(argument.text, (i64::MAX - 1).to_string());
        argument.set_override(i64::MIN.to_string());
        argument.step_integer(-1);
        assert_eq!(argument.text, i64::MIN.to_string());
        argument.set_override("not an integer".into());
        argument.step_integer(1);
        assert_eq!(argument.text, "not an integer");
    }

    #[test]
    fn boolean_and_string_inputs_keep_their_actual_defaults() {
        let mut tab = arguments_for(
            r#"workflow bool Main(bool accepted = false, string label = "release") { return accepted; }"#,
        );
        assert_eq!(tab.arguments[0].text, "false");
        assert_eq!(tab.arguments[1].text, "release");
        tab.arguments[0].set_override("true".into());
        tab.arguments[1].set_override(String::new());
        assert_eq!(tab.raw_arguments().unwrap(), vec!["true", ""]);
        tab.arguments[0].reset();
        assert_eq!(tab.raw_arguments().unwrap(), vec!["false", ""]);
        tab.arguments[1].reset();
        assert!(tab.raw_arguments().unwrap().is_empty());
    }

    #[test]
    fn computed_defaults_are_not_evaluated_by_studio() {
        let mut tab = arguments_for(
            "int Initial() { return 10; } workflow int Main(int count = Initial(), int failures = 0) { return count - failures; }",
        );
        assert!(tab.arguments[0].text.is_empty());
        assert!(tab.raw_arguments().unwrap().is_empty());
        tab.arguments[1].set_override("5".into());
        assert!(tab.raw_arguments().unwrap_err().contains("count"));
        tab.arguments[0].set_override("10".into());
        assert_eq!(tab.raw_arguments().unwrap(), vec!["10", "5"]);
        tab.arguments[0].reset();
        tab.arguments[1].reset();
        assert!(tab.raw_arguments().unwrap().is_empty());
    }

    #[test]
    fn reanalysis_updates_defaults_but_keeps_custom_values() {
        let mut tab = arguments_for(
            "workflow int Main(int checks = 100, int failures = 10) { return checks - failures; }",
        );
        tab.arguments[1].set_override("25".into());
        tab.analysis = CompiledProgram::from_source(
            "test.camel",
            "workflow int Main(int checks = 200, int failures = 20) { return checks - failures; }",
        )
        .unwrap()
        .declarations();
        tab.select_workflow("Main".into());
        assert_eq!(tab.arguments[0].text, "200");
        assert_eq!(tab.raw_arguments().unwrap(), vec!["200", "25"]);
        tab.arguments[1].reset();
        assert_eq!(tab.arguments[1].text, "20");
        assert!(tab.raw_arguments().unwrap().is_empty());
        tab.analysis = CompiledProgram::from_source(
            "test.camel",
            "workflow int Main(int checks) { return checks; }",
        )
        .unwrap()
        .declarations();
        tab.select_workflow("Main".into());
        assert!(!tab.arguments[0].use_default);
        assert!(tab.arguments[0].text.is_empty());
    }

    #[test]
    fn switching_workflows_does_not_carry_unrelated_input_overrides() {
        let mut tab = arguments_for(
            "workflow int Main(int n = 3) { return n; } workflow int Other(int n = 7) { return n; }",
        );
        tab.arguments[0].set_override("9".into());
        tab.select_workflow("Other".into());
        assert_eq!(tab.arguments[0].text, "7");
        assert!(tab.raw_arguments().unwrap().is_empty());
    }
}
