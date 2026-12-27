//! Click-through layer-shell overlay. One surface per target output, none while hidden.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::Arc;
use std::time::Duration;

use aimborder::config::{DriverSettings, MonitorTarget};
use aimborder::driver::{self, Poll, StartOutcome, Supervisor};
use aimborder::error::{Error, Result};
use aimborder::image::{self, RgbaImage, ScaleMode};
use aimborder::ipc::{self, BoundSocket, Request, Response};
use aimborder::limits::{MAX_PNG_DECODED_BYTES, MAX_PNG_DIM};
use aimborder::render;
use aimborder::session::{Effect, Outcome, Session};
use aimborder::watcher::{self, WatchControl, WatchMsg};
use calloop::channel::Sender;
use calloop::signals::{Signal, Signals};
use calloop::timer::{TimeoutAction, Timer};
use calloop::{EventLoop, LoopHandle, RegistrationToken};
use log::{error, info, warn};
use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState};
use smithay_client_toolkit::delegate_registry;
use smithay_client_toolkit::output::{OutputHandler, OutputInfo, OutputState};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::registry_handlers;
use smithay_client_toolkit::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
    LayerSurfaceConfigure,
};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shm::slot::{Buffer, SlotPool};
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::{wl_output, wl_shm, wl_surface};
use wayland_client::{Connection, QueueHandle};

const NAMESPACE: &str = "aimborder";

struct Border {
    output_id: u32,
    output: wl_output::WlOutput,
    layer: LayerSurface,
    logical_w: u32,
    logical_h: u32,
    scale: i32,
    buf_w: u32,
    buf_h: u32,
    buffer: Option<Buffer>,
    configured: bool,
    sized_by_configure: bool,
}

struct App {
    loop_handle: LoopHandle<'static, App>,
    conn: Connection,
    qh: QueueHandle<App>,
    registry_state: RegistryState,
    output_state: OutputState,
    compositor: CompositorState,
    layer_shell: LayerShell,
    shm: Shm,
    pool: SlotPool,
    borders: Vec<Border>,
    suppressed: std::collections::HashSet<u32>,
    session: Session,
    cached_image: Option<RgbaImage>,
    cached_path: Option<std::path::PathBuf>,
    image_failed: bool,
    delay_token: Option<RegistrationToken>,
    quit: bool,
    shutdown: Arc<AtomicBool>,
    auto_enabled: Arc<AtomicBool>,
    poll_ms: Arc<AtomicU64>,
    has_process_rules: Arc<AtomicBool>,
    supervisor: Arc<Supervisor>,
    calib_token: Option<RegistrationToken>,
}

enum DaemonMsg {
    Client {
        request: Request,
        reply: SyncSender<Response>,
    },
    Snapshot {
        reply: SyncSender<DriverSettings>,
    },
    Hold {
        reply: SyncSender<std::result::Result<(), String>>,
    },
    Release {
        reply: SyncSender<()>,
    },
}

pub fn run(session: Session, bound: BoundSocket) -> Result<()> {
    let conn = Connection::connect_to_env()
        .map_err(|err| Error::new(format!("wayland connection: {err}")))?;
    let (globals, event_queue) =
        registry_queue_init(&conn).map_err(|err| Error::new(format!("wayland registry: {err}")))?;
    let qh = event_queue.handle();
    let compositor = CompositorState::bind(&globals, &qh)
        .map_err(|err| Error::new(format!("wl_compositor: {err}")))?;
    let layer_shell = LayerShell::bind(&globals, &qh)
        .map_err(|err| Error::new(format!("wlr-layer-shell: {err}")))?;
    let shm = Shm::bind(&globals, &qh).map_err(|err| Error::new(format!("wl_shm: {err}")))?;
    let pool = SlotPool::new(1024 * 1024, &shm)
        .map_err(|err| Error::new(format!("shared memory: {err}")))?;

    let shutdown = Arc::new(AtomicBool::new(false));
    let auto_enabled = Arc::new(AtomicBool::new(session.auto_enabled()));
    let poll_ms = Arc::new(AtomicU64::new(session.poll_interval_ms()));
    let has_process_rules = Arc::new(AtomicBool::new(session.has_process_rules()));

    let mut event_loop: EventLoop<App> =
        EventLoop::try_new().map_err(|err| Error::new(format!("event loop: {err}")))?;
    let loop_handle = event_loop.handle();

    let mut app = App {
        loop_handle: loop_handle.clone(),
        conn: conn.clone(),
        qh: qh.clone(),
        registry_state: RegistryState::new(&globals),
        output_state: OutputState::new(&globals, &qh),
        compositor,
        layer_shell,
        shm,
        pool,
        borders: Vec::new(),
        suppressed: std::collections::HashSet::new(),
        session,
        cached_image: None,
        cached_path: None,
        image_failed: false,
        delay_token: None,
        quit: false,
        shutdown: Arc::clone(&shutdown),
        auto_enabled: Arc::clone(&auto_enabled),
        poll_ms: Arc::clone(&poll_ms),
        has_process_rules: Arc::clone(&has_process_rules),
        supervisor: Arc::new(Supervisor::new()),
        calib_token: None,
    };

    let (ipc_tx, ipc_rx) = calloop::channel::channel::<DaemonMsg>();
    let (watch_tx, watch_rx) = calloop::channel::channel::<WatchMsg>();
    loop_handle
        .insert_source(ipc_rx, on_ipc)
        .map_err(|err| Error::new(format!("ipc source: {err}")))?;
    loop_handle
        .insert_source(watch_rx, on_watch)
        .map_err(|err| Error::new(format!("watcher source: {err}")))?;

    let signals = Signals::new(&[Signal::SIGINT, Signal::SIGTERM])
        .map_err(|err| Error::new(format!("signals: {err}")))?;
    loop_handle
        .insert_source(signals, |_event, _, app| {
            info!("received a termination signal");
            app.quit = true;
            app.unmap_all();
        })
        .map_err(|err| Error::new(format!("signal source: {err}")))?;

    calloop_wayland_source::WaylandSource::new(conn, event_queue)
        .insert(loop_handle)
        .map_err(|err| Error::new(format!("wayland source: {err}")))?;

    let listener = bound.listener.try_clone()?;
    let ipc_shutdown = Arc::clone(&shutdown);
    let ipc_supervisor = Arc::clone(&app.supervisor);
    let ipc_thread = std::thread::Builder::new()
        .name("aimborder-ipc".into())
        .spawn(move || ipc_loop(listener, ipc_tx, ipc_shutdown, ipc_supervisor))
        .map_err(|err| Error::new(format!("ipc thread: {err}")))?;
    let watch_thread = watcher::spawn(
        WatchControl {
            shutdown: Arc::clone(&app.shutdown),
            auto_enabled: Arc::clone(&app.auto_enabled),
            poll_ms: Arc::clone(&app.poll_ms),
            has_process_rules: Arc::clone(&app.has_process_rules),
        },
        watch_tx,
    );

    info!("aimborder daemon ready");
    while !app.quit {
        event_loop
            .dispatch(None, &mut app)
            .map_err(|err| Error::new(format!("event loop: {err}")))?;
    }
    app.unmap_all();
    let _ = app.conn.flush();
    shutdown.store(true, Ordering::SeqCst);
    app.restore_driver_after_shutdown();
    let _ = ipc_thread.join();
    let _ = watch_thread.join();
    drop(bound);
    Ok(())
}

fn on_ipc(event: calloop::channel::Event<DaemonMsg>, _meta: &mut (), app: &mut App) {
    let calloop::channel::Event::Msg(msg) = event else {
        return;
    };
    match msg {
        DaemonMsg::Client { request, reply } => {
            let outcome = app.session.handle(request);
            let start = outcome.start_driver;
            let _ = reply.send(outcome.response.clone());
            app.apply(outcome);
            if start {
                app.kick_driver();
            }
        }
        DaemonMsg::Snapshot { reply } => {
            let _ = reply.send(app.session.driver_settings());
        }
        DaemonMsg::Hold { reply } => {
            let outcome = app.session.begin_calibration();
            let ok = outcome.response.ok;
            let err = outcome.response.error.clone();
            app.apply(outcome);
            if ok {
                app.arm_calib_watch();
            }
            let _ = reply.send(if ok {
                Ok(())
            } else {
                Err(err.unwrap_or_else(|| "calibration is already running".to_string()))
            });
        }
        DaemonMsg::Release { reply } => {
            app.disarm_calib_watch();
            let outcome = app.session.end_calibration();
            app.apply(outcome);
            let _ = reply.send(());
        }
    }
}

fn on_watch(event: calloop::channel::Event<WatchMsg>, _meta: &mut (), app: &mut App) {
    let calloop::channel::Event::Msg(msg) = event else {
        return;
    };
    match msg {
        WatchMsg::Focused(name) => {
            let changed = app.session.set_focused_output(name);
            if changed
                && app.session.should_map()
                && matches!(app.session.settings().monitor, MonitorTarget::Focused)
            {
                app.sync_outputs();
            }
        }
        WatchMsg::Snapshot(Err(err)) => warn!("auto watcher: {err}"),
        WatchMsg::Snapshot(Ok(observation)) => {
            let outcome = app.session.on_observation(&observation);
            let start = outcome.start_driver;
            app.apply(outcome);
            if start {
                app.kick_driver();
            }
        }
    }
}

fn ipc_loop(
    listener: std::os::unix::net::UnixListener,
    tx: Sender<DaemonMsg>,
    shutdown: Arc<AtomicBool>,
    supervisor: Arc<Supervisor>,
) {
    if let Err(err) = listener.set_nonblocking(true) {
        error!("ipc listen: {err}");
        return;
    }
    while !shutdown.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((mut stream, _)) => {
                let _ = stream.set_nonblocking(false);
                if let Err(err) = ipc::configure_timeouts(&mut stream) {
                    warn!("ipc connection: {err}");
                    continue;
                }
                let response = match ipc::read_request(&mut stream) {
                    Ok(request) => answer_request(&tx, &shutdown, &supervisor, request),
                    Err(err) => Response::fail(err.to_string()),
                };
                let _ = ipc::write_response(&mut stream, &response);
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(30));
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => {
                error!("ipc accept: {err}");
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

fn answer_request(
    tx: &Sender<DaemonMsg>,
    shutdown: &AtomicBool,
    supervisor: &Supervisor,
    request: Request,
) -> Response {
    if shutdown.load(Ordering::SeqCst) {
        return Response::fail("daemon is shutting down");
    }
    match request {
        Request::DriverStart => driver_start(tx, supervisor),
        Request::DriverStop => driver_stop(tx, supervisor),
        Request::DriverCalibrate => driver_calibrate(tx, supervisor),
        Request::DriverRecoil { enabled } => driver_recoil(tx, supervisor, enabled),
        Request::Status => driver_status(tx, supervisor),
        other => forward_client(tx, other),
    }
}

fn driver_start(tx: &Sender<DaemonMsg>, supervisor: &Supervisor) -> Response {
    if supervisor.is_busy() {
        return Response::fail("calibration is in progress");
    }
    let settings = match snapshot(tx) {
        Ok(settings) => settings,
        Err(err) => return Response::fail(err),
    };
    match driver::start_normal(&settings, &|| supervisor.is_busy()) {
        Ok(StartOutcome::Started(child)) => {
            supervisor.track(child);
            supervisor.note_running();
            Response::done("driver started")
        }
        Ok(StartOutcome::AlreadyRunning) => {
            supervisor.note_running();
            Response::done("driver is already running")
        }
        Err(err) => {
            supervisor.set_error(err.to_string());
            Response::fail(err.to_string())
        }
    }
}

fn driver_recoil(tx: &Sender<DaemonMsg>, supervisor: &Supervisor, enabled: bool) -> Response {
    if supervisor.is_busy() {
        return Response::fail("calibration is in progress");
    }
    let settings = match snapshot(tx) {
        Ok(settings) => settings,
        Err(err) => return Response::fail(err),
    };
    match driver::set_recoil(&settings, enabled, &|| supervisor.is_busy()) {
        Ok(update) => {
            if let Some(child) = update.child {
                supervisor.track(child);
                supervisor.note_running();
            }
            Response::done(driver::recoil_message(enabled, update.restarted))
        }
        Err(err) => {
            supervisor.set_error(err.to_string());
            Response::fail(err.to_string())
        }
    }
}

fn driver_stop(tx: &Sender<DaemonMsg>, supervisor: &Supervisor) -> Response {
    let was_busy = supervisor.cancel();
    let settings = match snapshot(tx) {
        Ok(settings) => settings,
        Err(err) => {
            if was_busy {
                let _ = release_border(tx);
            }
            return Response::fail(err);
        }
    };
    let result = driver::stop_driver(&settings);
    supervisor.reap_children();
    if was_busy {
        let _ = release_border(tx);
    }
    match result {
        Ok(message) => Response::done(message),
        Err(err) => Response::fail(err.to_string()),
    }
}

fn driver_calibrate(tx: &Sender<DaemonMsg>, supervisor: &Supervisor) -> Response {
    if supervisor.is_busy() {
        return Response::fail("calibration is already running");
    }
    let settings = match snapshot(tx) {
        Ok(settings) => settings,
        Err(err) => return Response::fail(err),
    };
    let plan = match driver::plan_calibration(&settings) {
        Ok(plan) => plan,
        Err(err) => return Response::fail(err.to_string()),
    };
    if let Err(err) = supervisor.begin(plan.restart_normal) {
        return Response::fail(err.to_string());
    }
    if let Err(err) = hold_border(tx) {
        let _ = supervisor.abort();
        return Response::fail(err);
    }
    match driver::launch_calibration(&settings, &|| supervisor.is_preparing()) {
        Ok(Some(spawned)) => {
            if supervisor.mark_live(spawned.child, spawned.identity) {
                Response::done("Calibration started. The border stays hidden until it finishes.")
            } else {
                let _ = release_border(tx);
                Response::fail("calibration was cancelled")
            }
        }
        Ok(None) => {
            let _ = supervisor.abort();
            let _ = release_border(tx);
            Response::fail("calibration was cancelled")
        }
        Err(err) => {
            let restart = supervisor.abort();
            let _ = release_border(tx);
            if restart {
                restart_normal(&settings, supervisor);
            }
            supervisor.set_error(err.to_string());
            Response::fail(err.to_string())
        }
    }
}

fn driver_status(tx: &Sender<DaemonMsg>, supervisor: &Supervisor) -> Response {
    supervisor.reap_children();
    let mut response = forward_client(tx, Request::Status);
    let settings = snapshot(tx).ok();
    if let Some(status) = response.status.as_mut() {
        status.driver = Some(match &settings {
            Some(settings) => {
                let report =
                    driver::query_live(settings, supervisor.is_busy(), &supervisor.last_error());
                if report.state == "running" || report.state == "calibrating" {
                    supervisor.note_running();
                }
                report
            }
            None => driver::DriverStatus {
                state: "unavailable".into(),
                autostart: false,
                message: "driver status is unavailable".into(),
                recoil: None,
            },
        });
    }
    response
}

fn restart_normal(settings: &DriverSettings, supervisor: &Supervisor) {
    match driver::start_normal(settings, &|| supervisor.is_busy()) {
        Ok(StartOutcome::Started(child)) => {
            supervisor.track(child);
            supervisor.note_running();
        }
        Ok(StartOutcome::AlreadyRunning) => supervisor.note_running(),
        Err(err) => {
            warn!("lightgun driver restart: {err}");
            supervisor.set_error(err.to_string());
        }
    }
}

fn forward_client(tx: &Sender<DaemonMsg>, request: Request) -> Response {
    match call_wayland(tx, |reply| DaemonMsg::Client { request, reply }) {
        Ok(response) => response,
        Err(err) => Response::fail(err),
    }
}

fn snapshot(tx: &Sender<DaemonMsg>) -> std::result::Result<DriverSettings, String> {
    call_wayland(tx, |reply| DaemonMsg::Snapshot { reply })
}

fn hold_border(tx: &Sender<DaemonMsg>) -> std::result::Result<(), String> {
    call_wayland(tx, |reply| DaemonMsg::Hold { reply })?
}

fn release_border(tx: &Sender<DaemonMsg>) -> std::result::Result<(), String> {
    call_wayland(tx, |reply| DaemonMsg::Release { reply })
}

fn call_wayland<T: Send>(
    tx: &Sender<DaemonMsg>,
    build: impl FnOnce(SyncSender<T>) -> DaemonMsg,
) -> std::result::Result<T, String> {
    let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
    if tx.send(build(reply_tx)).is_err() {
        return Err("daemon is shutting down".to_string());
    }
    reply_rx
        .recv_timeout(Duration::from_secs(aimborder::limits::IPC_TIMEOUT_SECS))
        .map_err(|_| "daemon did not answer in time".to_string())
}

impl App {
    fn apply(&mut self, outcome: Outcome) {
        self.sync_watch_flags();
        let map_now = matches!(outcome.effect, Effect::MapNow);
        if outcome.reload_image || map_now || outcome.redraw {
            self.ensure_image(outcome.reload_image);
        }
        match outcome.effect {
            Effect::None => {
                if outcome.redraw || outcome.resync {
                    self.sync_outputs();
                }
            }
            Effect::MapNow => {
                self.suppressed.clear();
                self.cancel_delay();
                self.sync_outputs();
            }
            Effect::MapAfter {
                generation,
                delay_ms,
            } => {
                self.unmap_all();
                self.arm_delay(generation, delay_ms);
            }
            Effect::Unmap => {
                self.cancel_delay();
                self.unmap_all();
            }
            Effect::Quit => {
                self.cancel_delay();
                self.unmap_all();
                self.quit = true;
            }
        }
    }

    fn sync_watch_flags(&self) {
        self.auto_enabled
            .store(self.session.auto_enabled(), Ordering::SeqCst);
        self.poll_ms
            .store(self.session.poll_interval_ms(), Ordering::SeqCst);
        self.has_process_rules
            .store(self.session.has_process_rules(), Ordering::SeqCst);
    }

    fn arm_delay(&mut self, generation: u64, delay_ms: u64) {
        self.cancel_delay();
        let timer = Timer::from_duration(Duration::from_millis(delay_ms));
        match self
            .loop_handle
            .insert_source(timer, move |_deadline, _, app| {
                let outcome = app.session.on_delay_elapsed(generation);
                app.apply(outcome);
                TimeoutAction::Drop
            }) {
            Ok(token) => self.delay_token = Some(token),
            Err(err) => error!("start delay timer: {err}"),
        }
    }

    fn cancel_delay(&mut self) {
        if let Some(token) = self.delay_token.take() {
            self.loop_handle.remove(token);
        }
    }

    fn disarm_calib_watch(&mut self) {
        if let Some(token) = self.calib_token.take() {
            self.loop_handle.remove(token);
        }
    }

    fn arm_calib_watch(&mut self) {
        self.disarm_calib_watch();
        let timer = Timer::from_duration(Duration::from_millis(200));
        match self.loop_handle.insert_source(timer, |_deadline, _, app| {
            match app.supervisor.poll() {
                Poll::Pending => TimeoutAction::ToDuration(Duration::from_millis(200)),
                Poll::Idle => TimeoutAction::Drop,
                Poll::Ended { restart } => {
                    app.disarm_token_only();
                    let outcome = app.session.end_calibration();
                    app.apply(outcome);
                    if restart {
                        app.kick_driver();
                    }
                    TimeoutAction::Drop
                }
            }
        }) {
            Ok(token) => self.calib_token = Some(token),
            Err(err) => error!("calibration timer: {err}"),
        }
    }

    fn disarm_token_only(&mut self) {
        self.calib_token = None;
    }

    fn kick_driver(&self) {
        let settings = self.session.driver_settings();
        let supervisor = Arc::clone(&self.supervisor);
        let _ = std::thread::Builder::new()
            .name("aimborder-driver".into())
            .spawn(move || {
                if supervisor.is_busy() {
                    return;
                }
                match driver::start_normal(&settings, &|| supervisor.is_busy()) {
                    Ok(StartOutcome::Started(child)) => {
                        supervisor.track(child);
                        supervisor.note_running();
                    }
                    Ok(StartOutcome::AlreadyRunning) => supervisor.note_running(),
                    Err(err) => {
                        warn!("lightgun driver auto-start: {err}");
                        supervisor.set_error(err.to_string());
                    }
                }
            });
    }

    fn restore_driver_after_shutdown(&mut self) {
        let Some(restart) = self.supervisor.take_shutdown_restart() else {
            return;
        };
        let settings = self.session.driver_settings();
        if let Err(err) = driver::stop_driver(&settings) {
            warn!("lightgun driver shutdown: {err}");
        }
        self.supervisor.reap_children();
        if restart {
            match driver::start_normal(&settings, &|| false) {
                Ok(StartOutcome::Started(child)) => drop(child),
                Ok(StartOutcome::AlreadyRunning) => {}
                Err(err) => warn!("lightgun driver restart: {err}"),
            }
        }
    }

    fn unmap_all(&mut self) {
        self.borders.clear();
    }

    fn sync_outputs(&mut self) {
        if !self.session.should_map() {
            self.unmap_all();
            return;
        }
        let targets = self.target_outputs();
        let target_ids: Vec<u32> = targets.iter().map(|(id, _)| *id).collect();
        self.borders.retain(|border| {
            target_ids.contains(&border.output_id) && !self.suppressed.contains(&border.output_id)
        });
        for (id, output) in targets {
            if self.suppressed.contains(&id) {
                continue;
            }
            if self.borders.iter().any(|border| border.output_id == id) {
                continue;
            }
            self.create_border(id, output);
        }
        self.draw_all();
    }

    fn target_outputs(&self) -> Vec<(u32, wl_output::WlOutput)> {
        let mut found = Vec::new();
        for output in self.output_state.outputs() {
            let Some(info) = self.output_state.info(&output) else {
                continue;
            };
            found.push((info.id, info.name.clone(), output));
        }
        match &self.session.settings().monitor {
            MonitorTarget::All => found
                .into_iter()
                .map(|(id, _, output)| (id, output))
                .collect(),
            MonitorTarget::Name(name) => found
                .into_iter()
                .filter(|(_, output_name, _)| output_name.as_deref() == Some(name.as_str()))
                .map(|(id, _, output)| (id, output))
                .collect(),
            MonitorTarget::Focused => {
                if let Some(focused) = self.session.focused_output() {
                    return found
                        .into_iter()
                        .filter(|(_, output_name, _)| output_name.as_deref() == Some(focused))
                        .map(|(id, _, output)| (id, output))
                        .collect();
                }
                found
                    .into_iter()
                    .min_by_key(|(id, _, _)| *id)
                    .map(|(id, _, output)| (id, output))
                    .into_iter()
                    .collect()
            }
        }
    }

    fn create_border(&mut self, output_id: u32, output: wl_output::WlOutput) {
        let surface = self.compositor.create_surface(&self.qh);
        let region = self.compositor.wl_compositor().create_region(&self.qh, ());
        surface.set_input_region(Some(&region));
        region.destroy();
        let layer = self.layer_shell.create_layer_surface(
            &self.qh,
            surface,
            Layer::Overlay,
            Some(NAMESPACE),
            Some(&output),
        );
        layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        layer.set_size(0, 0);
        layer.commit();
        let (logical_w, logical_h, scale) = self
            .output_state
            .info(&output)
            .as_ref()
            .map(metrics_from_info)
            .unwrap_or((0, 0, 1));
        self.borders.push(Border {
            output_id,
            output,
            layer,
            logical_w,
            logical_h,
            scale,
            buf_w: 0,
            buf_h: 0,
            buffer: None,
            configured: false,
            sized_by_configure: false,
        });
    }

    fn draw_all(&mut self) {
        let count = self.borders.len();
        for index in 0..count {
            self.draw_border_at(index);
        }
    }

    fn draw_border_at(&mut self, index: usize) {
        let Some(border) = self.borders.get(index) else {
            return;
        };
        // wlr-layer-shell rejects a buffer attached before the first configure.
        // create_border commits with no buffer; configure() draws once it arrives.
        if !border.configured {
            return;
        }
        if border.logical_w == 0 || border.logical_h == 0 {
            return;
        }
        let scale = border.scale.max(1);
        let buf_w = border.logical_w.saturating_mul(scale as u32);
        let buf_h = border.logical_h.saturating_mul(scale as u32);
        if buf_w == 0 || buf_h == 0 || buf_w > MAX_PNG_DIM || buf_h > MAX_PNG_DIM {
            warn!("skipping a {buf_w}x{buf_h} border; the limit is {MAX_PNG_DIM}px");
            return;
        }
        let stride = (buf_w as usize).saturating_mul(4);
        let Some(len) = stride.checked_mul(buf_h as usize) else {
            return;
        };
        if len as u64 > MAX_PNG_DECODED_BYTES {
            warn!("skipping a border that would decode past the memory cap");
            return;
        }
        let mut frame = vec![0_u8; len];
        render::render_argb8888(
            self.session.settings(),
            self.cached_image.as_ref(),
            buf_w,
            buf_h,
            &mut frame,
            ScaleMode::Bilinear,
        );
        if let Err(err) = self.present(index, buf_w, buf_h, scale, &frame) {
            error!("draw: {err}");
        }
    }

    fn present(
        &mut self,
        index: usize,
        buf_w: u32,
        buf_h: u32,
        scale: i32,
        frame: &[u8],
    ) -> Result<()> {
        let surface = self.borders[index].layer.wl_surface().clone();
        surface.set_buffer_scale(scale);
        let reuse = self.borders[index].buf_w == buf_w
            && self.borders[index].buf_h == buf_h
            && self.borders[index].buffer.is_some();
        if reuse {
            let Some(buffer) = self.borders[index].buffer.take() else {
                return Ok(());
            };
            let copied = self.pool.canvas(&buffer).is_some_and(|canvas| {
                let n = frame.len().min(canvas.len());
                canvas[..n].copy_from_slice(&frame[..n]);
                true
            });
            if copied {
                buffer
                    .attach_to(&surface)
                    .map_err(|err| Error::new(format!("attach buffer: {err}")))?;
                surface.damage_buffer(0, 0, buf_w as i32, buf_h as i32);
                self.borders[index].layer.commit();
                self.borders[index].buffer = Some(buffer);
                return Ok(());
            }
        } else {
            self.borders[index].buffer = None;
        }
        let stride = (buf_w as i32).saturating_mul(4);
        let buffer = {
            let (buffer, canvas) = self
                .pool
                .create_buffer(buf_w as i32, buf_h as i32, stride, wl_shm::Format::Argb8888)
                .map_err(|err| Error::new(format!("shm buffer: {err}")))?;
            let n = frame.len().min(canvas.len());
            canvas[..n].copy_from_slice(&frame[..n]);
            buffer
        };
        buffer
            .attach_to(&surface)
            .map_err(|err| Error::new(format!("attach buffer: {err}")))?;
        surface.damage_buffer(0, 0, buf_w as i32, buf_h as i32);
        self.borders[index].layer.commit();
        self.borders[index].buffer = Some(buffer);
        self.borders[index].buf_w = buf_w;
        self.borders[index].buf_h = buf_h;
        Ok(())
    }

    fn ensure_image(&mut self, force: bool) {
        let path = self.session.settings().image_path.clone();
        if path.is_none() {
            self.cached_image = None;
            self.cached_path = None;
            self.image_failed = false;
            return;
        }
        if !force && self.cached_path == path && (self.cached_image.is_some() || self.image_failed)
        {
            return;
        }
        let Some(path) = path else {
            return;
        };
        match image::load_png_file(&path) {
            Ok(decoded) => {
                self.cached_image = Some(decoded);
                self.cached_path = Some(path);
                self.image_failed = false;
            }
            Err(err) => {
                warn!("{err}; drawing the generated border");
                self.cached_image = None;
                self.cached_path = Some(path);
                self.image_failed = true;
            }
        }
    }

    fn output_metrics(&self, output: &wl_output::WlOutput) -> (u32, u32, i32) {
        self.output_state
            .info(output)
            .as_ref()
            .map(metrics_from_info)
            .unwrap_or((0, 0, 1))
    }
}

fn metrics_from_info(info: &OutputInfo) -> (u32, u32, i32) {
    let scale = info.scale_factor.max(1);
    if let Some((width, height)) = info.logical_size {
        return (
            u32::try_from(width).unwrap_or(0),
            u32::try_from(height).unwrap_or(0),
            scale,
        );
    }
    let mode = info
        .modes
        .iter()
        .find(|mode| mode.current)
        .or_else(|| info.modes.first());
    if let Some(mode) = mode {
        let width = (mode.dimensions.0 / scale).max(0);
        let height = (mode.dimensions.1 / scale).max(0);
        (
            u32::try_from(width).unwrap_or(0),
            u32::try_from(height).unwrap_or(0),
            scale,
        )
    } else {
        (0, 0, scale)
    }
}

impl CompositorHandler for App {
    fn scale_factor_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        new_factor: i32,
    ) {
        if let Some(index) = self
            .borders
            .iter()
            .position(|border| border.layer.wl_surface() == surface)
        {
            self.borders[index].scale = new_factor.max(1);
            self.borders[index].buf_w = 0;
            self.draw_border_at(index);
        }
    }

    fn transform_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _new_transform: wl_output::Transform,
    ) {
    }

    fn frame(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _time: u32,
    ) {
    }

    fn surface_enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }

    fn surface_leave(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
        if self.session.should_map() {
            self.sync_outputs();
        }
    }

    fn update_output(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        let (width, height, scale) = self.output_metrics(&output);
        if let Some(border) = self
            .borders
            .iter_mut()
            .find(|border| border.output == output)
        {
            border.scale = scale;
            if !border.sized_by_configure && width > 0 && height > 0 {
                border.logical_w = width;
                border.logical_h = height;
            }
        }
        if self.session.should_map() {
            self.sync_outputs();
        }
    }

    fn output_destroyed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        if let Some(info) = self.output_state.info(&output) {
            self.suppressed.remove(&info.id);
        }
        self.borders.retain(|border| border.output != output);
    }
}

impl LayerShellHandler for App {
    fn closed(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, layer: &LayerSurface) {
        if let Some(index) = self
            .borders
            .iter()
            .position(|border| border.layer.wl_surface() == layer.wl_surface())
        {
            let id = self.borders[index].output_id;
            self.suppressed.insert(id);
            self.borders.remove(index);
            warn!("compositor closed the border on output {id}; leaving it unmapped until the next show");
        }
    }

    fn configure(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _serial: u32,
    ) {
        let Some(index) = self
            .borders
            .iter()
            .position(|border| border.layer.wl_surface() == layer.wl_surface())
        else {
            return;
        };
        let output = self.borders[index].output.clone();
        let (fallback_w, fallback_h, scale) = self.output_metrics(&output);
        if configure.new_size.0 > 0 && configure.new_size.1 > 0 {
            self.borders[index].logical_w = configure.new_size.0;
            self.borders[index].logical_h = configure.new_size.1;
            self.borders[index].sized_by_configure = true;
        } else if fallback_w > 0 && fallback_h > 0 {
            self.borders[index].logical_w = fallback_w;
            self.borders[index].logical_h = fallback_h;
        }
        self.borders[index].scale = scale;
        self.borders[index].configured = true;
        self.draw_border_at(index);
    }
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

delegate_registry!(App);

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState];
}

smithay_client_toolkit::delegate_dispatch2!(App);

wayland_client::delegate_noop!(App: ignore wayland_client::protocol::wl_region::WlRegion);
