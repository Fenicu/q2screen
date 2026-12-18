//! Moonraker JSON-RPC over WebSocket: printer status, files, thumbnails, actions.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, bail};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Map, Value, json};
use tokio::time::{Instant, timeout};
use tokio_tungstenite::{connect_async, tungstenite::Message};

use crate::link::{
    CalInfo, Command, FileEntry, FileMeta, History, JobStat, LAST_THUMB, LIST_THUMB, LastJob, OnUpdate, Printed,
    Receiver, Thumb, Totals, Update,
};
use crate::state::PrinterState;
mod parse;
mod thumbnails;
use parse::*;
pub use thumbnails::decode_png;
use thumbnails::fetch_thumb;

/// Printer objects the screen needs (`null` = all fields).
const OBJECTS: &[&str] = &[
    "webhooks",
    "bed_screws",
    "probe",
    "z_tilt",
    "idle_timeout",
    "print_stats",
    "display_status",
    "extruder",
    "heater_bed",
    "heater_generic chamber",
    "gcode_move",
    "toolhead",
    "exclude_object",
    "output_pin caselight",
    "fan_generic cooling_fan",
    "fan_generic auxiliary_cooling_fan",
    "fan_generic chamber_circulation_fan",
    "filament_switch_sensor filament_switch_sensor",
    // QIDI's PAUSE keeps the nozzle temperature to resume at in this macro's variables
    "gcode_macro RESUME_PRINT",
];

const PING_EVERY: Duration = Duration::from_secs(10);
const DEAD_AFTER: Duration = Duration::from_secs(30);

/// Start the client on its own thread; it reconnects forever.
pub fn spawn(url: String, control: bool, on_update: OnUpdate) {
    std::thread::Builder::new()
        .name("moonraker".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio runtime");
            rt.block_on(async {
                let mut backoff = 1;
                loop {
                    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
                    let (urgent, mut stop) = tokio::sync::mpsc::channel(1);
                    tx.try_send(Command::ListFiles).unwrap();
                    let route = Update::Link(tx, urgent);
                    if let Err(e) = session(&url, control, &mut rx, &mut stop, &on_update, Some(route)).await {
                        log::warn!("moonraker: {e:#}");
                    }
                    for queue in [&mut rx, &mut stop] {
                        queue.close();
                        while let Ok(cmd) = queue.try_recv() {
                            if cmd.is_control() {
                                on_update(cmd.rejected("связь прервана, команда не отправлена"));
                            }
                        }
                    }
                    on_update(Update::State(PrinterState::disconnected()));
                    tokio::time::sleep(Duration::from_secs(backoff)).await;
                    backoff = (backoff * 2).min(10);
                }
            });
        })
        .expect("spawn moonraker thread");
}

/// Connect once, collect status, the file list with thumbnails and (optionally) one file's
/// metadata. For `--snapshot`.
pub async fn fetch_once(url: &str, select: Option<&str>) -> anyhow::Result<Vec<Update>> {
    let (tx, mut rx) = tokio::sync::mpsc::channel(2);
    let (_urgent, mut stop) = tokio::sync::mpsc::channel(1);
    tx.try_send(Command::ListFiles)?;
    if let Some(p) = select {
        tx.try_send(Command::FileMeta(p.to_string()))?;
    }
    let out = Arc::new(Mutex::new(Vec::new()));
    let sink = out.clone();
    let on_update: OnUpdate = Arc::new(move |u| sink.lock().unwrap().push(u));
    timeout(Duration::from_secs(30), session(url, false, &mut rx, &mut stop, &on_update, None))
        .await
        .context("timed out waiting for Moonraker")??;
    let v = std::mem::take(&mut *out.lock().unwrap());
    Ok(v)
}

#[derive(Debug)]
enum Pending {
    Hardware,
    LevelStatus(crate::link::ScriptTag),
    Info,
    Subscribe,
    Files,
    Meta(String),
    /// Slicer estimate and thumbnail for the file being printed.
    JobMeta(String),
    /// Thumbnail for a row of the file list.
    ListThumb(String),
    /// Job history: when each file was last printed.
    History,
    Action(String),
    Resume,
    PrintStart,
    Calibration,
    Totals,
    /// A script the UI waits for (its tag).
    Script(crate::link::ScriptTag),
}

struct Rpc {
    on_update: OnUpdate,
    next_id: u64,
    pending: HashMap<u64, Pending>,
}

impl Drop for Rpc {
    fn drop(&mut self) {
        let lost = "Связь прервана. Результат неизвестен";
        for (_, pending) in self.pending.drain() {
            (self.on_update)(match pending {
                Pending::LevelStatus(tag) | Pending::Script(tag) => {
                    Update::ScriptDone { tag, error: Some(lost.into()) }
                }
                Pending::PrintStart => Update::Fault(format!("Запуск печати: {lost}")),
                Pending::Resume => Update::ResumeFailed(lost.into()),
                Pending::Action(desc) => Update::Fault(format!("{desc}: {lost}")),
                _ => continue,
            });
        }
    }
}

impl Rpc {
    fn request(&mut self, method: &str, params: Value, what: Pending) -> Message {
        self.next_id += 1;
        self.pending.insert(self.next_id, what);
        Message::text(json!({"jsonrpc": "2.0", "method": method, "params": params, "id": self.next_id}).to_string())
    }

    fn metadata(&mut self, path: &str, what: Pending) -> Message {
        self.request("server.files.metadata", json!({"filename": path}), what)
    }
}

fn http_base(ws_url: &str) -> String {
    let base = ws_url.replacen("wss://", "https://", 1).replacen("ws://", "http://", 1);
    base.trim_end_matches('/').trim_end_matches("/websocket").to_string()
}

/// One WebSocket session. In `once` mode it returns when everything queued is answered.
async fn session(
    url: &str,
    control: bool,
    rx: &mut Receiver,
    stop: &mut Receiver,
    on_update: &OnUpdate,
    route: Option<Update>,
) -> anyhow::Result<()> {
    let (ws, _) = timeout(Duration::from_secs(8), connect_async(url)).await??;
    let once = route.is_none();
    if let Some(route) = route {
        on_update(route);
    }

    let (mut tx, mut stream) = ws.split();
    log::info!("connected to {url}");
    let base = http_base(url);

    let mut rpc = Rpc { on_update: on_update.clone(), next_id: 0, pending: HashMap::new() };
    let mut klippy_state = String::new();
    let mut status: Map<String, Value> = Map::new();
    let mut subscribed = false;
    // (file being printed, its slicer estimate); asked for once per file
    let mut job_meta: Option<(String, Option<f64>)> = None;
    // List thumbnails: one metadata request at a time, each file once per session
    let mut thumbs_asked: HashSet<String> = HashSet::new();
    // File whose thumbnail was fetched for the "last print" card
    let mut last_thumb: Option<String> = None;
    let mut thumb_queue: VecDeque<String> = VecDeque::new();
    let mut thumb_busy = false;

    let publish = |status: &Map<String, Value>, klippy: &str, job_meta: &Option<(String, Option<f64>)>| {
        let mut st = PrinterState::from_status(status, klippy);
        if let Some((file, est)) = job_meta
            && *file == st.filename
        {
            st.slicer_estimate = *est;
        }
        on_update(Update::State(st));
    };
    publish(&status, "", &job_meta);
    timeout(Duration::from_secs(3), tx.send(rpc.request("server.info", json!({}), Pending::Info))).await??;

    if once {
        timeout(Duration::from_secs(3), tx.send(rpc.request("machine.proc_stats", json!({}), Pending::Hardware)))
            .await??;
        timeout(Duration::from_secs(3), tx.send(to_request(&mut rpc, Command::QueryCalibration))).await??;
    }
    let mut downloads = tokio::task::JoinSet::new();
    let mut last_seen = Instant::now();
    let mut ping = tokio::time::interval(PING_EVERY);
    ping.tick().await;

    loop {
        if once && subscribed && rpc.pending.is_empty() && rx.is_empty() && thumb_queue.is_empty() {
            return Ok(());
        }
        while downloads.try_join_next().is_some() {}
        if !thumb_busy
            && downloads.len() < 3
            && let Some(path) = thumb_queue.pop_front()
        {
            thumb_busy = true;
            timeout(Duration::from_secs(3), tx.send(rpc.metadata(&path, Pending::ListThumb(path.clone())))).await??;
        }
        tokio::select! {
            biased;
            Some(cmd) = stop.recv() => {
                if control && matches!(cmd, Command::EmergencyStop) {
                    timeout(Duration::from_secs(3), tx.send(to_request(&mut rpc, cmd))).await??;
                    subscribed = false;
                    while let Ok(queued) = rx.try_recv() {
                        if queued.is_control() { on_update(queued.rejected("аварийный останов")); }
                    }
                }
            }
            Some(_) = downloads.join_next(), if !downloads.is_empty() => {}

            m = stream.next() => {
                let msg = match m {
                    Some(m) => m.context("websocket read")?,
                    None => bail!("connection closed"),
                };
                last_seen = Instant::now();
                let text = match msg {
                    Message::Text(t) => t,
                    Message::Close(_) => bail!("server closed the connection"),
                    _ => continue,
                };
                let Ok(v) = serde_json::from_str::<Value>(text.as_str()) else { continue };

                if let Some(id) = v.get("id").and_then(Value::as_u64) {
                    let Some(what) = rpc.pending.remove(&id) else { continue };
                    if let Some(err) = v.get("error") {
                        let msg = err.get("message").and_then(Value::as_str).unwrap_or("ошибка");
                        log::warn!("{what:?} failed: {msg}");
                        match &what {
                            Pending::Subscribe | Pending::Info => bail!("subscription failed: {msg}"),
                            Pending::PrintStart => on_update(Update::Fault(format!("Запуск печати: {msg}"))),
                            Pending::Resume => on_update(Update::ResumeFailed(msg.into())),
                            Pending::Action(desc) => on_update(Update::Fault(format!("{desc}: {}", short(msg)))),
                            Pending::LevelStatus(tag) | Pending::Script(tag) => {
                                on_update(Update::ScriptDone { tag: tag.clone(), error: Some(short(msg)) })
                            }
                            Pending::Meta(path) => on_update(Update::Fault(format!("{path}: {msg}"))),
                            Pending::ListThumb(_) => thumb_busy = false,
                            _ => {}
                        }
                        continue;
                    }
                    let result = v.get("result").cloned().unwrap_or(Value::Null);
                    match what {
                        Pending::Hardware => on_update(Update::Hardware(crate::hardware::Sample::parse(&result))),
                        Pending::LevelStatus(tag) => {
                            let error = if let Some(fields)=result.get("status").and_then(Value::as_object) {
                                merge(&mut status,fields);
                                publish(&status,&klippy_state,&job_meta);
                                None
                            } else {Some("Нет статуса выравнивания".into())};
                            on_update(Update::ScriptDone{tag,error});
                        }
                        Pending::Info => {
                            klippy_state = result.get("klippy_state").and_then(Value::as_str).unwrap_or("").to_string();
                            log::info!("klippy_state: {klippy_state}");
                            if klippy_state == "ready" {
                                timeout(Duration::from_secs(3), tx.send(subscribe(&mut rpc))).await??;
                            } else {
                                publish(&status, &klippy_state, &job_meta);
                                if once { subscribed = true; }
                            }
                        }
                        Pending::Subscribe => {
                            if let Some(s) = result.get("status").and_then(Value::as_object) {
                                status = s.clone();
                            }
                            subscribed = true;
                            publish(&status, &klippy_state, &job_meta);
                            if let Some(m) = want_job_meta(&status, &mut job_meta, &mut rpc) {
                                timeout(Duration::from_secs(3), tx.send(m)).await??;
                            }
                        }
                        Pending::Files => {
                            let files = parse_files(&result);
                            for f in &files {
                                if thumbs_asked.insert(f.path.clone()) {
                                    thumb_queue.push_back(f.path.clone());
                                }
                            }
                            on_update(Update::Files(files));
                        }
                        Pending::Meta(path) => {
                            let mut meta = parse_meta(&path, &result);
                            let (base, on_update) = (base.clone(), on_update.clone());
                            let job = async move {
                                meta.thumb = fetch_thumb(&base, &path, &result, 300, 180).await;
                                on_update(Update::Meta(meta));
                            };
                            if once { job.await } else { downloads.spawn(job); }
                        }
                        Pending::ListThumb(path) => {
                            thumb_busy = false;
                            let (base, on_update) = (base.clone(), on_update.clone());
                            let job = async move {
                                if let Some(t) = fetch_thumb(&base, &path, &result, 150, LIST_THUMB).await {
                                    on_update(Update::FileThumb { path, thumb: t });
                                }
                            };
                            if once { job.await } else { downloads.spawn(job); }
                        }
                        Pending::JobMeta(file) => {
                            let est = result.get("estimated_time").and_then(Value::as_f64);
                            if job_meta.as_ref().is_some_and(|(f, _)| *f == file) {
                                job_meta = Some((file.clone(), est));
                                publish(&status, &klippy_state, &job_meta);
                            }
                            let (base, on_update) = (base.clone(), on_update.clone());
                            let job = async move {
                                if let Some(t) = fetch_thumb(&base, &file, &result, 600, 600).await
                                    && let Ok(update) = tokio::task::spawn_blocking(move || Update::job_thumb(file, t)).await {
                                        on_update(update);
                                }
                            };
                            if once { job.await } else { downloads.spawn(job); }
                        }
                        Pending::History => {
                            let (history, meta) = parse_history(&result);
                            let fetch = history
                                .last
                                .as_ref()
                                .filter(|j| j.exists && last_thumb.as_deref() != Some(j.path.as_str()))
                                .map(|j| j.path.clone())
                                .zip(meta);
                            on_update(Update::History(history));
                            if let Some((path, meta)) = fetch {
                                last_thumb = Some(path.clone());
                                let (base, on_update) = (base.clone(), on_update.clone());
                                let job = async move {
                                    if let Some(t) = fetch_thumb(&base, &path, &meta, 300, LAST_THUMB).await {
                                        on_update(Update::LastThumb { path, thumb: t });
                                    }
                                };
                                if once { job.await } else { downloads.spawn(job); }
                            }
                        }
                        Pending::Resume | Pending::PrintStart => {},
                        Pending::Action(desc) => log::info!("done: {desc}"),
                        Pending::Calibration => on_update(Update::Calibration(parse_calibration(&result))),
                        Pending::Totals => on_update(Update::Totals(parse_totals(&result))),
                        Pending::Script(tag @ crate::link::ScriptTag::Level(crate::level::Action::Tilt)) => {
                            // Confirm applied status after M400, even if the notification is late.
                            let request=rpc.request("printer.objects.query",json!({"objects":{"bed_screws":null,"z_tilt":null,"idle_timeout":null}}),Pending::LevelStatus(tag));
                            timeout(Duration::from_secs(3),tx.send(request)).await??;
                        }
                        Pending::Script(tag) => {
                            log::info!("done: script {tag:?}");
                            on_update(Update::ScriptDone { tag, error: None });
                        }
                    }
                    continue;
                }

                match v.get("method").and_then(Value::as_str).unwrap_or("") {
                    "notify_proc_stat_update" => {
                        if let Some(sample)=v.pointer("/params/0") {
                            on_update(Update::Hardware(crate::hardware::Sample::parse(sample)));
                        }
                    }
                    "notify_status_update" => {
                        if let Some(diff) = v.pointer("/params/0").and_then(Value::as_object) {
                            merge(&mut status, diff);
                            publish(&status, &klippy_state, &job_meta);
                            if let Some(m) = want_job_meta(&status, &mut job_meta, &mut rpc) {
                                timeout(Duration::from_secs(3), tx.send(m)).await??;
                            }
                        }
                    }
                    "notify_klippy_ready" => {
                        subscribed = false;
                        status.clear();
                        klippy_state = "ready".into();
                        timeout(Duration::from_secs(3), tx.send(subscribe(&mut rpc))).await??;
                    }
                    "notify_klippy_shutdown" => {
                        subscribed = false;
                        klippy_state = "shutdown".into();
                        status.remove("webhooks");
                        publish(&status, &klippy_state, &job_meta);
                    }
                    "notify_klippy_disconnected" => {
                        subscribed = false;
                        klippy_state = "disconnected".into();
                        status.clear();
                        publish(&status, &klippy_state, &job_meta);
                    }
                    "notify_filelist_changed" => {
                        timeout(Duration::from_secs(3), tx.send(rpc.request("server.files.list", json!({"root": "gcodes"}), Pending::Files))).await??;
                    }
                    "notify_gcode_response" => {
                        if let Some(line) = v.pointer("/params/0").and_then(Value::as_str) {
                            on_update(Update::GcodeResponse(line.to_string()));
                        }
                    }
                    "notify_history_changed" => {
                        timeout(Duration::from_secs(3), tx.send(history_request(&mut rpc))).await??;
                    }
                    _ => {}
                }
            }
            cmd = rx.recv() => {
                let Some(cmd) = cmd else { bail!("command channel closed") };
                if cmd.is_control() {
                    let st = PrinterState::from_status(&status, &klippy_state);
                    let recovery = matches!(cmd, Command::FirmwareRestart | Command::KlipperRestart);
                    let starting = rpc.pending.values().any(|op| matches!(op, Pending::PrintStart));
                    let incompatible = starting && matches!(cmd, Command::Gcode(_) | Command::Script {..} | Command::PrintStart(_));
                    if !control || incompatible || (!subscribed && !recovery) || !cmd.allowed(&st) {
                        on_update(cmd.rejected(if !control { "только просмотр" } else { "состояние принтера изменилось" }));
                        continue;
                    }
                }
                log::info!("send: {}", cmd.describe());
                let with_history = matches!(cmd, Command::ListFiles | Command::Stats);
                timeout(Duration::from_secs(3), tx.send(to_request(&mut rpc, cmd))).await??;
                if with_history {
                    timeout(Duration::from_secs(3), tx.send(history_request(&mut rpc))).await??;
                }
            }
            _ = ping.tick() => {
                if last_seen.elapsed() > DEAD_AFTER {
                    bail!("no data from Moonraker for {}s", DEAD_AFTER.as_secs());
                }
                timeout(Duration::from_secs(3), tx.send(Message::Ping(Vec::new().into()))).await??;
            }
        }
    }
}

/// When a new file starts printing, ask once for its slicer estimate and thumbnail.
fn want_job_meta(
    status: &Map<String, Value>,
    job_meta: &mut Option<(String, Option<f64>)>,
    rpc: &mut Rpc,
) -> Option<Message> {
    let file = status.get("print_stats")?.get("filename")?.as_str()?;
    if file.is_empty() || job_meta.as_ref().is_some_and(|(f, _)| f == file) {
        return None;
    }
    *job_meta = Some((file.to_string(), None));
    Some(rpc.metadata(file, Pending::JobMeta(file.to_string())))
}

fn history_request(rpc: &mut Rpc) -> Message {
    rpc.request("server.history.list", json!({"limit": 500, "order": "desc"}), Pending::History)
}

fn subscribe(rpc: &mut Rpc) -> Message {
    let objects: Map<String, Value> = OBJECTS.iter().map(|o| (o.to_string(), Value::Null)).collect();
    rpc.request("printer.objects.subscribe", json!({"objects": objects}), Pending::Subscribe)
}

fn to_request(rpc: &mut Rpc, cmd: Command) -> Message {
    let desc = cmd.describe();
    let gcode = |rpc: &mut Rpc, script: String, desc: String| {
        rpc.request("printer.gcode.script", json!({"script": script}), Pending::Action(desc))
    };
    match cmd {
        Command::Gcode(s) => gcode(rpc, s, desc),
        Command::Script { tag, script } => {
            rpc.request("printer.gcode.script", json!({"script": script}), Pending::Script(tag))
        }
        Command::ZAdjust(d) => gcode(rpc, format!("SET_GCODE_OFFSET Z_ADJUST={d:+.3} MOVE=1"), desc),
        Command::ExcludeObject(name) => gcode(rpc, format!("EXCLUDE_OBJECT NAME={name}"), desc),
        Command::SetTemp { heater, value } => {
            gcode(rpc, crate::link::set_temp_gcode(&heater, value).unwrap_or_default(), desc)
        }
        Command::SetLight(on) => gcode(rpc, format!("SET_PIN PIN=caselight VALUE={}", on as u8), desc),
        Command::SetFan { fan, speed } => {
            let script = crate::link::fan_object(&fan)
                .map(|f| format!("SET_FAN_SPEED FAN={f} SPEED={:.2}", speed.clamp(0.0, 1.0)))
                .unwrap_or_default();
            gcode(rpc, script, desc)
        }
        Command::SpeedFactor(p) => gcode(rpc, format!("M220 S{}", p.clamp(10, 300)), desc),
        Command::FlowFactor(p) => gcode(rpc, format!("M221 S{}", p.clamp(50, 150)), desc),
        Command::ZReset => gcode(rpc, "SET_GCODE_OFFSET Z=0 MOVE=1".into(), desc),
        Command::ClearJob => gcode(rpc, "SDCARD_RESET_FILE".into(), desc),
        Command::PrintStart(p) => rpc.request("printer.print.start", json!({"filename": p}), Pending::PrintStart),
        Command::Pause => rpc.request("printer.print.pause", json!({}), Pending::Action(desc)),
        Command::Resume => rpc.request("printer.print.resume", json!({}), Pending::Resume),
        Command::Cancel => rpc.request("printer.print.cancel", json!({}), Pending::Action(desc)),
        Command::EmergencyStop => rpc.request("printer.emergency_stop", json!({}), Pending::Action(desc)),
        Command::FirmwareRestart => rpc.request("printer.firmware_restart", json!({}), Pending::Action(desc)),
        Command::KlipperRestart => rpc.request("printer.restart", json!({}), Pending::Action(desc)),
        Command::ListFiles => rpc.request("server.files.list", json!({"root": "gcodes"}), Pending::Files),
        Command::FileMeta(p) => rpc.metadata(&p.clone(), Pending::Meta(p)),
        Command::QueryCalibration => rpc.request(
            "printer.objects.query",
            json!({"objects": {"configfile": ["settings", "save_config_pending_items"], "bed_mesh": ["profile_name", "profiles"]}}),
            Pending::Calibration,
        ),
        Command::Stats => rpc.request("server.history.totals", json!({}), Pending::Totals),
    }
}

/// First line of a Klipper error, without the "!! " prefix.
fn short(msg: &str) -> String {
    msg.lines().next().unwrap_or(msg).trim_start_matches("!! ").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lost_session_fails_every_pending_operation() {
        let out = Arc::new(Mutex::new(Vec::new()));
        let log = out.clone();
        let mut rpc =
            Rpc { next_id: 0, pending: HashMap::new(), on_update: Arc::new(move |u| log.lock().unwrap().push(u)) };
        let _ = to_request(&mut rpc, Command::Resume);
        let _ = to_request(
            &mut rpc,
            Command::Script { tag: crate::link::ScriptTag::Busy("test".into()), script: "test".into() },
        );
        drop(rpc);
        let updates = out.lock().unwrap();
        assert_eq!(updates.len(), 2);
        assert!(updates.iter().any(|u| matches!(u, Update::ScriptDone { error: Some(_), .. })));
        assert!(updates.iter().any(|u| matches!(u, Update::ResumeFailed(_))));
    }
    #[test]
    fn controls_require_current_print_state() {
        let cmd = Command::PrintStart("test".into());
        assert!(!cmd.allowed(&PrinterState::disconnected()));
        assert!(!cmd.allowed(&crate::mock::state("printing")));
        assert!(!cmd.allowed(&crate::mock::state("paused")));
        assert!(cmd.allowed(&crate::mock::state("idle")));
        assert!(!Command::Resume.allowed(&crate::mock::state("idle")));
        assert!(Command::Resume.allowed(&crate::mock::state("paused")));
    }
}

#[cfg(test)]
mod transport_tests {
    use super::*;
    use tokio::net::TcpListener;

    // The local HTTP server deliberately never answers the selected thumbnail request.
    // The WebSocket must still receive the emergency stop before HTTP times out.
    #[tokio::test]
    async fn stop_is_independent_of_http_and_old_session_cannot_replay() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/websocket", listener.local_addr().unwrap());
        let (normal, mut rx) = tokio::sync::mpsc::channel(16);
        let (urgent, mut stop) = tokio::sync::mpsc::channel(1);
        let route = Update::Link(normal.clone(), urgent.clone());
        let callback: OnUpdate = Arc::new(|_| {});
        let client = tokio::spawn(async move { session(&url, true, &mut rx, &mut stop, &callback, Some(route)).await });
        let server = async {
            let (socket, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(socket).await.unwrap();
            let read = |msg: Message| serde_json::from_str::<Value>(msg.to_text().unwrap()).unwrap();
            let info = read(ws.next().await.unwrap().unwrap());
            assert_eq!(info["method"], "server.info");
            ws.send(Message::text(json!({"id":info["id"],"result":{"klippy_state":"ready"}}).to_string()))
                .await
                .unwrap();
            let sub = read(ws.next().await.unwrap().unwrap());
            assert_eq!(sub["method"], "printer.objects.subscribe");
            ws.send(Message::text(
                json!({"id":sub["id"],"result":{"status":{"print_stats":{"state":"standby"}}}}).to_string(),
            ))
            .await
            .unwrap();
            normal.try_send(Command::FileMeta("test.gcode".into())).unwrap();
            let meta = read(ws.next().await.unwrap().unwrap());
            ws.send(Message::text(
                json!({"id":meta["id"],"result":{"thumbnails":[{"width":48,"relative_path":"thumb.png"}]}}).to_string(),
            ))
            .await
            .unwrap();
            let (_http, _) = listener.accept().await.unwrap();
            urgent.try_send(Command::EmergencyStop).unwrap();
            let request = read(ws.next().await.unwrap().unwrap());
            assert_eq!(request["method"], "printer.emergency_stop");
            ws.close(None).await.unwrap();
        };
        timeout(Duration::from_secs(3), server).await.unwrap();
        assert!(client.await.unwrap().is_err());
        assert!(normal.try_send(Command::PrintStart("test.gcode".into())).is_err());
    }
}
