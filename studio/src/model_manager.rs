use eframe::egui;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Read, Seek, SeekFrom, Write},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
        Arc,
    },
    thread,
    time::Duration,
};

const HF_API: &str = "https://huggingface.co/api";
const DEFAULT_OLLAMA: &str = "http://localhost:11434";
const DEFAULT_LM_STUDIO: &str = "http://localhost:1234";
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(8);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_MODEL_LIST_BYTES: u64 = 2 * 1024 * 1024;
const MAX_ABANDONED_READS: usize = 4;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Provider {
    #[default]
    Auto,
    Ollama,
    LmStudio,
    Compatible,
}

impl Provider {
    fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto-detect",
            Self::Ollama => "Ollama",
            Self::LmStudio => "LM Studio",
            Self::Compatible => "OpenAI-compatible",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Operation {
    Read,
    Mutation,
}

fn cancelled(flag: &AtomicBool) -> Result<(), String> {
    if flag.load(Ordering::Relaxed) {
        Err("Operation cancelled; no further requests will be started.".into())
    } else {
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize)]
struct HubModel {
    id: String,
    #[serde(default)]
    downloads: u64,
    #[serde(default)]
    tags: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct HubFile {
    rfilename: String,
    #[serde(default)]
    size: Option<u64>,
}

#[derive(Clone, Debug, Deserialize)]
struct HubRepository {
    id: String,
    #[serde(default)]
    sha: String,
    #[serde(default)]
    siblings: Vec<HubFile>,
}

#[derive(Clone, Debug, Deserialize)]
struct OllamaModel {
    name: String,
    #[serde(default)]
    size: u64,
}

enum Update {
    Search(Result<Vec<HubModel>, String>),
    Repository(Result<HubRepository, String>),
    Installed(Result<LocalModels, String>),
    Progress(String),
    Imported(Result<String, String>),
    ModelAction(Result<String, String>),
}

struct LocalModels {
    provider: Provider,
    endpoint: String,
    installed: Vec<OllamaModel>,
    running: Option<BTreeSet<String>>,
    status_note: Option<String>,
}

#[derive(Default)]
pub struct ModelManager {
    open: bool,
    server_endpoint: String,
    provider: Provider,
    detected: Option<Provider>,
    discovered_endpoint: Option<String>,
    running_known: bool,
    query: String,
    hub_token: String,
    models: Vec<HubModel>,
    repository: Option<HubRepository>,
    selected_model: Option<String>,
    selected_file: Option<String>,
    installed: Vec<OllamaModel>,
    running: BTreeSet<String>,
    selected_for_loading: BTreeSet<String>,
    context_sizes: BTreeMap<String, String>,
    busy: Option<String>,
    message: Option<String>,
    pending_refresh_message: Option<String>,
    updates: Option<Receiver<Update>>,
    use_endpoint_for_runs: Option<String>,
    operation: Option<Operation>,
    cancel_flag: Option<Arc<AtomicBool>>,
    stopping: bool,
    abandoned_reads: Vec<Receiver<Update>>,
}

impl ModelManager {
    pub fn available_model_names(&self, workflow_endpoint: &str) -> Vec<String> {
        if self.discovered_endpoint.as_deref() != Some(endpoint(workflow_endpoint).as_str()) {
            return Vec::new();
        }
        self.installed
            .iter()
            .map(|model| model.name.clone())
            .collect()
    }

    fn clear_discovery(&mut self) {
        self.detected = None;
        self.discovered_endpoint = None;
        self.installed.clear();
        self.running.clear();
        self.running_known = false;
        self.selected_for_loading.clear();
        self.context_sizes.clear();
        self.pending_refresh_message = None;
    }

    pub fn open(&mut self, workflow_endpoint: &str) {
        let was_open = self.open;
        self.open = true;
        if self.updates.is_some() || was_open {
            return;
        }
        let configured = endpoint(workflow_endpoint);
        let configured = if configured.is_empty() {
            DEFAULT_LM_STUDIO.to_owned()
        } else {
            configured
        };
        if endpoint(&self.server_endpoint) != configured {
            self.clear_discovery();
            self.provider = Provider::Auto;
            self.server_endpoint = configured;
        }
        self.refresh_installed();
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        self.receive_updates();
        if self.updates.is_some() || !self.abandoned_reads.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if !self.open {
            return;
        }
        let mut open = self.open;
        egui::Window::new("Model Manager")
            .open(&mut open)
            .default_size([980.0, 650.0])
            .min_size([760.0, 480.0])
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("model_manager_content")
                    .auto_shrink([false, false])
                    .show(ui, |ui| self.content(ui));
            });
        self.open = open;
    }

    fn content(&mut self, ui: &mut egui::Ui) {
        ui.strong("Connect to a model service");
        let mut provider = self.provider;
        ui.add_enabled_ui(self.busy.is_none(), |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label("Provider");
                for choice in [
                    Provider::Auto,
                    Provider::LmStudio,
                    Provider::Ollama,
                    Provider::Compatible,
                ] {
                    ui.selectable_value(&mut provider, choice, choice.label());
                }
            });
        });
        if provider != self.provider {
            self.provider = provider;
            let current = endpoint(&self.server_endpoint);
            if current.is_empty() || current == DEFAULT_LM_STUDIO || current == DEFAULT_OLLAMA {
                match provider {
                    Provider::Ollama => self.server_endpoint = DEFAULT_OLLAMA.into(),
                    Provider::LmStudio => self.server_endpoint = DEFAULT_LM_STUDIO.into(),
                    _ => {}
                }
            }
            self.clear_discovery();
            self.message = None;
        }
        ui.horizontal(|ui| {
            ui.label("Server address");
            let changed = ui
                .add_enabled(
                    self.busy.is_none(),
                    egui::TextEdit::singleline(&mut self.server_endpoint)
                        .desired_width(260.0)
                        .hint_text("http://localhost:1234"),
                )
                .changed();
            if changed {
                self.clear_discovery();
                self.message = None;
            }
            if ui
                .add_enabled(self.busy.is_none(), egui::Button::new("Discover models"))
                .clicked()
            {
                self.refresh_installed();
            }
            if ui
                .add_enabled(
                    self.busy.is_none() && self.detected.is_some(),
                    egui::Button::new("Use for workflow runs"),
                )
                .clicked()
            {
                self.use_endpoint_for_runs = self.discovered_endpoint.clone();
                self.message = Some("Server selected for the next workflow run.".into());
            }
        });
        ui.weak("Discovery checks the model list, not inference. Start the server in its own app.");
        if let Some(busy) = self.busy.clone() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(busy);
                let label = if self.operation == Some(Operation::Read) {
                    "Cancel"
                } else {
                    "Request stop"
                };
                if ui
                    .add_enabled(!self.stopping, egui::Button::new(label))
                    .clicked()
                {
                    self.cancel_operation();
                }
            });
        }
        if let Some(message) = &self.message {
            ui.label(message);
        }
        if self.detected.is_none() {
            ui.weak("No verified connection. Choose a provider and discover models.");
            return;
        }
        ui.separator();
        if self.detected != Some(Provider::Ollama) {
            ui.strong("Models advertised by the server");
            if self.installed.is_empty() {
                ui.weak(
                    "The server responded but advertised no models. Load one in the server app.",
                );
            }
            for model in &self.installed {
                ui.horizontal_wrapped(|ui| {
                    ui.monospace(&model.name);
                    if ui.small_button("Copy ID").clicked() {
                        ui.ctx().copy_text(model.name.clone());
                    }
                });
            }
            ui.weak("Model discovery and workflow inference are available. Download, load, and unload models in the provider's own app.");
            return;
        }
        self.ollama_management(ui);
    }

    fn ollama_management(&mut self, ui: &mut egui::Ui) {
        ui.strong("Ollama model management");
        ui.horizontal(|ui| {
            ui.label("Hugging Face token");
            ui.add(
                egui::TextEdit::singleline(&mut self.hub_token)
                    .desired_width(260.0)
                    .password(true)
                    .hint_text("Optional; kept in memory only"),
            );
        });
        ui.separator();
        ui.horizontal(|ui| {
            ui.label("Find GGUF models");
            ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .desired_width(300.0)
                    .hint_text("Search Hugging Face"),
            );
            if ui
                .add_enabled(
                    self.busy.is_none() && !self.query.trim().is_empty(),
                    egui::Button::new("Search"),
                )
                .clicked()
            {
                self.search();
            }
        });

        egui::CollapsingHeader::new("Hugging Face search results")
            .id_salt("hf_search_results")
            .default_open(true)
            .show(ui, |ui| self.search_results(ui));
        ui.add_space(8.0);
        self.selected_repository_files(ui);

        ui.separator();
        ui.strong("Models installed in Ollama");
        if self.installed.is_empty() {
            ui.weak("Connected to Ollama; no installed models were returned.");
        }
        ui.vertical(|ui| {
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(
                        self.busy.is_none() && !self.selected_for_loading.is_empty(),
                        egui::Button::new("Load selected models"),
                    )
                    .clicked()
                {
                    self.load_selected();
                }
                if !self.selected_for_loading.is_empty() {
                    ui.weak(format!("{} selected", self.selected_for_loading.len()));
                }
            });
            let installed = self.installed.clone();
            for model in installed {
                ui.horizontal(|ui| {
                    let mut selected = self.selected_for_loading.contains(&model.name);
                    if ui.checkbox(&mut selected, "").changed() {
                        if selected {
                            self.selected_for_loading.insert(model.name.clone());
                        } else {
                            self.selected_for_loading.remove(&model.name);
                        }
                    }
                    ui.monospace(&model.name);
                    ui.weak(format_bytes(model.size));
                    if self.running.contains(&model.name) {
                        ui.weak("Loaded");
                        if ui
                            .add_enabled(self.busy.is_none(), egui::Button::new("Unload"))
                            .clicked()
                        {
                            self.unload_model(model.name.clone());
                        }
                    } else {
                        ui.weak(if self.running_known {
                            "Not loaded"
                        } else {
                            "Load status unknown"
                        });
                        let size = self
                            .context_sizes
                            .entry(model.name.clone())
                            .or_insert_with(|| "4096".into());
                        ui.add(
                            egui::TextEdit::singleline(size)
                                .desired_width(70.0)
                                .hint_text("Context"),
                        );
                        if ui
                            .add_enabled(self.busy.is_none(), egui::Button::new("Load"))
                            .clicked()
                        {
                            let context = size.clone();
                            self.load_models(vec![(model.name.clone(), context)]);
                        }
                    }
                });
            }
        });
        ui.weak("Imports selected GGUF files only; model files are stored by Ollama locally.");
    }

    fn search_results(&mut self, ui: &mut egui::Ui) {
        let mut inspect = None;
        egui::ScrollArea::vertical()
            .id_salt("hf_repository_results")
            .max_height(220.0)
            .show(ui, |ui| {
                ui.strong("Hugging Face repositories");
                if self.models.is_empty() {
                    ui.weak("Search for repositories tagged with GGUF.");
                }
                for model in &self.models {
                    let selected = self.selected_model.as_deref() == Some(&model.id);
                    if ui
                        .add_enabled_ui(self.busy.is_none(), |ui| {
                            ui.selectable_label(selected, egui::RichText::new(&model.id).strong())
                        })
                        .inner
                        .clicked()
                    {
                        inspect = Some(model.id.clone());
                    }
                    ui.horizontal(|ui| {
                        ui.add_space(12.0);
                        ui.weak(format!("{} downloads", model.downloads));
                        if model.tags.iter().any(|tag| tag == "text-generation") {
                            ui.weak("text generation");
                        }
                    });
                    ui.separator();
                }
            });
        if let Some(id) = inspect {
            self.load_repository(id);
        }
    }

    fn selected_repository_files(&mut self, ui: &mut egui::Ui) {
        ui.strong("Files in selected repository");
        let files = self
            .repository
            .as_ref()
            .map(|repo| {
                repo.siblings
                    .iter()
                    .filter(|file| file.rfilename.to_ascii_lowercase().ends_with(".gguf"))
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if let Some(repo) = &self.repository {
            ui.label(&repo.id);
            if !repo.sha.is_empty() {
                ui.weak(format!("Pinned revision {}", short_revision(&repo.sha)));
            }
            if files.is_empty() {
                ui.weak("No GGUF files found in this repository.");
            }
        } else {
            ui.weak("Select a repository above to load its files.");
        }
        ui.weak("Select one GGUF file:");
        for file in &files {
            let label = match file.size {
                Some(size) => format!("{} · {}", file.rfilename, format_bytes(size)),
                None => file.rfilename.clone(),
            };
            ui.add_enabled_ui(self.busy.is_none(), |ui| {
                ui.selectable_value(&mut self.selected_file, Some(file.rfilename.clone()), label);
            });
        }
        if files.len() > 1 && self.selected_file.is_none() {
            ui.weak("Select a GGUF file above to enable import.");
        }
        let can_import = self.busy.is_none()
            && self.repository.is_some()
            && self
                .selected_file
                .as_ref()
                .is_some_and(|selected| files.iter().any(|file| &file.rfilename == selected));
        if ui
            .add_enabled(
                can_import,
                egui::Button::new("Download and import into Ollama"),
            )
            .clicked()
        {
            self.import_selected();
        }
        if let Some(repo) = &self.repository {
            if let Some(file) = &self.selected_file {
                if files.iter().any(|candidate| &candidate.rfilename == file) {
                    let name = ollama_name(&repo.id, &repo.sha, file);
                    ui.add_space(8.0);
                    ui.label("Ollama model name");
                    ui.monospace(name);
                }
            }
        }
    }

    fn search(&mut self) {
        let query = self.query.trim().to_owned();
        let token = self.hub_token.trim().to_owned();
        self.start(
            "Searching Hugging Face…",
            Operation::Read,
            move |tx, _| {
                let result = search_hugging_face(&query, &token);
                let _ = tx.send(Update::Search(result));
            },
        );
    }

    fn load_repository(&mut self, id: String) {
        if self.updates.is_some() {
            return;
        }
        self.selected_model = Some(id.clone());
        self.repository = None;
        self.selected_file = None;
        let token = self.hub_token.trim().to_owned();
        self.start(
            "Loading repository files…",
            Operation::Read,
            move |tx, _| {
                let result = repository_details(&id, &token);
                let _ = tx.send(Update::Repository(result));
            },
        );
    }

    fn refresh_installed(&mut self) {
        if self.updates.is_some() {
            return;
        }
        let server = match validated_endpoint(&self.server_endpoint) {
            Ok(server) => server,
            Err(error) => {
                self.clear_discovery();
                self.message = Some(error);
                return;
            }
        };
        let provider = self.provider;
        self.detected = None;
        self.discovered_endpoint = None;
        self.installed.clear();
        self.running.clear();
        self.running_known = false;
        let token = std::env::var("CAMEL_LM_TOKEN")
            .ok()
            .or_else(|| std::env::var("LM_API_TOKEN").ok())
            .filter(|token| !token.trim().is_empty());
        self.start(
            "Discovering server models…",
            Operation::Read,
            move |tx, flag| {
                let result = discover_models(&server, provider, token.as_deref(), &flag);
                let _ = tx.send(Update::Installed(result));
            },
        );
    }

    fn load_selected(&mut self) {
        let models = self
            .selected_for_loading
            .iter()
            .map(|name| {
                (
                    name.clone(),
                    self.context_sizes
                        .get(name)
                        .cloned()
                        .unwrap_or_else(|| "4096".into()),
                )
            })
            .collect();
        self.load_models(models);
    }

    fn load_models(&mut self, models: Vec<(String, String)>) {
        if models.is_empty() || self.detected != Some(Provider::Ollama) {
            return;
        }
        let endpoint = endpoint(&self.server_endpoint);
        self.start(
            "Loading models into memory…",
            Operation::Mutation,
            move |tx, flag| {
                let total = models.len();
                for (index, (name, context)) in models.iter().enumerate() {
                    if let Err(error) = cancelled(&flag) {
                        let _ = tx.send(Update::ModelAction(Err(error)));
                        return;
                    }
                    let _ = tx.send(Update::Progress(format!(
                        "Loading model {} of {total}: {name}",
                        index + 1
                    )));
                    if let Err(error) = load_ollama_model(&endpoint, name, context) {
                        let _ = tx.send(Update::ModelAction(Err(error)));
                        return;
                    }
                }
                let names = models
                    .iter()
                    .map(|(name, _)| name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                let _ = tx.send(Update::ModelAction(Ok(format!(
                "Loaded {total} model(s): {names}. Ollama may unload models if memory is tight."
            ))));
            },
        );
    }

    fn unload_model(&mut self, name: String) {
        if self.detected != Some(Provider::Ollama) {
            return;
        }
        let endpoint = endpoint(&self.server_endpoint);
        self.start(
            "Unloading model…",
            Operation::Mutation,
            move |tx, flag| {
                let result = cancelled(&flag)
                    .and_then(|()| unload_ollama_model(&endpoint, &name))
                    .map(|()| format!("Unloaded {name}."));
                let _ = tx.send(Update::ModelAction(result));
            },
        );
    }

    fn import_selected(&mut self) {
        if self.detected != Some(Provider::Ollama) {
            return;
        }
        let Some(repo) = self.repository.clone() else {
            return;
        };
        let Some(file) = self.selected_file.clone() else {
            return;
        };
        if !repo.siblings.iter().any(|item| item.rfilename == file) {
            return;
        }
        let ollama = endpoint(&self.server_endpoint);
        let token = self.hub_token.trim().to_owned();
        self.start(
            "Preparing Hugging Face download…",
            Operation::Mutation,
            move |tx, flag| {
                let result = import_gguf(&repo, &file, &ollama, &token, &tx, &flag);
                let _ = tx.send(Update::Imported(result));
            },
        );
    }

    fn start(
        &mut self,
        label: &str,
        kind: Operation,
        operation: impl FnOnce(Sender<Update>, Arc<AtomicBool>) + Send + 'static,
    ) {
        if self.updates.is_some() {
            return;
        }
        if kind == Operation::Read && self.abandoned_reads.len() >= MAX_ABANDONED_READS {
            self.message =
                Some("Previous cancelled checks are still winding down. Try again shortly.".into());
            return;
        }
        let (tx, rx) = mpsc::channel();
        let flag = Arc::new(AtomicBool::new(false));
        self.updates = Some(rx);
        self.cancel_flag = Some(flag.clone());
        self.operation = Some(kind);
        self.stopping = false;
        self.busy = Some(label.into());
        self.message = None;
        if let Err(error) = thread::Builder::new()
            .name("studio-model-manager".into())
            .spawn(move || operation(tx, flag))
        {
            self.clear_operation();
            self.message = Some(format!("Could not start model operation: {error}"));
        }
    }

    fn clear_operation(&mut self) {
        self.updates = None;
        self.cancel_flag = None;
        self.operation = None;
        self.stopping = false;
        self.busy = None;
    }

    fn cancel_operation(&mut self) {
        if let Some(flag) = &self.cancel_flag {
            flag.store(true, Ordering::Relaxed);
        }
        match self.operation {
            Some(Operation::Read) => {
                if let Some(rx) = self.updates.take() {
                    self.abandoned_reads.push(rx);
                }
                self.clear_operation();
                self.pending_refresh_message = None;
                self.message = Some("Check cancelled. Any late response will be ignored.".into());
            }
            Some(Operation::Mutation) => {
                self.stopping = true;
                self.busy = Some("Stopping after current transfer or server request…".into());
                self.message = Some(
                    "Already submitted server operations may still finish. Model status will be refreshed.".into(),
                );
            }
            None => {}
        }
    }

    fn receive_updates(&mut self) {
        self.abandoned_reads.retain(|rx| loop {
            match rx.try_recv() {
                Ok(_) => {}
                Err(mpsc::TryRecvError::Empty) => return true,
                Err(mpsc::TryRecvError::Disconnected) => return false,
            }
        });
        if self.updates.is_none() {
            return;
        }
        let mut finished = false;
        let mut refresh = false;
        loop {
            let update = match self.updates.as_ref().unwrap().try_recv() {
                Ok(update) => update,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    let message = "Model operation stopped unexpectedly.";
                    if self.operation == Some(Operation::Mutation) {
                        self.pending_refresh_message = Some(message.into());
                        refresh = true;
                    } else {
                        self.message = Some(message.into());
                    }
                    finished = true;
                    break;
                }
            };
            match update {
                Update::Progress(message) => {
                    if !self.stopping {
                        self.busy = Some(message);
                    }
                }
                Update::Search(Ok(models)) => {
                    self.models = models;
                    self.message = Some(format!("Found {} GGUF repositories.", self.models.len()));
                    finished = true;
                }
                Update::Search(Err(error)) => {
                    self.message = Some(format!("Hugging Face search failed: {error}"));
                    finished = true;
                }
                Update::Repository(Ok(repo)) => {
                    let only_gguf_file = repo
                        .siblings
                        .iter()
                        .filter(|file| file.rfilename.to_ascii_lowercase().ends_with(".gguf"))
                        .map(|file| file.rfilename.clone())
                        .collect::<Vec<_>>();
                    self.selected_file = if only_gguf_file.len() == 1 {
                        only_gguf_file.into_iter().next()
                    } else {
                        None
                    };
                    self.repository = Some(repo);
                    self.message = Some("Repository metadata loaded.".into());
                    finished = true;
                }
                Update::Repository(Err(error)) => {
                    self.message = Some(format!("Could not inspect repository: {error}"));
                    finished = true;
                }
                Update::Installed(Ok(models)) => {
                    self.detected = Some(models.provider);
                    self.discovered_endpoint = Some(models.endpoint);
                    self.installed = models.installed;
                    self.running_known = models.running.is_some();
                    self.running = models.running.unwrap_or_default();
                    self.selected_for_loading
                        .retain(|name| self.installed.iter().any(|model| &model.name == name));
                    let status = format!(
                        "Connected via {}. {} model(s) advertised.",
                        models.provider.label(),
                        self.installed.len()
                    );
                    let status = match models.status_note {
                        Some(note) => format!("{status} {note}"),
                        None => status,
                    };
                    self.message = Some(match self.pending_refresh_message.take() {
                        Some(action) => format!("{action} {status}"),
                        None => status,
                    });
                    finished = true;
                }
                Update::Installed(Err(error)) => {
                    self.detected = None;
                    self.discovered_endpoint = None;
                    self.installed.clear();
                    self.running.clear();
                    self.running_known = false;
                    self.message = Some(match self.pending_refresh_message.take() {
                        Some(action) => {
                            format!("{action} Current model status could not be refreshed: {error}")
                        }
                        None => format!("Model discovery failed: {error}"),
                    });
                    finished = true;
                }
                Update::Imported(Ok(name)) => {
                    self.pending_refresh_message = Some(format!(
                        "Imported as {name}. Use that model name in a Camel agent."
                    ));
                    finished = true;
                    refresh = true;
                }
                Update::Imported(Err(error)) => {
                    self.pending_refresh_message =
                        Some(format!("Model import stopped or failed: {error}"));
                    finished = true;
                    refresh = true;
                }
                Update::ModelAction(Ok(message)) => {
                    self.pending_refresh_message = Some(message);
                    finished = true;
                    refresh = true;
                }
                Update::ModelAction(Err(error)) => {
                    self.pending_refresh_message =
                        Some(format!("Ollama model operation failed: {error}"));
                    finished = true;
                    refresh = true;
                }
            }
            if finished {
                break;
            }
        }
        if finished {
            self.clear_operation();
        }
        if refresh {
            self.refresh_installed();
        }
    }

    pub fn take_endpoint_for_runs(&mut self) -> Option<String> {
        self.use_endpoint_for_runs.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repository_success_is_not_replaced_by_channel_disconnect() {
        let (tx, rx) = mpsc::channel();
        tx.send(Update::Repository(Ok(HubRepository {
            id: "owner/repo".into(),
            sha: "0123456789abcdef".into(),
            siblings: vec![HubFile {
                rfilename: "model.gguf".into(),
                size: Some(1),
            }],
        })))
        .unwrap();
        drop(tx);

        let mut manager = ModelManager {
            updates: Some(rx),
            busy: Some("Loading repository files…".into()),
            ..Default::default()
        };

        manager.receive_updates();

        assert_eq!(
            manager.message.as_deref(),
            Some("Repository metadata loaded.")
        );
        assert_eq!(manager.selected_file.as_deref(), Some("model.gguf"));
        assert!(manager.repository.is_some());
        assert!(manager.busy.is_none());
        assert!(manager.updates.is_none());
    }

    #[test]
    fn compatible_endpoints_are_normalized_and_validated() {
        assert_eq!(
            validated_endpoint(" http://localhost:1234/v1/ ").unwrap(),
            DEFAULT_LM_STUDIO
        );
        assert_eq!(
            validated_endpoint("http://localhost:11434/api").unwrap(),
            DEFAULT_OLLAMA
        );
        assert!(validated_endpoint("http://user:password@localhost:1234").is_err());
        assert!(validated_endpoint("http://localhost:1234?token=secret").is_err());
        assert!(validated_endpoint("file:///tmp/model").is_err());
        assert!(validated_endpoint("").is_err());
    }

    fn mock_server(
        responses: Vec<(&'static str, &'static str, &'static str)>,
    ) -> (String, thread::JoinHandle<()>) {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;
        use std::time::Instant;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let worker = thread::spawn(move || {
            for (path, status, body) in responses {
                let deadline = Instant::now() + Duration::from_secs(12);
                let mut socket = loop {
                    match listener.accept() {
                        Ok((socket, _)) => break socket,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            assert!(Instant::now() < deadline, "missing request for {path}");
                            thread::sleep(Duration::from_millis(10));
                        }
                        Err(error) => panic!("accept failed: {error}"),
                    }
                };
                socket
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                socket
                    .set_write_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut reader = BufReader::new(&mut socket);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert_eq!(line.trim_end(), format!("GET {path} HTTP/1.1"));
                loop {
                    line.clear();
                    let n = reader.read_line(&mut line).unwrap();
                    if n == 0 || line == "\r\n" {
                        break;
                    }
                }
                write!(
                    socket,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        (address, worker)
    }

    #[test]
    fn lm_studio_discovers_ids_without_ollama_requests() {
        let (address, server) = mock_server(vec![(
            "/v1/models",
            "200 OK",
            r#"{"data":[{"id":"local/model"},{"id":"local/model"},{"id":"another"}]}"#,
        )]);
        let models =
            discover_models(&address, Provider::LmStudio, None, &AtomicBool::new(false)).unwrap();
        server.join().unwrap();
        assert_eq!(models.provider, Provider::LmStudio);
        assert!(models.running.is_none());
        assert_eq!(
            models
                .installed
                .iter()
                .map(|model| model.name.as_str())
                .collect::<Vec<_>>(),
            vec!["another", "local/model"]
        );
    }

    #[test]
    fn auto_detection_falls_back_to_native_ollama() {
        let (address, server) = mock_server(vec![
            ("/v1/models", "404 Not Found", "{}"),
            (
                "/api/tags",
                "200 OK",
                r#"{"models":[{"name":"local:latest","size":12}]}"#,
            ),
            (
                "/api/ps",
                "200 OK",
                r#"{"models":[{"name":"local:latest"}]}"#,
            ),
        ]);
        let models =
            discover_models(&address, Provider::Auto, None, &AtomicBool::new(false)).unwrap();
        server.join().unwrap();
        assert_eq!(models.provider, Provider::Ollama);
        assert_eq!(models.installed[0].name, "local:latest");
        assert!(models.running.unwrap().contains("local:latest"));
    }

    #[test]
    fn installed_models_survive_unavailable_load_status() {
        let (address, server) = mock_server(vec![
            (
                "/api/tags",
                "200 OK",
                r#"{"models":[{"name":"local:latest"}]}"#,
            ),
            ("/api/ps", "503 Service Unavailable", "{}"),
        ]);
        let models =
            discover_models(&address, Provider::Ollama, None, &AtomicBool::new(false)).unwrap();
        server.join().unwrap();
        assert_eq!(models.installed.len(), 1);
        assert!(models.running.is_none());
        assert!(models.status_note.is_some());
    }

    #[test]
    fn auto_detection_accepts_compatible_server_without_native_probes() {
        let (address, server) = mock_server(vec![("/v1/models", "200 OK", r#"{"data":[]}"#)]);
        let models =
            discover_models(&address, Provider::Auto, None, &AtomicBool::new(false)).unwrap();
        server.join().unwrap();
        assert_eq!(models.provider, Provider::Compatible);
        assert!(models.installed.is_empty());
    }

    #[test]
    fn unavailable_server_and_cancelled_discovery_return_errors() {
        let (address, server) = mock_server(vec![("/v1/models", "503 Service Unavailable", "{}")]);
        let error = discover_models(&address, Provider::LmStudio, None, &AtomicBool::new(false))
            .err()
            .unwrap();
        server.join().unwrap();
        assert!(error.contains("503"));
        assert!(discover_models(&address, Provider::Auto, None, &AtomicBool::new(true)).is_err());
    }

    #[test]
    fn malformed_provider_responses_do_not_count_as_connected() {
        let (address, server) =
            mock_server(vec![("/v1/models", "200 OK", r#"{"error":"wrong API"}"#)]);
        assert!(discover_models(
            &address,
            Provider::Compatible,
            None,
            &AtomicBool::new(false)
        )
        .is_err());
        server.join().unwrap();
    }

    #[test]
    fn cancelled_read_ignores_late_results_and_model_lists_are_endpoint_scoped() {
        let (tx, rx) = mpsc::channel();
        let flag = Arc::new(AtomicBool::new(false));
        let mut manager = ModelManager {
            server_endpoint: DEFAULT_LM_STUDIO.into(),
            updates: Some(rx),
            operation: Some(Operation::Read),
            cancel_flag: Some(flag.clone()),
            busy: Some("Discovering".into()),
            ..Default::default()
        };
        manager.cancel_operation();
        assert!(flag.load(Ordering::Relaxed));
        assert!(manager.busy.is_none());
        tx.send(Update::Installed(Ok(LocalModels {
            provider: Provider::LmStudio,
            endpoint: DEFAULT_LM_STUDIO.into(),
            installed: vec![OllamaModel {
                name: "late".into(),
                size: 0,
            }],
            running: None,
            status_note: None,
        })))
        .unwrap();
        drop(tx);
        manager.receive_updates();
        assert!(manager.installed.is_empty());
        assert!(manager.abandoned_reads.is_empty());
        let (tx, rx) = mpsc::channel();
        manager.updates = Some(rx);
        tx.send(Update::Installed(Ok(LocalModels {
            provider: Provider::LmStudio,
            endpoint: DEFAULT_LM_STUDIO.into(),
            installed: vec![OllamaModel {
                name: "current".into(),
                size: 0,
            }],
            running: None,
            status_note: None,
        })))
        .unwrap();
        manager.receive_updates();
        assert_eq!(
            manager.available_model_names(DEFAULT_LM_STUDIO),
            vec!["current"]
        );
        assert!(manager.available_model_names(DEFAULT_OLLAMA).is_empty());
        manager.clear_discovery();
        assert!(manager.available_model_names(DEFAULT_LM_STUDIO).is_empty());
    }

    #[test]
    fn mutation_stop_is_cooperative_and_does_not_release_operation() {
        let (_tx, rx) = mpsc::channel();
        let flag = Arc::new(AtomicBool::new(false));
        let mut manager = ModelManager {
            updates: Some(rx),
            operation: Some(Operation::Mutation),
            cancel_flag: Some(flag.clone()),
            busy: Some("Loading".into()),
            ..Default::default()
        };
        manager.cancel_operation();
        assert!(flag.load(Ordering::Relaxed));
        assert!(manager.stopping);
        assert!(manager.updates.is_some());
        assert!(cancelled(&flag).is_err());
    }

    #[test]
    fn repository_url_has_no_empty_path_segment() {
        let url = repository_url("LiquidAI/LFM2.5-1.2B-Instruct-GGUF").unwrap();

        assert_eq!(
            url.as_str(),
            "https://huggingface.co/api/models/LiquidAI/LFM2.5-1.2B-Instruct-GGUF?blobs=true"
        );
    }
}

fn search_hugging_face(query: &str, token: &str) -> Result<Vec<HubModel>, String> {
    let client = metadata_client()?;
    let mut request = client.get(format!("{HF_API}/models")).query(&[
        ("search", query),
        ("limit", "50"),
        ("sort", "downloads"),
        ("direction", "-1"),
        ("filter", "gguf"),
    ]);
    request = with_hf_auth(request, token);
    let models: Vec<HubModel> = request
        .send()
        .map_err(|error| error.to_string())?
        .error_for_status()
        .map_err(|error| error.to_string())?
        .json()
        .map_err(|error| error.to_string())?;
    Ok(models
        .into_iter()
        .filter(|model| {
            model
                .tags
                .iter()
                .any(|tag| tag.eq_ignore_ascii_case("gguf"))
        })
        .collect())
}

fn repository_details(id: &str, token: &str) -> Result<HubRepository, String> {
    let client = metadata_client()?;
    let url = repository_url(id)?;
    with_hf_auth(client.get(url), token)
        .send()
        .map_err(|error| error.to_string())?
        .error_for_status()
        .map_err(|error| error.to_string())?
        .json()
        .map_err(|error| error.to_string())
}

fn repository_url(id: &str) -> Result<reqwest::Url, String> {
    if !valid_repository_id(id) {
        return Err("Hugging Face returned an invalid repository id".into());
    }
    let mut url =
        reqwest::Url::parse(&format!("{HF_API}/models")).map_err(|error| error.to_string())?;
    {
        let mut segments = url
            .path_segments_mut()
            .map_err(|_| "Could not construct Hugging Face model URL")?;
        for segment in id.split('/') {
            segments.push(segment);
        }
    }
    url.query_pairs_mut().append_pair("blobs", "true");
    Ok(url)
}

#[derive(Deserialize)]
struct OllamaTags {
    models: Vec<OllamaModel>,
}

#[derive(Deserialize)]
struct CompatibleModels {
    data: Vec<CompatibleModel>,
}

#[derive(Deserialize)]
struct CompatibleModel {
    id: String,
}

fn read_model_list<T: serde::de::DeserializeOwned>(
    request: reqwest::blocking::RequestBuilder,
) -> Result<T, String> {
    let response = request
        .send()
        .map_err(|error| error.to_string())?
        .error_for_status()
        .map_err(|error| error.to_string())?;
    let mut bytes = Vec::new();
    response
        .take(MAX_MODEL_LIST_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > MAX_MODEL_LIST_BYTES {
        return Err("Model list exceeds the 2 MiB response limit".into());
    }
    serde_json::from_slice(&bytes).map_err(|error| format!("Invalid model-list response: {error}"))
}

fn list_ollama_models(server: &str, flag: &AtomicBool) -> Result<LocalModels, String> {
    cancelled(flag)?;
    let client = discovery_client()?;
    let installed = read_model_list::<OllamaTags>(client.get(format!("{server}/api/tags")))?.models;
    cancelled(flag)?;
    let running = read_model_list::<OllamaTags>(client.get(format!("{server}/api/ps")));
    let (running, status_note) = match running {
        Ok(response) => (
            Some(
                response
                    .models
                    .into_iter()
                    .map(|model| model.name)
                    .collect(),
            ),
            None,
        ),
        Err(error) => (
            None,
            Some(format!("Loaded-model status unavailable: {error}")),
        ),
    };
    cancelled(flag)?;
    Ok(LocalModels {
        provider: Provider::Ollama,
        endpoint: server.to_owned(),
        installed,
        running,
        status_note,
    })
}

fn list_compatible_models(
    server: &str,
    provider: Provider,
    token: Option<&str>,
    flag: &AtomicBool,
) -> Result<LocalModels, String> {
    cancelled(flag)?;
    let client = discovery_client()?;
    let mut request = client.get(format!("{server}/v1/models"));
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    let response = read_model_list::<CompatibleModels>(request)?;
    cancelled(flag)?;
    let names: BTreeSet<_> = response
        .data
        .into_iter()
        .map(|model| model.id)
        .filter(|id| !id.trim().is_empty())
        .collect();
    Ok(LocalModels {
        provider,
        endpoint: server.to_owned(),
        installed: names
            .into_iter()
            .map(|name| OllamaModel { name, size: 0 })
            .collect(),
        running: None,
        status_note: None,
    })
}

fn discover_models(
    server: &str,
    provider: Provider,
    token: Option<&str>,
    flag: &AtomicBool,
) -> Result<LocalModels, String> {
    match provider {
        Provider::Ollama => list_ollama_models(server, flag),
        Provider::LmStudio | Provider::Compatible => {
            list_compatible_models(server, provider, token, flag)
        }
        Provider::Auto => {
            // Prefer native Ollama discovery for its conventional port. Other
            // servers use the compatible API first; a port does not prove vendor identity.
            let native_first = reqwest::Url::parse(server)
                .ok()
                .is_some_and(|url| url.port() == Some(11434));
            if native_first {
                match list_ollama_models(server, flag) {
                    Ok(models) => Ok(models),
                    Err(native) => {
                        cancelled(flag)?;
                        list_compatible_models(server, Provider::Compatible, token, flag).map_err(
                            |compatible| format!("Ollama: {native}; compatible API: {compatible}"),
                        )
                    }
                }
            } else {
                match list_compatible_models(server, Provider::Compatible, token, flag) {
                    Ok(models) => Ok(models),
                    Err(compatible) => {
                        cancelled(flag)?;
                        list_ollama_models(server, flag).map_err(|native| {
                            format!("Compatible API: {compatible}; Ollama: {native}")
                        })
                    }
                }
            }
        }
    }
}

fn load_ollama_model(endpoint: &str, name: &str, context: &str) -> Result<(), String> {
    let context = context
        .parse::<u64>()
        .map_err(|_| "Context size must be a whole number of tokens".to_string())?;
    if !(512..=262_144).contains(&context) {
        return Err("Context size must be 512..262144 tokens".into());
    }
    let response = model_action_client()?
        .post(format!("{endpoint}/api/generate"))
        .json(&serde_json::json!({
            "model": name,
            "prompt": "",
            "stream": false,
            "keep_alive": "24h",
            "options": { "num_ctx": context }
        }))
        .send()
        .map_err(|error| error.to_string())?
        .error_for_status()
        .map_err(|error| error.to_string())?;
    let body: serde_json::Value = response.json().map_err(|error| error.to_string())?;
    if let Some(error) = body.get("error").and_then(serde_json::Value::as_str) {
        return Err(error.into());
    }
    Ok(())
}

fn unload_ollama_model(endpoint: &str, name: &str) -> Result<(), String> {
    let response = model_action_client()?
        .post(format!("{endpoint}/api/generate"))
        .json(&serde_json::json!({
            "model": name,
            "prompt": "",
            "stream": false,
            "keep_alive": 0
        }))
        .send()
        .map_err(|error| error.to_string())?
        .error_for_status()
        .map_err(|error| error.to_string())?;
    let body: serde_json::Value = response.json().map_err(|error| error.to_string())?;
    if let Some(error) = body.get("error").and_then(serde_json::Value::as_str) {
        return Err(error.into());
    }
    Ok(())
}

fn import_gguf(
    repo: &HubRepository,
    file_path: &str,
    ollama: &str,
    token: &str,
    updates: &Sender<Update>,
    flag: &AtomicBool,
) -> Result<String, String> {
    cancelled(flag)?;
    if repo.sha.is_empty() {
        return Err("Hugging Face did not return a pinned repository revision".into());
    }
    if !valid_repository_id(&repo.id) {
        return Err("Invalid Hugging Face repository id".into());
    }
    if file_path.is_empty()
        || file_path
            .split('/')
            .any(|part| part == ".." || part.is_empty())
    {
        return Err("Invalid model file path".into());
    }
    let file_meta = repo
        .siblings
        .iter()
        .find(|candidate| candidate.rfilename == file_path)
        .ok_or("The selected file is no longer in the repository")?;
    if file_meta
        .size
        .is_some_and(|size| size > 100 * 1024 * 1024 * 1024)
    {
        return Err("Selected GGUF exceeds the 100 GiB import limit".into());
    }

    let client = http_client()?;
    let mut url = reqwest::Url::parse("https://huggingface.co/").map_err(|e| e.to_string())?;
    {
        let mut segments = url
            .path_segments_mut()
            .map_err(|_| "Could not construct Hugging Face download URL")?;
        for segment in repo.id.split('/') {
            segments.push(segment);
        }
        segments.push("resolve").push(&repo.sha);
        for segment in file_path.split('/') {
            segments.push(segment);
        }
    }
    url.query_pairs_mut().append_pair("download", "true");
    let response = with_hf_auth(client.get(url), token)
        .send()
        .map_err(|error| error.to_string())?
        .error_for_status()
        .map_err(|error| error.to_string())?;
    let total = response.content_length().or(file_meta.size);
    let mut temp = tempfile::NamedTempFile::new().map_err(|error| error.to_string())?;
    let mut response = response;
    let mut hash = Sha256::new();
    let mut written = 0u64;
    let mut buffer = vec![0u8; 4 * 1024 * 1024];
    loop {
        cancelled(flag)?;
        let read = response
            .read(&mut buffer)
            .map_err(|error| format!("Hugging Face download failed: {error}"))?;
        if read == 0 {
            break;
        }
        if written.saturating_add(read as u64) > 100 * 1024 * 1024 * 1024 {
            return Err("Downloaded GGUF exceeds the 100 GiB import limit".into());
        }
        temp.write_all(&buffer[..read])
            .map_err(|error| error.to_string())?;
        hash.update(&buffer[..read]);
        written += read as u64;
        let progress = match total {
            Some(total) if total > 0 => format!(
                "Downloading {}: {} / {}",
                file_path,
                format_bytes(written),
                format_bytes(total)
            ),
            _ => format!("Downloading {}: {}", file_path, format_bytes(written)),
        };
        let _ = updates.send(Update::Progress(progress));
    }
    if written == 0 {
        return Err("Hugging Face returned an empty model file".into());
    }
    if total.is_some_and(|expected| expected != written) {
        return Err(format!(
            "Download size mismatch: expected {}, received {}",
            format_bytes(total.unwrap_or_default()),
            format_bytes(written)
        ));
    }

    cancelled(flag)?;
    let digest = format!("sha256:{:x}", hash.finalize());
    let blob_url = format!("{ollama}/api/blobs/{digest}");
    let mut blob = temp.reopen().map_err(|error| error.to_string())?;
    blob.seek(SeekFrom::Start(0))
        .map_err(|error| error.to_string())?;
    let _ = updates.send(Update::Progress("Sending model file to Ollama…".into()));
    client
        .post(blob_url)
        .header(reqwest::header::CONTENT_LENGTH, written)
        .body(reqwest::blocking::Body::new(blob))
        .send()
        .map_err(|error| format!("Could not send model to Ollama: {error}"))?
        .error_for_status()
        .map_err(|error| format!("Ollama rejected model file: {error}"))?;

    cancelled(flag)?;
    let name = ollama_name(&repo.id, &repo.sha, file_path);
    let mut files = BTreeMap::new();
    files.insert(file_path.to_owned(), digest);
    let _ = updates.send(Update::Progress("Registering model in Ollama…".into()));
    let mut create = client
        .post(format!("{ollama}/api/create"))
        .json(&serde_json::json!({ "model": name, "files": files, "stream": false }))
        .send()
        .map_err(|error| format!("Could not create Ollama model: {error}"))?
        .error_for_status()
        .map_err(|error| format!("Ollama could not create model: {error}"))?;
    let mut create_output = String::new();
    create
        .read_to_string(&mut create_output)
        .map_err(|error| error.to_string())?;
    if create_output.contains("\"error\"") {
        return Err(format!("Ollama model creation failed: {create_output}"));
    }
    Ok(name)
}

fn ollama_name(repo: &str, revision: &str, file: &str) -> String {
    let source = format!("{repo}-{file}").to_ascii_lowercase();
    let stem = source
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|part| !part.is_empty())
        .take(5)
        .collect::<Vec<_>>()
        .join("-");
    let mut digest = Sha256::new();
    digest.update(repo.as_bytes());
    digest.update([0]);
    digest.update(revision.as_bytes());
    digest.update([0]);
    digest.update(file.as_bytes());
    let digest = format!("{:x}", digest.finalize());
    let stem: String = stem.chars().take(48).collect();
    format!("hf-{stem}-{}", &digest[..8])
}

fn short_revision(revision: &str) -> &str {
    revision.get(..revision.len().min(12)).unwrap_or(revision)
}

fn valid_repository_id(id: &str) -> bool {
    let mut segments = id.split('/');
    let safe_segment = |segment: &str| {
        !segment.is_empty()
            && segment
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
    };
    segments.next().is_some_and(safe_segment)
        && segments.next().is_some_and(safe_segment)
        && segments.next().is_none()
}

fn endpoint(value: &str) -> String {
    let trimmed = value.trim().trim_end_matches('/');
    trimmed
        .strip_suffix("/api")
        .or_else(|| trimmed.strip_suffix("/v1"))
        .unwrap_or(trimmed)
        .to_owned()
}

fn validated_endpoint(value: &str) -> Result<String, String> {
    let normalized = endpoint(value);
    let url = reqwest::Url::parse(&normalized)
        .map_err(|_| "Enter a valid HTTP or HTTPS model server address.".to_string())?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(
            "Use an HTTP(S) server address without embedded credentials, query, or fragment."
                .into(),
        );
    }
    Ok(normalized)
}

fn discovery_client() -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .user_agent(concat!("Camel-Studio/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(DISCOVERY_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|error| error.to_string())
}

fn metadata_client() -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .user_agent(concat!("Camel-Studio/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|error| error.to_string())
}

fn model_action_client() -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .user_agent(concat!("Camel-Studio/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(Duration::from_secs(180))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|error| error.to_string())
}

fn http_client() -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .user_agent(concat!("Camel-Studio/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(Duration::from_secs(60 * 60))
        .build()
        .map_err(|error| error.to_string())
}

fn with_hf_auth(
    request: reqwest::blocking::RequestBuilder,
    token: &str,
) -> reqwest::blocking::RequestBuilder {
    if token.is_empty() {
        request
    } else {
        request.bearer_auth(token)
    }
}

fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}
