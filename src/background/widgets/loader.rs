use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, atomic::AtomicU8},
    time::{Duration, Instant},
};

use seelen_core::{
    state::{Widget, WidgetInstanceMode, WidgetStatus},
    system_state::WindowHandle,
};
use tauri::{Emitter, Listener};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use uuid::Uuid;

use crate::{
    app::get_app_handle,
    error::ResultLogExt,
    get_tokio_handle,
    resources::RESOURCES,
    state::FULL_STATE,
    system_modules::monitors::MonitorManager,
    utils::lock_free::{SyncHashMap, TracedMutex},
    widgets::{
        WidgetWebviewLabel,
        manager::{GAME_MODE_ACTIVE, WIDGET_MANAGER},
        notify_widget_statuses_change,
        webview::{self, WidgetWebview},
    },
};

pub enum PodSource {
    Static,
    Runtime,
}

const LIVENESS_PROVE_INTERVAL: Duration = Duration::from_secs(5);
const LIVENESS_PROVE_WAIT_TIMEOUT: Duration = Duration::from_secs(3);
/// Failed liveness proves answered with a reload; the next one recreates the webview instead,
/// which also recovers a webview whose WebView2 browser process is gone (reloads fail then).
const LIVENESS_SOFT_RESTARTS: u8 = 2;
/// A widget recreated this many times within `HARD_RESTART_WINDOW` is given up on (error dialog),
/// so a widget that is broken for good doesn't get recreated forever.
const MAX_HARD_RESTARTS: usize = 3;
const HARD_RESTART_WINDOW: Duration = Duration::from_secs(120);
// Grace period after session resume or soft_restart to let the webview finish reloading.
const LIVENESS_RELOAD_GRACE_PERIOD: Duration = Duration::from_secs(10);
// Widgets sit occluded/background almost all the time, so the OS never signals real
// memory pressure to their renderer and the JS heap balloons unchecked. Simulating it
// periodically forces WebView2 to actually release freed pages back to the OS.
const MEMORY_PRESSURE_INTERVAL: Duration = Duration::from_secs(30);

/// When each widget webview (by raw label) was recreated lately, see `MAX_HARD_RESTARTS`.
static HARD_RESTARTS: LazyLock<TracedMutex<HashMap<String, Vec<Instant>>>> =
    LazyLock::new(|| TracedMutex::new(HashMap::new()));

pub struct WidgetDeployment {
    pub definition: Arc<Widget>,
    pub pods: SyncHashMap<WidgetWebviewLabel, WidgetPod>,
}

impl WidgetDeployment {
    pub fn new(definition: Arc<Widget>) -> Self {
        log::trace!("Registering widget: {}", definition.id);
        Self {
            definition,
            pods: SyncHashMap::new(),
        }
    }

    /// Will revaluate all widget instances and remove or add them based on current user settings
    pub fn reconcile(&self) {
        match self.definition.instances {
            WidgetInstanceMode::Single => {
                if self.pods.is_empty() {
                    let label = WidgetWebviewLabel::new(&self.definition.id, None, None);
                    let instance = WidgetPod::create(label, None, PodSource::Static);
                    self.pods.upsert(instance.label.clone(), instance);
                }
            }
            WidgetInstanceMode::Multiple => {
                let nil_id = Uuid::nil();
                if !self.definition.lazy && self.pods.is_empty() {
                    let label = WidgetWebviewLabel::new(&self.definition.id, None, Some(&nil_id));
                    let instance = WidgetPod::create(label, None, PodSource::Static);
                    self.pods.upsert(instance.label.clone(), instance);
                }

                let replicas_ids = FULL_STATE
                    .load()
                    .get_widget_instances_ids(&self.definition.id);

                // Remove deleted static instances; runtime pods are never evicted by reconcile.
                self.pods.retain(|(label, pod)| {
                    if matches!(pod.source, PodSource::Runtime) {
                        return true;
                    }
                    let instance_id = label.instance_id.expect("Missing instance id");
                    instance_id == nil_id || replicas_ids.contains(&instance_id)
                });

                // Add new instances
                for replica_id in replicas_ids {
                    if !self
                        .pods
                        .any(|(label, _)| label.instance_id == Some(replica_id))
                    {
                        let label =
                            WidgetWebviewLabel::new(&self.definition.id, None, Some(&replica_id));
                        let instance = WidgetPod::create(label, None, PodSource::Static);
                        self.pods.upsert(instance.label.clone(), instance);
                    }
                }
            }
            WidgetInstanceMode::ReplicaByMonitor => {
                let configs = FULL_STATE.load();
                let connected_ids = MonitorManager::instance().get_cached_ids();

                // Remove disabled or disconnected instances
                self.pods.retain(|(label, _)| {
                    let monitor_id = label.monitor_id.as_ref().expect("Missing monitor id");
                    connected_ids.contains(monitor_id)
                        && configs.is_widget_enable_on_monitor(&self.definition.id, monitor_id)
                });

                // Add new/enabled instances
                for monitor_id in connected_ids {
                    if self
                        .pods
                        .any(|(label, _)| label.monitor_id.as_ref() == Some(&monitor_id))
                    {
                        continue;
                    }

                    if !configs.is_widget_enable_on_monitor(&self.definition.id, &monitor_id) {
                        continue;
                    }

                    let label =
                        WidgetWebviewLabel::new(&self.definition.id, Some(&monitor_id), None);
                    let instance = WidgetPod::create(label, None, PodSource::Static);
                    self.pods.upsert(instance.label.clone(), instance);
                }
            }
        }
    }

    pub fn start_all_webviews(&self) {
        self.pods.for_each(|(_k, pod)| {
            pod.run(&self.definition);
        });
    }

    pub fn start_webview(&self, label: &WidgetWebviewLabel) {
        self.pods.get(label, |pod| {
            pod.run(&self.definition);
        });
    }

    pub fn create_runtime_instance(&self, instance_id: &Uuid, owner_hwnd: Option<WindowHandle>) {
        let label = WidgetWebviewLabel::new(&self.definition.id, None, Some(instance_id));
        let instance = WidgetPod::create(label, owner_hwnd, PodSource::Runtime);
        self.pods.upsert(instance.label.clone(), instance);
    }

    pub fn kill_pod(&self, label: &WidgetWebviewLabel) {
        self.pods.remove(label);
    }
}

pub struct WidgetPod {
    pub label: WidgetWebviewLabel,
    pub source: PodSource,

    window: Option<WidgetWebview>,
    _status: WidgetStatus,
    owner_hwnd: Option<WindowHandle>,

    live: Arc<tokio::sync::Notify>,
    liveness_prove_handle: Option<tokio::task::JoinHandle<()>>,
    memory_pressure_handle: Option<tokio::task::JoinHandle<()>>,
    retries: Arc<AtomicU8>,
}

impl WidgetPod {
    fn create(
        label: WidgetWebviewLabel,
        owner_hwnd: Option<WindowHandle>,
        source: PodSource,
    ) -> Self {
        Self {
            label,
            source,
            window: None,
            _status: WidgetStatus::Pending,
            owner_hwnd,
            live: Arc::new(tokio::sync::Notify::new()),
            liveness_prove_handle: None,
            memory_pressure_handle: None,
            retries: Arc::new(AtomicU8::new(0)),
        }
    }

    pub fn status(&self) -> &WidgetStatus {
        &self._status
    }

    pub fn hwnd(&self) -> Option<WindowHandle> {
        webview::native_window(&self.window.as_ref()?.0)
            .ok()
            .map(|window| window.handle())
    }

    pub fn set_status(&mut self, status: WidgetStatus) {
        log::trace!(target: &self.label.decoded, "status changed to: {status:?}");
        self._status = status;
        notify_widget_statuses_change();
    }

    pub fn is_ready(&self) -> bool {
        self.window.is_some() && self.status() == &WidgetStatus::Ready
    }

    pub fn soft_restart(&mut self) {
        if self.window.is_none() {
            // Pod was never started; leave it in Pending so run() can initialize it.
            return;
        }
        self.set_status(WidgetStatus::Restarting);
        if let Some(window) = &self.window {
            window.reload();
        }
    }

    /// First half of `hard_restart`: hands over the webview so the caller can destroy it once the
    /// widget locks are released.
    fn take_window_for_hard_restart(&mut self) -> Option<WidgetWebview> {
        let window = self.window.take()?;
        self.set_status(WidgetStatus::Restarting);
        Some(window)
    }

    fn run(&mut self, definition: &Widget) {
        if self.status() != &WidgetStatus::Pending {
            return;
        }

        self.set_status(WidgetStatus::Creating);
        let window = match WidgetWebview::create(definition, &self.label, self.owner_hwnd) {
            Ok(window) => window,
            Err(err) => {
                log::error!("Failed to create webview: {}", err);
                self.set_status(WidgetStatus::CrashedOnCreation);
                return;
            }
        };
        self.set_status(WidgetStatus::Mounting);

        let label = self.label.clone();
        window.0.on_window_event(move |event| {
            if let tauri::WindowEvent::Destroyed = event {
                // Defer window creation off the UI message-loop thread.
                // Calling start_all_webviews() (→ WidgetWebview::create → builder.build)
                // synchronously here triggers a re-entrant ZwUserDestroyWindow while the
                // message pump is still inside the destruction handler, which causes the
                // APPLICATION_HANG_ENDTASK_HungThreadIsIdle crash.
                let label = label.clone();
                std::thread::spawn(move || {
                    WIDGET_MANAGER.deployments.get(&label.widget_id, |deploy| {
                        deploy.kill_pod(&label);
                        deploy.reconcile();
                        // suspend_all() destroys every widget when game mode starts; respawning
                        // here would bring them back on top of the game. resume_all() starts
                        // them again once game mode ends.
                        if !deploy.definition.lazy
                            && !GAME_MODE_ACTIVE.load(std::sync::atomic::Ordering::Acquire)
                        {
                            deploy.start_all_webviews();
                        }
                    });
                });
            }
        });

        // Third-party "game boosters" (e.g. OMEN Gaming Hub) kill msedgewebview2.exe: every
        // widget goes blank and reloads fail, so recreate the webview right away.
        let label = self.label.clone();
        webview::on_browser_process_exited(&window.0, move || {
            let label = label.clone();
            // Off the UI thread: destroying and creating webviews from inside a WebView2 event
            // handler would be re-entrant.
            std::thread::spawn(move || {
                log::warn!("WebView2 browser process of {label} exited, recreating the webview.");
                if !hard_restart(&label) {
                    log::error!("{label} was recreated too often lately, not recreating it again.");
                }
            });
        })
        .log_error();

        if definition.debug {
            window.0.open_devtools();
        }

        self.window = Some(window);
        notify_widget_statuses_change();
        self.start_liveness_prove();
        self.start_memory_pressure_simulation();
    }

    fn start_memory_pressure_simulation(&mut self) {
        let Some(window) = &self.window else {
            return;
        };
        let webview = window.handle();

        let handle = get_tokio_handle().spawn(async move {
            loop {
                tokio::time::sleep(MEMORY_PRESSURE_INTERVAL).await;
                webview::simulate_memory_pressure(&webview);
            }
        });

        self.memory_pressure_handle = Some(handle);
    }

    fn start_liveness_prove(&mut self) {
        if let Some(window) = &self.window {
            let live = self.live.clone();
            window.0.listen("internal::liveness-pong", move |_event| {
                live.notify_waiters();
            });
        }

        let live = self.live.clone();
        let label = self.label.clone();
        let retries = self.retries.clone();

        let handle = get_tokio_handle().spawn(async move {
            let app = get_app_handle();
            let mut was_suspended = false;

            loop {
                tokio::time::sleep(LIVENESS_PROVE_INTERVAL).await;
                if !crate::platform::session::is_interactive() {
                    was_suspended = true;
                    continue;
                }

                // After session resume, reset state and wait for webview to finish reloading.
                if was_suspended {
                    was_suspended = false;
                    retries.store(0, std::sync::atomic::Ordering::SeqCst);
                    tokio::time::sleep(LIVENESS_RELOAD_GRACE_PERIOD).await;
                    continue;
                }

                let _ = app.emit_to(&label.raw, "internal::liveness-ping", ());

                tokio::select! {
                    _ = live.notified() => {
                        // Widget is healthy: reset consecutive failure counter.
                        retries.store(0, std::sync::atomic::Ordering::SeqCst);
                    }
                    _ = tokio::time::sleep(LIVENESS_PROVE_WAIT_TIMEOUT) => {
                        let attempt = retries.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;

                        if attempt <= LIVENESS_SOFT_RESTARTS {
                            log::warn!("Liveness prove failed for {label} (attempt {attempt}), reloading webview.");
                            WIDGET_MANAGER.deployments.get(&label.widget_id, |deployment| {
                                deployment.pods.get(&label, |pod| {
                                    pod.soft_restart();
                                });
                            });
                        } else if hard_restart(&label) {
                            // this pod is replaced by a new one, with its own liveness prove
                            log::warn!("Liveness prove failed for {label} (attempt {attempt}), recreated the webview.");
                            break;
                        } else {
                            log::error!("Liveness prove failed for {label} too many times, giving up.");
                            let lang = rust_i18n::locale();
                            let widget_name = RESOURCES
                                .widgets
                                .read_async(&label.widget_id, |_, w| {
                                    w.metadata.display_name.get(&lang).to_string()
                                })
                                .await
                                .unwrap_or_else(|| label.widget_id.to_string());
                            app.dialog()
                                .message(t!("widget_liveness.failed_description", widget_name = widget_name))
                                .title(t!("widget_liveness.failed_title"))
                                .kind(MessageDialogKind::Error)
                                .buttons(MessageDialogButtons::Ok)
                                .show(|_| {});
                            break;
                        }
                    }
                }
            }
        });

        self.liveness_prove_handle = Some(handle);
    }
}

impl Drop for WidgetPod {
    fn drop(&mut self) {
        log::trace!(target: &self.label.decoded, "dropped");
        if let Some(handle) = self.liveness_prove_handle.take() {
            handle.abort();
        }
        if let Some(handle) = self.memory_pressure_handle.take() {
            handle.abort();
        }
    }
}

/// Recreates the widget webview from scratch: destroying its window makes its `Destroyed` handler
/// replace the pod with a new one. Unlike a reload, this recovers a webview whose WebView2
/// browser process is gone. Returns false, doing nothing, when the widget was already recreated
/// `MAX_HARD_RESTARTS` times within `HARD_RESTART_WINDOW`.
fn hard_restart(label: &WidgetWebviewLabel) -> bool {
    if !record_hard_restart(&mut HARD_RESTARTS.lock(), &label.raw, Instant::now()) {
        return false;
    }

    let window = WIDGET_MANAGER
        .deployments
        .get(&label.widget_id, |deployment| {
            deployment
                .pods
                .get(label, |pod| pod.take_window_for_hard_restart())
        })
        .flatten()
        .flatten();
    // Dropped out of the widget locks: this destroys the native window.
    drop(window);
    true
}

/// Records a hard restart of `key` at `now` unless it already had `MAX_HARD_RESTARTS` within
/// `HARD_RESTART_WINDOW`; returns whether it was recorded (allowed).
fn record_hard_restart(
    history: &mut HashMap<String, Vec<Instant>>,
    key: &str,
    now: Instant,
) -> bool {
    let restarts = history.entry(key.to_owned()).or_default();
    restarts.retain(|at| now.duration_since(*at) < HARD_RESTART_WINDOW);
    if restarts.len() >= MAX_HARD_RESTARTS {
        return false;
    }
    restarts.push(now);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hard_restarts_are_limited_within_the_window() {
        let mut history = HashMap::new();
        let start = Instant::now();
        for _ in 0..MAX_HARD_RESTARTS {
            assert!(record_hard_restart(&mut history, "a", start));
        }
        assert!(!record_hard_restart(&mut history, "a", start));
        // other widgets have their own budget
        assert!(record_hard_restart(&mut history, "b", start));
        // once the window has passed, restarts are allowed again
        assert!(record_hard_restart(
            &mut history,
            "a",
            start + HARD_RESTART_WINDOW
        ));
    }
}
