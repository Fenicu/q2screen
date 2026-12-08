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
    Receiver, Sender, Thumb, Totals, Update,
};
use crate::state::PrinterState;

/// Printer objects the screen needs (`null` = all fields).
const OBJECTS: &[&str] = &[
    "webhooks",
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
pub fn spawn(url: String, control: bool, on_update: OnUpdate) -> Sender {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    std::thread::Builder::new()
        .name("moonraker".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("tokio runtime");
            rt.block_on(async {
                let mut backoff = 1;
                loop {
                    if let Err(e) = session(&url, control, &mut rx, &on_update, false).await {
                        log::warn!("moonraker: {e:#}");
                    }
                    on_update(Update::State(PrinterState::disconnected()));
                    tokio::time::sleep(Duration::from_secs(backoff)).await;
                    backoff = (backoff * 2).min(10);
                }
            });
        })
        .expect("spawn moonraker thread");
    tx
}

/// Connect once, collect status, the file list with thumbnails and (optionally) one file's
/// metadata. For `--snapshot`.
pub async fn fetch_once(url: &str, select: Option<&str>) -> anyhow::Result<Vec<Update>> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    tx.send(Command::ListFiles)?;
    if let Some(p) = select {
        tx.send(Command::FileMeta(p.to_string()))?;
    }
    let out = Arc::new(Mutex::new(Vec::new()));
    let sink = out.clone();
    let on_update: OnUpdate = Arc::new(move |u| sink.lock().unwrap().push(u));
    timeout(Duration::from_secs(30), session(url, false, &mut rx, &on_update, true))
        .await
        .context("timed out waiting for Moonraker")??;
    let v = std::mem::take(&mut *out.lock().unwrap());
    Ok(v)
}

#[derive(Debug)]
enum Pending {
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
    Calibration,
    Totals,
    /// A script the UI waits for (its tag).
    Script(String),
}

struct Rpc {
    next_id: u64,
    pending: HashMap<u64, Pending>,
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
    let base = ws_url
        .replacen("wss://", "https://", 1)
        .replacen("ws://", "http://", 1);
    base.trim_end_matches('/').trim_end_matches("/websocket").to_string()
}

/// One WebSocket session. In `once` mode it returns when everything queued is answered.
async fn session(
    url: &str,
    control: bool,
    rx: &mut Receiver,
    on_update: &OnUpdate,
    once: bool,
) -> anyhow::Result<()> {
    let (ws, _) = connect_async(url).await.with_context(|| format!("connect {url}"))?;
    let (mut tx, mut stream) = ws.split();
    log::info!("connected to {url}");
    let base = http_base(url);

    let mut rpc = Rpc { next_id: 0, pending: HashMap::new() };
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
        if let Some((file, est)) = job_meta {
            if *file == st.filename {
                st.slicer_estimate = *est;
            }
        }
        on_update(Update::State(st));
    };
    publish(&status, "", &job_meta);
    tx.send(rpc.request("server.info", json!({}), Pending::Info)).await?;

    let mut last_seen = Instant::now();
    let mut ping = tokio::time::interval(PING_EVERY);
    ping.tick().await;

    loop {
        if once && subscribed && rpc.pending.is_empty() && rx.is_empty() && thumb_queue.is_empty() {
            return Ok(());
        }
        if !thumb_busy {
            if let Some(path) = thumb_queue.pop_front() {
                thumb_busy = true;
                tx.send(rpc.metadata(&path, Pending::ListThumb(path.clone()))).await?;
            }
        }
        tokio::select! {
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
                            Pending::Action(desc) => on_update(Update::Toast(format!("{desc}: {}", short(msg)))),
                            Pending::Script(tag) => {
                                on_update(Update::ScriptDone { tag: tag.clone(), error: Some(short(msg)) })
                            }
                            Pending::ListThumb(_) => thumb_busy = false,
                            _ => {}
                        }
                        continue;
                    }
                    let result = v.get("result").cloned().unwrap_or(Value::Null);
                    match what {
                        Pending::Info => {
                            klippy_state = result.get("klippy_state").and_then(Value::as_str).unwrap_or("").to_string();
                            log::info!("klippy_state: {klippy_state}");
                            if klippy_state == "ready" {
                                tx.send(subscribe(&mut rpc)).await?;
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
                                tx.send(m).await?;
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
                            meta.thumb = fetch_thumb(&base, &path, &result, 300).await;
                            on_update(Update::Meta(meta));
                        }
                        Pending::ListThumb(path) => {
                            thumb_busy = false;
                            let (base, on_update) = (base.clone(), on_update.clone());
                            let job = async move {
                                if let Some(t) = fetch_thumb(&base, &path, &result, 150).await {
                                    on_update(Update::FileThumb { path, thumb: t.shrink(LIST_THUMB) });
                                }
                            };
                            if once { job.await } else { tokio::spawn(job); }
                        }
                        Pending::JobMeta(file) => {
                            let est = result.get("estimated_time").and_then(Value::as_f64);
                            if job_meta.as_ref().is_some_and(|(f, _)| *f == file) {
                                job_meta = Some((file.clone(), est));
                                publish(&status, &klippy_state, &job_meta);
                            }
                            let (base, on_update) = (base.clone(), on_update.clone());
                            let job = async move {
                                if let Some(t) = fetch_thumb(&base, &file, &result, 600).await {
                                    on_update(Update::JobThumb { file, thumb: t });
                                }
                            };
                            if once { job.await } else { tokio::spawn(job); }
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
                                    if let Some(t) = fetch_thumb(&base, &path, &meta, 300).await {
                                        on_update(Update::LastThumb { path, thumb: t.shrink(LAST_THUMB) });
                                    }
                                };
                                if once { job.await } else { tokio::spawn(job); }
                            }
                        }
                        Pending::Action(desc) => log::info!("done: {desc}"),
                        Pending::Calibration => on_update(Update::Calibration(parse_calibration(&result))),
                        Pending::Totals => on_update(Update::Totals(parse_totals(&result))),
                        Pending::Script(tag) => {
                            log::info!("done: script {tag}");
                            on_update(Update::ScriptDone { tag, error: None });
                        }
                    }
                    continue;
                }

                match v.get("method").and_then(Value::as_str).unwrap_or("") {
                    "notify_status_update" => {
                        if let Some(diff) = v.pointer("/params/0").and_then(Value::as_object) {
                            merge(&mut status, diff);
                            publish(&status, &klippy_state, &job_meta);
                            if let Some(m) = want_job_meta(&status, &mut job_meta, &mut rpc) {
                                tx.send(m).await?;
                            }
                        }
                    }
                    "notify_klippy_ready" => {
                        klippy_state = "ready".into();
                        tx.send(subscribe(&mut rpc)).await?;
                    }
                    "notify_klippy_shutdown" => {
                        klippy_state = "shutdown".into();
                        status.remove("webhooks");
                        publish(&status, &klippy_state, &job_meta);
                    }
                    "notify_klippy_disconnected" => {
                        klippy_state = "disconnected".into();
                        status.clear();
                        publish(&status, &klippy_state, &job_meta);
                    }
                    "notify_filelist_changed" => {
                        tx.send(rpc.request("server.files.list", json!({"root": "gcodes"}), Pending::Files)).await?;
                    }
                    "notify_gcode_response" => {
                        if let Some(line) = v.pointer("/params/0").and_then(Value::as_str) {
                            on_update(Update::GcodeResponse(line.to_string()));
                        }
                    }
                    "notify_history_changed" => {
                        tx.send(history_request(&mut rpc)).await?;
                    }
                    _ => {}
                }
            }
            cmd = rx.recv() => {
                let Some(cmd) = cmd else { bail!("command channel closed") };
                if cmd.is_control() && !control {
                    log::info!("view-only, not sent: {}", cmd.describe());
                    on_update(Update::Toast(format!("Только просмотр: {}", cmd.describe())));
                    if let Command::Script { tag, .. } = cmd {
                        on_update(Update::ScriptDone { tag, error: Some("только просмотр".into()) });
                    }
                    continue;
                }
                log::info!("send: {}", cmd.describe());
                let with_history = matches!(cmd, Command::ListFiles | Command::Stats);
                tx.send(to_request(&mut rpc, cmd)).await?;
                if with_history {
                    tx.send(history_request(&mut rpc)).await?;
                }
            }
            _ = ping.tick() => {
                if last_seen.elapsed() > DEAD_AFTER {
                    bail!("no data from Moonraker for {}s", DEAD_AFTER.as_secs());
                }
                tx.send(Message::Ping(Vec::new().into())).await?;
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

/// `server.history.list` (newest job first) → when each file was last printed, the newest
/// finished job, and that job's file metadata (it lists the thumbnails).
fn parse_history(result: &Value) -> (History, Option<Value>) {
    let mut history = History::default();
    let mut last_meta = None;
    let jobs = result.get("jobs").and_then(Value::as_array).into_iter().flatten();
    for (rank, job) in jobs.enumerate() {
        let Some(file) = job.get("filename").and_then(Value::as_str) else { continue };
        let num = |k: &str| job.get(k).and_then(Value::as_f64).unwrap_or(0.0);
        history.printed.entry(file.to_string()).or_insert(Printed { rank, start: num("start_time") });
        let status = job.get("status").and_then(Value::as_str).unwrap_or("");
        let meta = job.get("metadata");
        let meta_num = |k: &str| meta.and_then(|m| m.get(k)).and_then(Value::as_f64).filter(|v| *v > 0.0);
        let fraction = meta_num("filament_total").map(|total| (num("filament_used") / total).clamp(0.0, 1.0));
        let grams = meta_num("filament_weight_total").zip(fraction).map(|(w, f)| w * f);
        history.jobs.push(JobStat {
            path: file.to_string(),
            status: status.to_string(),
            start: num("start_time"),
            print_duration: num("print_duration"),
            filament_mm: num("filament_used"),
            grams,
            fraction,
        });
        if history.last.is_none() && status != "in_progress" {
            history.last = Some(LastJob {
                path: file.to_string(),
                status: status.to_string(),
                end_time: num("end_time"),
                print_duration: num("print_duration"),
                filament_mm: num("filament_used"),
                exists: job.get("exists").and_then(Value::as_bool).unwrap_or(false),
            });
            last_meta = job.get("metadata").cloned();
        }
    }
    (history, last_meta)
}

/// `printer.objects.query` of configfile and bed_mesh → what the printer is calibrated with.
fn parse_calibration(result: &Value) -> CalInfo {
    let status = result.get("status");
    let cf = status.and_then(|s| s.get("configfile"));
    let settings = cf.and_then(|c| c.get("settings"));
    let opt = |sec: &str, key: &str| settings.and_then(|s| s.get(sec)).and_then(|s| s.get(key));
    let num = |sec: &str, key: &str| opt(sec, key).and_then(Value::as_f64);
    let pid = |sec: &str| {
        (opt(sec, "control").and_then(Value::as_str) == Some("pid"))
            .then(|| Some([num(sec, "pid_kp")?, num(sec, "pid_ki")?, num(sec, "pid_kd")?]))
            .flatten()
    };
    let shaper = |axis: &str| {
        let t = opt("input_shaper", &format!("shaper_type_{axis}"))
            .or_else(|| opt("input_shaper", "shaper_type"))
            .and_then(Value::as_str)?;
        Some((t.to_string(), num("input_shaper", &format!("shaper_freq_{axis}"))?))
    };
    let bm = status.and_then(|s| s.get("bed_mesh"));
    let profiles = bm.and_then(|b| b.get("profiles")).and_then(Value::as_object);
    let active = bm.and_then(|b| b.get("profile_name")).and_then(Value::as_str).unwrap_or("");
    // QIDI's G29 calibrates the whole bed into "kamp"; "default" is the last print's adaptive mesh
    let name = ["kamp", active, "default"]
        .into_iter()
        .find(|n| !n.is_empty() && profiles.is_some_and(|p| p.contains_key(*n)))
        .map(str::to_string)
        .or_else(|| profiles.and_then(|p| p.keys().next().cloned()))
        .unwrap_or_default();
    let mesh = profiles
        .and_then(|p| p.get(&name))
        .and_then(|p| p.get("points"))
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|r| r.as_array().map(|r| r.iter().filter_map(Value::as_f64).collect::<Vec<_>>()))
                .filter(|r| !r.is_empty())
                .collect()
        })
        .unwrap_or_default();
    CalInfo {
        pid_nozzle: pid("extruder"),
        pid_bed: pid("heater_bed"),
        shaper_x: shaper("x"),
        shaper_y: shaper("y"),
        mesh_name: name,
        mesh,
        // Every print leaves its adaptive mesh unsaved; only PID and shaper results count here
        save_pending: cf
            .and_then(|c| c.get("save_config_pending_items"))
            .and_then(Value::as_object)
            .is_some_and(|items| items.keys().any(|k| ["extruder", "heater_bed", "input_shaper"].contains(&k.as_str()))),
    }
}

fn parse_totals(result: &Value) -> Totals {
    let t = result.get("job_totals");
    let num = |k: &str| t.and_then(|t| t.get(k)).and_then(Value::as_f64).unwrap_or(0.0);
    Totals {
        jobs: num("total_jobs") as u64,
        print_time: num("total_print_time"),
        filament_mm: num("total_filament_used"),
        longest_print: num("longest_print"),
    }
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
        Command::PrintStart(p) => rpc.request("printer.print.start", json!({"filename": p}), Pending::Action(desc)),
        Command::Pause => rpc.request("printer.print.pause", json!({}), Pending::Action(desc)),
        Command::Resume => rpc.request("printer.print.resume", json!({}), Pending::Action(desc)),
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

fn parse_files(result: &Value) -> Vec<FileEntry> {
    let mut files: Vec<FileEntry> = result
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| {
            let path = f.get("path")?.as_str()?.to_string();
            let lower = path.to_lowercase();
            if !lower.ends_with(".gcode") || path.split('/').any(|seg| seg.starts_with('.')) {
                return None;
            }
            Some(FileEntry {
                path,
                modified: f.get("modified").and_then(Value::as_f64).unwrap_or(0.0),
                size: f.get("size").and_then(Value::as_u64).unwrap_or(0),
            })
        })
        .collect();
    files.sort_by(|a, b| b.modified.total_cmp(&a.modified));
    files
}

fn parse_meta(path: &str, m: &Value) -> FileMeta {
    let num = |k: &str| m.get(k).and_then(Value::as_f64);
    FileMeta {
        path: path.to_string(),
        estimated_time: num("estimated_time"),
        filament_g: num("filament_weight_total"),
        layer_height: num("layer_height"),
        filament_type: m.get("filament_type").and_then(Value::as_str).map(str::to_string),
        thumb: None,
    }
}

/// Download and decode the largest thumbnail up to `max_width` that Moonraker knows for a file.
async fn fetch_thumb(base: &str, path: &str, meta: &Value, max_width: u64) -> Option<Thumb> {
    let list = meta.get("thumbnails")?.as_array()?;
    let width = |t: &Value| t.get("width").and_then(Value::as_u64).unwrap_or(0);
    let best = list
        .iter()
        .filter(|t| width(t) <= max_width)
        .max_by_key(|t| width(t))
        .or_else(|| list.iter().min_by_key(|t| width(t)))?;
    let rel = best.get("relative_path")?.as_str()?;
    let dir = path.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    let full = if dir.is_empty() { rel.to_string() } else { format!("{dir}/{rel}") };
    let url = format!("{base}/server/files/gcodes/{}", encode_path(&full));
    let res = tokio::task::spawn_blocking(move || -> anyhow::Result<Thumb> {
        let bytes = ureq::get(&url).call()?.body_mut().read_to_vec()?;
        decode_png(&bytes)
    })
    .await
    .ok()?;
    match res {
        Ok(t) => Some(t),
        Err(e) => {
            log::warn!("thumbnail for {path}: {e:#}");
            None
        }
    }
}

pub fn decode_png(bytes: &[u8]) -> anyhow::Result<Thumb> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info()?;
    let mut buf = vec![0; reader.output_buffer_size().context("png too large")?];
    let info = reader.next_frame(&mut buf)?;
    let px = &buf[..info.buffer_size()];
    let rgba: Vec<u8> = match info.color_type {
        png::ColorType::Rgba => px.to_vec(),
        png::ColorType::Rgb => px.chunks_exact(3).flat_map(|c| [c[0], c[1], c[2], 255]).collect(),
        png::ColorType::GrayscaleAlpha => px.chunks_exact(2).flat_map(|c| [c[0], c[0], c[0], c[1]]).collect(),
        png::ColorType::Grayscale => px.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        other => bail!("unsupported png color type {other:?}"),
    };
    Ok(Thumb { width: info.width, height: info.height, rgba })
}

/// Percent-encode each path segment (spaces, Cyrillic, ...), keeping '/'.
fn encode_path(path: &str) -> String {
    let mut out = String::new();
    for b in path.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Moonraker sends only changed fields; merge them per object.
fn merge(status: &mut Map<String, Value>, diff: &Map<String, Value>) {
    for (name, fields) in diff {
        match (status.get_mut(name), fields.as_object()) {
            (Some(Value::Object(cur)), Some(new)) => {
                for (k, v) in new {
                    cur.insert(k.clone(), v.clone());
                }
            }
            _ => {
                status.insert(name.clone(), fields.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_keeps_job_order_and_skips_the_running_job() {
        let result = json!({"jobs": [
            {"filename": "now.gcode", "status": "in_progress", "start_time": 5.0},
            {"filename": "a.gcode", "status": "completed", "start_time": 1.0, "end_time": 2.0,
             "print_duration": 60.0, "filament_used": 1500.0, "exists": true,
             "metadata": {"thumbnails": [{"width": 32, "relative_path": ".thumbs/a-32x32.png"}]}},
            {"filename": "b.gcode", "status": "cancelled", "start_time": 9.0},
            {"filename": "a.gcode", "status": "completed", "start_time": 0.5},
        ]});
        let (h, meta) = parse_history(&result);
        let last = h.last.unwrap();
        assert_eq!((last.path.as_str(), last.status.as_str(), last.exists), ("a.gcode", "completed", true));
        assert!(meta.unwrap().get("thumbnails").is_some());
        assert_eq!(h.printed["now.gcode"].rank, 0);
        assert_eq!(h.printed["a.gcode"], Printed { rank: 1, start: 1.0 });
        assert_eq!(h.printed["b.gcode"].rank, 2);
        assert_eq!(h.jobs.len(), 4);
    }

    #[test]
    fn calibration_from_config_and_mesh() {
        let result = json!({"status": {
            "configfile": {"save_config_pending_items": {"bed_mesh default": {}, "input_shaper": {}}, "settings": {
                "extruder": {"control": "pid", "pid_kp": 33.555, "pid_ki": 4.76, "pid_kd": 59.141},
                "heater_bed": {"control": "pid", "pid_kp": 71.2, "pid_ki": 1.2, "pid_kd": 1041.7},
                "input_shaper": {"shaper_type_x": "2hump_ei", "shaper_freq_x": 80.0,
                                 "shaper_type_y": "mzv", "shaper_freq_y": 52.5}}},
            "bed_mesh": {"profile_name": "default", "profiles": {
                "default": {"points": [[0.0, 0.1], [0.2, 0.3]]},
                "kamp": {"points": [[-0.1, 0.0], [0.1, 0.2]]}}}}});
        let c = parse_calibration(&result);
        assert_eq!(c.pid_nozzle, Some([33.555, 4.76, 59.141]));
        assert_eq!(c.shaper_y, Some(("mzv".to_string(), 52.5)));
        assert_eq!(c.mesh_name, "kamp");
        assert_eq!(c.mesh, vec![vec![-0.1, 0.0], vec![0.1, 0.2]]);
        assert!(c.save_pending);
    }
}
