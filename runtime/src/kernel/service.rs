//! Local run service: opt-in tracking, cooperative cancel and redacted observations.
use super::{contract::*, store::Store, EventPage};
use crate::language::{CancellationToken, Engine, Execution, Host, Site, Value};
use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

#[derive(Clone)]
pub struct RunService {
    store: Store,
}

impl RunService {
    pub fn open(path: impl AsRef<Path>) -> KernelResult<Self> {
        Ok(Self {
            store: Store::open(path)?,
        })
    }

    pub(crate) fn from_store(store: Store) -> Self {
        Self { store }
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Start a single tracked execution, preserving the caller's existing observer.
    /// No model/provider is constructed by the kernel.
    pub fn start(&self, host: &mut Host) -> KernelResult<TrackedRun> {
        let run = self.store.create_run()?;
        let id = run.id;
        self.store.transition(&id, RunState::Running, None)?;
        let failure = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let cancellation = host.cancellation.clone();

        let poll_store = self.store.clone();
        let poll_id = id.clone();
        let poll_stop = stop.clone();
        let poll_failure = failure.clone();
        let poll_cancel = cancellation.clone();
        let poller = match thread::Builder::new()
            .name("camel-kernel-cancel".into())
            .spawn(move || {
                while !poll_stop.load(Ordering::Acquire) {
                    match poll_store.inspect(&poll_id) {
                        Ok(run) if run.state == RunState::CancelRequested => poll_cancel.cancel(),
                        Ok(run) if run.state.terminal() => break,
                        Ok(_) => {}
                        Err(error) => {
                            fail(&poll_failure, &poll_cancel, error);
                            break;
                        }
                    }
                    thread::park_timeout(Duration::from_millis(50));
                }
            }) {
            Ok(thread) => thread,
            Err(error) => {
                let _ = self
                    .store
                    .transition(&id, RunState::Failed, Some(ErrorClass::Persistence));
                return Err(KernelError::new(ErrorClass::Persistence, error.to_string()));
            }
        };
        let previous = host.observer.take();
        let event_store = self.store.clone();
        let event_id = id.clone();
        let event_failure = failure.clone();
        let event_cancel = cancellation.clone();
        host.observer = Some(Arc::new(move |event| {
            if let Err(error) = event_store.observe(&event_id, Observation::from(event.clone())) {
                fail(&event_failure, &event_cancel, error);
            }
            if let Some(observer) = &previous {
                observer(event);
            }
        }));

        Ok(TrackedRun {
            store: self.store.clone(),
            id,
            failure,
            stop,
            poller: Some(poller),
            finished: false,
        })
    }

    pub fn subscribe(&self, id: RunId, after: u64) -> KernelResult<EventSubscription> {
        self.store.events(&id, after, 1)?;
        Ok(EventSubscription {
            store: self.store.clone(),
            id,
            after,
        })
    }
}

fn fail(slot: &Mutex<Option<KernelError>>, cancellation: &CancellationToken, error: KernelError) {
    let mut slot = slot.lock().unwrap_or_else(|poison| poison.into_inner());
    if slot.is_none() {
        *slot = Some(error);
    }
    cancellation.cancel();
}

pub struct EventSubscription {
    store: Store,
    id: RunId,
    after: u64,
}

impl EventSubscription {
    pub fn poll(&mut self, limit: u32) -> KernelResult<EventPage> {
        let page = self.store.events(&self.id, self.after, limit)?;
        self.after = page.next_sequence;
        Ok(page)
    }
}

pub struct TrackedRun {
    store: Store,
    id: RunId,
    failure: Arc<Mutex<Option<KernelError>>>,
    stop: Arc<AtomicBool>,
    poller: Option<JoinHandle<()>>,
    finished: bool,
}

impl TrackedRun {
    pub fn id(&self) -> &RunId {
        &self.id
    }

    /// Opt-in environment configuration shared by CLI and Studio.
    pub fn from_environment(host: &mut Host) -> KernelResult<Option<Self>> {
        match std::env::var_os("CAMEL_KERNEL_DB") {
            Some(path) => Ok(Some(RunService::open(Path::new(&path))?.start(host)?)),
            None => Ok(None),
        }
    }

    /// Retain the same engine result/diagnostic contract. Kernel storage errors
    /// are separate and must not turn a partially recorded run into success.
    pub fn execute(
        mut self,
        engine: &Engine,
        entry: &str,
        args: Vec<Value>,
        capture_result: bool,
    ) -> KernelResult<crate::language::Result<Execution>> {
        let result = engine.run(entry, args);
        self.stop_poller();
        let failure = self
            .failure
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        if let Some(error) = failure {
            let _ =
                self.store
                    .transition(&self.id, RunState::Failed, Some(ErrorClass::Persistence));
            return Err(error);
        }
        match &result {
            Ok(execution) => {
                let content = if capture_result {
                    let site = Site {
                        file: "<kernel-result>".into(),
                        line: 1,
                        column: 1,
                        offset: 0,
                        end_line: 1,
                        end_column: 1,
                        end_offset: 0,
                    };
                    match execution.value.to_json(&site) {
                        Ok(value) => Some(value),
                        Err(_) => {
                            self.store.transition(
                                &self.id,
                                RunState::Failed,
                                Some(ErrorClass::SensitivePayload),
                            )?;
                            self.finished = true;
                            return Err(KernelError::new(
                                ErrorClass::SensitivePayload,
                                "result cannot be serialized",
                            ));
                        }
                    }
                } else {
                    None
                };
                if let Err(error) =
                    self.store
                        .artifact(&self.id, ArtifactKind::Result, content.as_ref())
                {
                    self.store
                        .transition(&self.id, RunState::Failed, Some(error.class))?;
                    self.finished = true;
                    return Err(error);
                }
                self.store.transition(&self.id, RunState::Succeeded, None)?;
            }
            Err(error) => {
                let class = classify(error);
                let state = if class == ErrorClass::Cancelled {
                    RunState::Cancelled
                } else {
                    RunState::Failed
                };
                self.store
                    .observe(&self.id, Observation::Data(EventData::Diagnostic { class }))?;
                self.store.transition(&self.id, state, Some(class))?;
            }
        }
        self.finished = true;
        Ok(result)
    }

    fn stop_poller(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(poller) = self.poller.take() {
            poller.thread().unpark();
            let _ = poller.join();
        }
    }
}

impl Drop for TrackedRun {
    fn drop(&mut self) {
        self.stop_poller();
        if !self.finished {
            // No claim of recovery after a hard process kill. Drop is only a
            // best-effort local interruption record when the process is alive.
            let _ =
                self.store
                    .transition(&self.id, RunState::Interrupted, Some(ErrorClass::Execution));
        }
    }
}

pub(crate) fn classify(error: &crate::language::Error) -> ErrorClass {
    // Legacy errors are not typed. Match only known engine-owned diagnostics;
    // never serialize their arbitrary message text to the kernel.
    match error.message.as_str() {
        "execution cancelled" if error.fatal => ErrorClass::Cancelled,
        "execution deadline exceeded" if error.fatal => ErrorClass::Deadline,
        "execution step budget exhausted"
        | "token budget exhausted"
        | "tool-call budget exhausted"
            if error.fatal =>
        {
            ErrorClass::Budget
        }
        message if message.starts_with("run approval required for capability '") => {
            ErrorClass::Approval
        }
        _ => ErrorClass::Execution,
    }
}
