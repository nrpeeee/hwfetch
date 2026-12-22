//! App wiring: builds the window, binds models, registers callbacks and starts the
//! collector, which pushes each snapshot into the event loop as soon as it is ready.

use super::*;

/// Shared, single-threaded handle to the UI state (Slint callbacks run on the UI thread).
type Shared = Rc<RefCell<UiState>>;

const TOAST_SHORT: Duration = Duration::from_secs(3);
const TOAST_SAVE: Duration = Duration::from_secs(4);
/// Longest gap counted when integrating network totals
const MAX_INTEGRATION_SECS: f64 = 5.0;

impl UiState {
    /// Empty state: zeroed histories and empty models.
    fn new() -> Self {
        let zeros = || VecDeque::from(vec![0.0; HISTORY_LEN]);
        UiState {
            snap: TelemetrySnapshot::default(),
            tab: 0,
            query: String::new(),
            clock_hist: zeros(),
            gpu_hist: zeros(),
            up_hist: zeros(),
            down_hist: zeros(),
            up_total: 0.0,
            down_total: 0.0,
            last_snap: None,
            toast_until: None,
            shown: Vec::new(),
            detail_columns: DetailColumns::default(),
            models: UiModels::new(),
        }
    }
}

/// Builds the window and runs it until closed.
pub fn run() -> Result<(), slint::PlatformError> {
    let ui = AppWindow::new()?;
    let tab_names: Vec<SharedString> = TAB_NAMES.iter().map(|s| SharedString::from(*s)).collect();
    ui.global::<ShellState>()
        .set_tab_names(ModelRc::new(VecModel::from(tab_names)));

    let st: Shared = Rc::new(RefCell::new(UiState::new()));
    st.borrow().models.bind(&ui);
    apply(&ui, &mut st.borrow_mut());

    let weak = ui.as_weak();
    register_navigation(&ui, &st, &weak);
    register_view_change(&ui, &st, &weak);
    register_copy(&ui, &st, &weak);
    register_sensor_action(&ui, &st, &weak);
    register_save(&ui, &st, &weak);
    let collector = start_collector(&st, &weak);
    style_title_bar(weak, TITLE_BAR_ATTEMPTS);

    let res = ui.run();
    // Before the process exits: the readers put the hardware back into its normal state.
    drop(collector);
    UI_STATE.with(|cell| *cell.borrow_mut() = None);
    res
}

/// How many event-loop turns to wait for the native window before giving up on the colors.
const TITLE_BAR_ATTEMPTS: u32 = 60;
const TITLE_BAR_RETRY: Duration = Duration::from_millis(16);

/// Recolors the title bar as soon as the native window exists (the winit backend creates it
/// after the event loop starts, so the first attempts can find nothing yet).
fn style_title_bar(weak: slint::Weak<AppWindow>, attempts_left: u32) {
    let delay = if attempts_left == TITLE_BAR_ATTEMPTS {
        Duration::ZERO
    } else {
        TITLE_BAR_RETRY
    };
    Timer::single_shot(delay, move || {
        let Some(ui) = weak.upgrade() else { return };
        if !titlebar::style(ui.window()) && attempts_left > 1 {
            style_title_bar(weak, attempts_left - 1);
        }
    });
}

/// Shows `msg` for `duration`, then clears it (a one-shot timer re-renders when it expires).
fn show_toast(ui: &AppWindow, st: &Shared, msg: String, duration: Duration) {
    ui.global::<ShellState>().set_toast(msg.into());
    st.borrow_mut().toast_until = Some(Instant::now() + duration);
    let (st, weak) = (st.clone(), ui.as_weak());
    Timer::single_shot(duration, move || {
        // A newer toast pushes the deadline out; only the last timer clears it.
        let expired = {
            let mut s = st.borrow_mut();
            let expired = s.toast_until.is_some_and(|t| Instant::now() >= t);
            if expired {
                s.toast_until = None;
            }
            expired
        };
        if let (true, Some(ui)) = (expired, weak.upgrade()) {
            apply(&ui, &mut st.borrow_mut());
        }
    });
}

fn copy_result_message(result: Result<(), impl std::fmt::Display>, ok: String) -> String {
    match result {
        Ok(()) => ok,
        Err(e) => format!("Copy failed: {e}"),
    }
}

fn register_navigation(ui: &AppWindow, st: &Shared, weak: &slint::Weak<AppWindow>) {
    ui.on_tab_selected({
        let (st, weak) = (st.clone(), weak.clone());
        move |i| {
            let Ok(idx) = usize::try_from(i) else { return };
            st.borrow_mut().tab = idx;
            if let Some(ui) = weak.upgrade() {
                apply(&ui, &mut st.borrow_mut());
            }
        }
    });
    ui.on_query_edited({
        let (st, weak) = (st.clone(), weak.clone());
        move |q| {
            st.borrow_mut().query = q.to_string();
            if let Some(ui) = weak.upgrade() {
                apply(&ui, &mut st.borrow_mut());
            }
        }
    });
}

/// Screen switched (button, D, Ctrl+F, Esc): refresh now so the Details cards are filled the
/// moment they appear instead of at the next sample. apply includes apply_details in Details.
fn register_view_change(ui: &AppWindow, st: &Shared, weak: &slint::Weak<AppWindow>) {
    ui.on_view_changed({
        let (st, weak) = (st.clone(), weak.clone());
        move || {
            if let Some(ui) = weak.upgrade() {
                apply(&ui, &mut st.borrow_mut());
            }
        }
    });
}

/// Text of the details section currently shown under name.
fn shown_section_text(st: &Shared, name: &str) -> Option<String> {
    let s = st.borrow();
    s.shown
        .iter()
        .find(|(n, _)| n.as_str() == name)
        .map(|(_, t)| t.clone())
}

fn register_copy(ui: &AppWindow, st: &Shared, weak: &slint::Weak<AppWindow>) {
    ui.on_copy_section({
        let (st, weak) = (st.clone(), weak.clone());
        move |name| {
            let text = shown_section_text(&st, name.as_str());
            if let (Some(text), Some(ui)) = (text, weak.upgrade()) {
                let msg = copy_result_message(
                    copy_to_clipboard(&text),
                    format!("Copied {}", name.as_str()),
                );
                show_toast(&ui, &st, msg, TOAST_SHORT);
            }
        }
    });
    ui.on_copy_all({
        let (st, weak) = (st.clone(), weak.clone());
        move || {
            let text = format_export(&st.borrow().snap);
            if let Some(ui) = weak.upgrade() {
                let msg = copy_result_message(copy_to_clipboard(&text), "Copied everything".into());
                show_toast(&ui, &st, msg, TOAST_SHORT);
            }
        }
    });
}

/// Runs the CPU-sensor fix the status chip offers; `None` for "no action". Failures to start
/// the helper are reported in the toast instead of claiming success. `RelaunchAdmin` is handled
/// by the caller, which must quit the event loop from the UI thread. Also returns the started
/// helper, so the caller can wait for it.
fn run_sensor_action(action: SensorAction) -> Option<(String, Option<ConsoleProcess>)> {
    let started = |result: Result<ConsoleProcess, String>, ok: &str| match result {
        Ok(process) => (ok.to_string(), Some(process)),
        Err(e) => (format!("Failed: {e}"), None),
    };
    match action {
        SensorAction::None | SensorAction::RelaunchAdmin => None,
        SensorAction::InstallDriver => Some(started(
            install_pawnio_driver(),
            "Installing PawnIO — sensors connect automatically",
        )),
        SensorAction::DownloadModules => Some(started(
            download_pawnio_modules(),
            "Downloading modules (approve the admin prompt) — sensors connect automatically",
        )),
    }
}

/// What to tell the user once the helper console has closed; `None` when there is nothing certain
/// to say (no exit code, or the user closed the window).
fn finished_message(action: SensorAction, exit_code: Option<u32>) -> Option<&'static str> {
    const STATUS_CONTROL_C_EXIT: u32 = 0xC000_013A;
    match (action, exit_code?) {
        (_, STATUS_CONTROL_C_EXIT) => None,
        (SensorAction::InstallDriver, 0) => Some("PawnIO installed — connecting sensors"),
        (SensorAction::InstallDriver, EXIT_NO_WINGET) => {
            Some("winget not found — get PawnIO from pawnio.eu")
        }
        (SensorAction::InstallDriver, _) => Some("PawnIO was not installed"),
        (SensorAction::DownloadModules, 0) => Some("Modules installed — connecting sensors"),
        (SensorAction::DownloadModules, _) => Some("Module download failed"),
        (SensorAction::None | SensorAction::RelaunchAdmin, _) => None,
    }
}

/// Shows a short toast from a worker thread.
fn toast_from_thread(weak: &slint::Weak<AppWindow>, msg: String) {
    let _ = weak.upgrade_in_event_loop(move |ui| {
        if let Some(st) = UI_STATE.with(|cell| cell.borrow().clone()) {
            show_toast(&ui, &st, msg, TOAST_SHORT);
        }
    });
}

fn register_sensor_action(ui: &AppWindow, st: &Shared, weak: &slint::Weak<AppWindow>) {
    use std::sync::atomic::{AtomicBool, Ordering};
    /// One action at a time: repeated clicks must not stack UAC prompts or winget installers.
    /// Stays set until the helper console has closed.
    static IN_FLIGHT: AtomicBool = AtomicBool::new(false);

    struct ResetFlag;
    impl Drop for ResetFlag {
        fn drop(&mut self) {
            IN_FLIGHT.store(false, Ordering::Release);
        }
    }

    ui.on_sensor_clicked({
        let (st, weak) = (st.clone(), weak.clone());
        move || {
            let action = st.borrow().snap.cpu_sensor.action;
            if action == SensorAction::None || IN_FLIGHT.swap(true, Ordering::AcqRel) {
                return;
            }
            let weak = weak.clone();
            std::thread::spawn(move || {
                let _reset = ResetFlag;
                if action == SensorAction::RelaunchAdmin {
                    if relaunch_as_admin() {
                        let _ = slint::invoke_from_event_loop(|| {
                            let _ = slint::quit_event_loop();
                        });
                    } else {
                        toast_from_thread(&weak, "Admin prompt was cancelled".into());
                    }
                    return;
                }
                if let Some((msg, process)) = run_sensor_action(action) {
                    toast_from_thread(&weak, msg);
                    if let Some(msg) = process.and_then(|p| finished_message(action, p.wait())) {
                        toast_from_thread(&weak, msg.into());
                    }
                }
            });
        }
    });
}

fn register_save(ui: &AppWindow, st: &Shared, weak: &slint::Weak<AppWindow>) {
    ui.on_save_clicked({
        let (st, weak) = (st.clone(), weak.clone());
        move || {
            let (text, hostname) = {
                let s = st.borrow();
                (format_export(&s.snap), s.snap.hostname.clone())
            };
            let msg = match save_report(&hostname, &text) {
                Ok(path) => format!("Saved {}", path.display()),
                Err(e) => format!("Save failed: {e}"),
            };
            if let Some(ui) = weak.upgrade() {
                // Unlike the copy toasts, saving also re-renders right away.
                show_toast(&ui, &st, msg, TOAST_SAVE);
                apply(&ui, &mut st.borrow_mut());
            }
        }
    });
}

/// Folds a new snapshot into the running totals and sparkline historys.
fn ingest_snapshot(s: &mut UiState, next: TelemetrySnapshot, captured_at: Instant) {
    let dt = s
        .last_snap
        .map(|t| captured_at.saturating_duration_since(t).as_secs_f64())
        .unwrap_or(0.0)
        .min(MAX_INTEGRATION_SECS);
    s.last_snap = Some(captured_at);
    let tx = if next.net_tx_bps.is_finite() {
        next.net_tx_bps.max(0.0)
    } else {
        0.0
    };
    let rx = if next.net_rx_bps.is_finite() {
        next.net_rx_bps.max(0.0)
    } else {
        0.0
    };
    s.up_total += tx * dt;
    s.down_total += rx * dt;
    push_hist(&mut s.clock_hist, next.avg_ghz);
    push_hist(&mut s.gpu_hist, next.live.gpu_load.unwrap_or(0.0) as f32);
    push_hist(&mut s.up_hist, tx as f32);
    push_hist(&mut s.down_hist, rx as f32);
    s.snap = next;
}

thread_local! {
    /// The UI state, reachable from event-loop callbacks (which must be `Send`, so they cannot
    /// capture the `Rc`). Only ever touched on the UI thread.
    static UI_STATE: RefCell<Option<Shared>> = const { RefCell::new(None) };
}

fn start_collector(st: &Shared, weak: &slint::Weak<AppWindow>) -> CollectorHandle {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    UI_STATE.with(|cell| *cell.borrow_mut() = Some(st.clone()));
    let pending: Arc<Mutex<Option<(TelemetrySnapshot, Instant)>>> = Arc::new(Mutex::new(None));
    let scheduled = Arc::new(AtomicBool::new(false));
    let weak = weak.clone();

    spawn_collector(move |snapshot| {
        let captured_at = Instant::now();
        match pending.lock() {
            Ok(mut slot) => *slot = Some((snapshot, captured_at)),
            Err(poisoned) => *poisoned.into_inner() = Some((snapshot, captured_at)),
        }
        if scheduled.swap(true, Ordering::AcqRel) {
            return true;
        }
        let pending_ui = pending.clone();
        let scheduled_ui = scheduled.clone();
        let ok = weak
            .upgrade_in_event_loop(move |ui| {
                scheduled_ui.store(false, Ordering::Release);
                let item = match pending_ui.lock() {
                    Ok(mut slot) => slot.take(),
                    Err(poisoned) => poisoned.into_inner().take(),
                };
                if let Some((snap, at)) = item {
                    deliver_snapshot(&ui, snap, at);
                }
            })
            .is_ok();
        if !ok {
            scheduled.store(false, Ordering::Release);
        }
        ok
    })
}

fn deliver_snapshot(ui: &AppWindow, snapshot: TelemetrySnapshot, captured_at: Instant) {
    let Some(st) = UI_STATE.with(|cell| cell.borrow().clone()) else {
        return;
    };
    ingest_snapshot(&mut st.borrow_mut(), snapshot, captured_at);
    apply(ui, &mut st.borrow_mut());
}
