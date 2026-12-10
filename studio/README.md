# Camel Studio — v.0.3.1 candidate

A native Rust code editor and workflow runner for Camel agent orchestration. Edit Camel scripts directly, validate them, configure workflow inputs, and inspect execution results. Shipped examples and standard-library sources are kept out of the default project browser. Built with [eframe/egui](https://docs.rs/eframe/0.33.3/eframe/) and native [rfd file dialogs](https://docs.rs/rfd/0.15.4/rfd/). No browser, webview, JavaScript, or Python runtime is required.

## Launch

From the canonical `Camel-Language` repository, with current stable Rust:

```powershell
cargo run --release --manifest-path .\studio\Cargo.toml --locked
# Open a particular script:
cargo run --release --manifest-path .\studio\Cargo.toml --locked -- .\Camel\examples\audio_note_summarizer.camel
```

On this workstation the installed MSVC linker is damaged. Select LLVM before building:

```powershell
$env:RUSTFLAGS = "-C linker=lld-link"
```

After building, launch `studio\target\release\camel-studio.exe` directly. In a distribution ZIP, launch `bin\camel-studio.exe`; neither Cargo nor a separate Camel executable is needed to run Studio. Keep the extracted folder structure for its examples and documentation.

When the CLI and Studio are installed together, run `camel --gui` to open Studio. To select another Studio build, set `CAMEL_STUDIO_PATH` to its executable before running the command.

## Editor and project

- **Editor:** the central pane edits Camel source, with tabs, find, outline, and diagnostics. Python `.py` files can also be opened and viewed or edited as plain text; Camel does not validate or run them. New launches open a fresh starter document; pass a script path or project folder on the command line to open it.
- **Project:** use **Folder…** or **File → Open project folder…** to select a project directory. The left browser recursively finds `.camel` and `.py` files and organizes them under expandable relative folders. **Open…** can still choose any UTF-8 text file. Python files are displayed as plain text and are not validated or run. Common build caches, virtual environments, Git directories, and symlinks are excluded.
- **Setup:** select a workflow and edit its inputs directly, above the run budgets. Literal defaults are visible immediately; integers have −/+ controls and exact whole-number text entry, booleans have True/False choices, and strings, numbers, and JSON values have editable fields. Editing creates a per-workflow override; **Reset** restores the source default. Untouched defaults are evaluated by Camel at run time, not the editor. Computed defaults are shown as source descriptions, and overriding a later input may require entering an earlier computed input explicitly. Required inputs never silently acquire defaults. Agents, models, integrations, data types, and safety rules appear in the inspector.
- **Runs:** live workflow, agent, model-request, tool, and microphone events with status and elapsed time. Console contains workflow logs and worker status; Result contains the returned JSON; Problems groups syntax, analysis, type, lint, and runtime diagnostics with source navigation.
- **Checkpoint and replay:** the per-run approval dialog accepts a checkpoint file, optional resume mode, persisted cassette record/replay, and an evaluation report destination. Replays are bound to the analyzed source and skip captured effects; checkpoint state and cassette files remain local run artifacts.
- **Library Manager:** open **Tools → Manage Libraries…** to search the catalog, inspect versions, and install, update, or remove libraries. Catalog refresh and package downloads run in the background. Packages install under `CAMEL_HOME/libraries`; the default is `%LOCALAPPDATA%/Camel/libraries` on Windows and `~/.camel/libraries` elsewhere.
- **Model Manager:** click **Models**, **Tools → Manage Models…**, or **Discover models…** in Workflow setup. Choose Auto-detect, LM Studio, Ollama, or an OpenAI-compatible server. The manager starts from the current workflow server address; LM Studio and compatible servers use `/v1/models`, Ollama uses `/api/tags` and `/api/ps`. Discovery uses a 3-second connection timeout and an 8-second request timeout; Auto may probe both APIs. The compatible API can use the same `CAMEL_LM_TOKEN` or `LM_API_TOKEN` process environment setting as inference. Choose **Use for workflow runs** to apply a discovered server; only its model IDs appear in the agent model selector. Discovery does not prove inference capability. Ollama retains GGUF search/import, context size, load and unload controls; manage LM Studio/compatible model downloads and loading in their own apps. Metadata checks can be cancelled immediately; late replies are ignored. Long model transfers and server mutations support a cooperative stop request between chunks/requests, not a guarantee of aborting an operation already accepted by a server. Connection fields are locked during a mutation; refresh confirms the actual resulting model state. Optional Hugging Face tokens remain in memory only. Per-agent overrides remain editable and do not change Camel source.

The first launch does not open a packaged example or run anything automatically.

## First offline run

Open `Camel/examples/programming_core.camel`, leave `count` at its recommended value of 6, and press **F5**. Result should contain Fibonacci **8** and sum-of-squares **91**. No model server is required.

For agent examples, start LM Studio at `http://localhost:1234` and load the model named in the script. The endpoint field configures the next run; it is not a claim that a server is connected. `CAMEL_LM_TOKEN`, `LM_API_TOKEN`, model-specific environment variables, and `CAMEL_LM_TIMEOUT_SECONDS` are inherited by the worker. Studio does not display or store tokens.

For a parallel multi-model workflow, start Ollama at `http://localhost:11434`, import and load the chat-capable models in Model Manager, and open `Camel/examples/multi_model_review.camel`. In **Agent models**, select a model for each agent or keep the source configuration. Each agent keeps its own model and temperature; `spawn` starts model requests before the workflow awaits their results. Ollama may queue or unload models when available memory is insufficient.

For microphone notes, open `Camel/examples/audio_note_summarizer.camel`. `Main` records from the microphone; `FromFile` accepts existing audio. **Finish recording** sends Enter to a `record(0)` session; timed recording ends at the script's duration. **Stop** aborts the entire worker rather than returning partial audio. Liquid/LM Studio audio inference still depends on a server accepting `input_audio`; successful inference with those models has not been established here.

## Shortcuts and safety

| Action | Shortcut |
| --- | --- |
| New / Open / Save | Ctrl+N / Ctrl+O / Ctrl+S |
| Save As | Ctrl+Shift+S |
| Find / dismiss find | Ctrl+F / Escape |
| Check | Ctrl+F5 |
| Run workflow | F5 |
| Stop | Shift+F5 |
| Undo / Redo | Ctrl+Z / Ctrl+Shift+Z |

Run saves a dirty entry file first (new files prompt for a destination). Save other edited scripts before running: imported modules are loaded from disk, not composed from unsaved tabs. Check inspects the current buffer and resolves its imports from disk, without model calls, configuration evaluation, tool effects, or microphone access. Checks are debounced, performed off the UI thread, and stale results are discarded.

Problems groups syntax, analysis, type, lint, and runtime findings. It shows full messages and codes; selecting a source diagnostic opens the corresponding file and moves the editor to the reported token range. Error ranges are highlighted. Lint warnings are informational and do not block Run.

Saves stage content in the destination directory and replace the file after flush/sync. An external edit detected against the last saved snapshot is refused; use a new Save As filename to preserve both versions. Save As does not silently overwrite existing files. This check is not a cross-process lock: another writer racing the final replacement is outside its guarantee. Closing dirty tabs or quitting prompts to save, discard, or cancel; there is no crash recovery or session persistence yet.

Exactly one hidden worker subprocess is owned by Studio. Repeated Run while active is ignored. Stop and application exit terminate/reap only that worker. They do **not** undo completed writes, unload models, terminate LM Studio, or cancel an inference request already accepted by the server. Program-level cancellation remains a language roadmap item. Workflows are trusted code, not an OS sandbox.

Console retention is 2,000 lines (each displayed line capped at 16,384 characters), timeline retention is 2,000 operations, and individual worker protocol lines are limited to 1 MiB. Hugging Face imports currently accept one GGUF file at a time; importing arbitrary Safetensors checkpoints, split GGUF sets, and model deletion are not included. Ollama's server controls how many concurrent requests fit in available memory. This preview has no debugger, breakpoints, LSP completion, visual graph editor, or extension marketplace.

## Verify and package

```powershell
./scripts/set-build-context.ps1 -InstallToolchain
cargo fmt --manifest-path .\studio\Cargo.toml --check
cargo clippy --manifest-path .\studio\Cargo.toml --locked --all-targets -- -D warnings
cargo test --manifest-path .\studio\Cargo.toml --locked
cargo test --manifest-path .\runtime\Cargo.toml --locked
cargo build --release --manifest-path .\runtime\Cargo.toml --locked
cargo build --release --manifest-path .\studio\Cargo.toml --locked
cargo build --release --manifest-path .\installer\Cargo.toml --locked
.\scripts\package-preview.ps1 -IncludeStudio
```

This creates a new `Camel/dist/Camel-v.0.3.1-windows-x86_64-studio-<12-character-source-revision>-setup.zip`, preserving older archives and keeping generated output ignored. The current distribution target is Windows. See the [distribution index](../Camel/dist/README.md) for official downloads and CI candidates.

Developer-only native render capture:

```powershell
cargo build --release --manifest-path .\studio\Cargo.toml --locked --features capture
$env:CAMEL_STUDIO_CAPTURE_TO = "$PWD\studio\target\studio.png"
& .\studio\target\release\camel-studio.exe
Remove-Item Env:CAMEL_STUDIO_CAPTURE_TO
```

The capture build waits for source checking and saves the actual OpenGL-rendered client area, then exits. Setting `CAMEL_STUDIO_CAPTURE_RUN=1` explicitly opts into running the opened workflow before capture; use only the offline example for render QA. Both environment hooks are absent from normal builds. Screenshot evidence is distinct from a manual interactive usability pass. Test coverage includes disk conflicts, repeat-safe saves, import-aware buffer checks, telemetry, real subprocess results/errors/stopping, and headless egui layout.

## Native Society Manager (U004 alpha)

Open **Tools → Society Manager…** or the **Societies** toolbar button. A `.flow.json` file is listed alongside Camel source, has readable JSON highlighting, and offers Check and Run society entry points. Its JSON is data, not runnable source. Select an existing `.camel` source and its companion flow, create a new flow without overwriting an existing file, or create the paired Release Readiness Lab example in an empty directory. The Lesson 7 template can replace invalid editor text only after explicit confirmation; the ordinary save rules still apply.

The manager edits the same document as the main tab. Configure members, agent declarations/model IDs, parent capabilities, individual and root allocations, task workflows and dependencies, inputs and verifier sections, repair entries and publication. The visual graph shows dependency layers, not measured execution waves. **Save & compile** validates against the saved source and writes a content-identified sealed registry under the source's private `.camel` directory. Identical registries are reused; different content is never overwritten. **Save, compile & run…** uses the existing worker and explicit capability approval, clearing incompatible legacy run modes. The engine remains responsible for all typed handoffs, delegation, reservations and independent publication checks. Studio does not grant model capabilities automatically. Do not edit source/imports or registry during a run.

The history panel reads the selected current-schema SQLite database off the UI thread using a read-only connection. Select a saved run or follow the latest, inspect journal events, task attempts and verifier receipts, and export accepted artifacts through the native evidence recheck. Export uses a new file only; blocked or interrupted societies cannot export. There is no automatic graph recovery. Keep local databases, model output and flow inputs private. The CLI remains supported.
