//! `--mock <printing|paused|idle|offline>`: a fake printer and network for UI work
//! without touching real hardware. Thumbnails are real ones from the user's printer.

use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::link::{Command, FileEntry, FileMeta, History, LIST_THUMB, LastJob, OnUpdate, Printed, Sender, Thumb, Update};
use crate::net::{Iface, NetCommand, NetInfo, WifiNet};
use crate::state::{ObjectInfo, PrinterState};

struct DemoFile {
    path: &'static str,
    ago_secs: f64,
    size: u64,
    estimate: f64,
    grams: f64,
    png: Option<&'static [u8]>,
}

const FILES: &[DemoFile] = &[
    DemoFile {
        path: "esp32_bmp280_case_ABS.gcode",
        ago_secs: 600.0,
        size: 4_034_142,
        estimate: 4496.0,
        grams: 26.9,
        png: Some(include_bytes!("../assets/mock/esp32_bmp280_case_ABS.png")),
    },
    DemoFile {
        path: "headboard_pocket_shelf_ABS_x2.gcode",
        ago_secs: 7_200.0,
        size: 9_876_523,
        estimate: 31754.0,
        grams: 204.2,
        png: Some(include_bytes!("../assets/mock/headboard_pocket_shelf_ABS_x2.png")),
    },
    DemoFile {
        path: "Tampons Pads_ABS_11h45m.gcode",
        ago_secs: 300_000.0,
        size: 6_581_534,
        estimate: 42301.0,
        grams: 172.2,
        png: Some(include_bytes!("../assets/mock/Tampons_Pads_ABS_11h45m.png")),
    },
    DemoFile {
        path: "Zero_two_diadem_ABS_3h10m.gcode",
        ago_secs: 900_000.0,
        size: 19_006_733,
        estimate: 11385.0,
        grams: 18.4,
        png: Some(include_bytes!("../assets/mock/Zero_two_diadem_ABS_3h10m.png")),
    },
    DemoFile {
        path: "calibration/flow_cube_0.2.gcode",
        ago_secs: 3_200_000.0,
        size: 402_133,
        estimate: 1260.0,
        grams: 4.1,
        png: None,
    },
];

fn demo(path: &str) -> Option<&'static DemoFile> {
    FILES.iter().find(|f| f.path == path)
}

fn thumb(path: &str) -> Option<Thumb> {
    demo(path)?.png.and_then(|b| crate::moonraker::decode_png(b).ok())
}

pub fn state(scenario: &str) -> PrinterState {
    let mut st = PrinterState {
        connected: scenario != "offline",
        klippy_state: "ready".into(),
        nozzle: (24.6, 0.0),
        bed: (23.1, 0.0),
        chamber: (25.0, 0.0),
        homed: "xyz".into(),
        position: [135.0, 135.0, 10.0],
        print_state: "standby".into(),
        bed_size: (270.0, 270.0),
        ..Default::default()
    };
    st.light = true;
    st.speed_factor = 1.0;
    st.extrude_factor = 1.0;
    st.filament_detected = true;
    if scenario == "shutdown" {
        st.klippy_state = "shutdown".into();
        st.klippy_message = "!! MCU 'THR' shutdown: Timer too close\nThis often indicates the host computer is overloaded. \
            Check for other processes consuming excessive CPU time, high swap usage, disk errors, overheating, \
            unstable voltage, or similar system problems on the host computer.\nOnce the underlying issue is corrected, \
            use the \"FIRMWARE_RESTART\" command to reset the firmware, reload the config, and restart the host software.\n\
            Printer is shutdown".into();
    }
    if matches!(scenario, "printing" | "paused" | "runout" | "complete") {
        st.print_state = match scenario {
            "runout" => "paused",
            other => other,
        }
        .into();
        st.fans = [1.0, 0.0, 0.6];
        st.speed_factor = 1.1;
        st.filament_used = 7215.0;
        st.resume_temp = 260.0;
        st.filament_detected = scenario != "runout";
        st.filename = FILES[0].path.into();
        st.progress = 0.62;
        st.layer = 96;
        st.total_layers = 175;
        st.print_duration = 2810.0;
        st.nozzle = (259.8, 260.0);
        st.bed = (90.1, 90.0);
        st.chamber = (54.6, 55.0);
        st.z_offset = 0.02;
        st.position = [118.4, 151.2, 19.2];
        st.slicer_estimate = Some(FILES[0].estimate);
        st.objects = vec![
            ObjectInfo { name: "CASE_BASE.STL_ID_0_COPY_0".into(), bbox: [90.75, 136.0, 179.25, 169.5] },
            ObjectInfo { name: "CASE_LID.STL_ID_1_COPY_0".into(), bbox: [90.75, 100.5, 179.25, 134.0] },
        ];
        st.current_object = "CASE_BASE.STL_ID_0_COPY_0".into();
    }
    if scenario == "complete" {
        st.progress = 1.0;
        st.print_duration = 4523.0;
        st.layer = 175;
        st.nozzle.1 = 0.0;
        st.bed.1 = 0.0;
        st.chamber.1 = 0.0;
        st.fans = [0.0, 0.0, 0.0];
    }
    st
}

pub fn files() -> Vec<FileEntry> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs_f64();
    FILES.iter().map(|f| FileEntry { path: f.path.into(), modified: now - f.ago_secs, size: f.size }).collect()
}

/// Demo job history: the diadem finished an hour ago, the case two hours ago.
pub fn history() -> History {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs_f64();
    let jobs = [("Zero_two_diadem_ABS_3h10m.gcode", 3_600.0), ("esp32_bmp280_case_ABS.gcode", 7_200.0)];
    History {
        printed: jobs
            .iter()
            .enumerate()
            .map(|(rank, (p, ago))| (p.to_string(), Printed { rank, start: now - ago - 11_000.0 }))
            .collect(),
        last: Some(LastJob {
            path: jobs[0].0.into(),
            status: "completed".into(),
            end_time: now - jobs[0].1,
            print_duration: 11_212.0,
            filament_mm: 6_130.0,
            exists: true,
        }),
    }
}

/// Main-screen thumbnail of the last demo job.
pub fn last_thumb() -> Option<Update> {
    let path = history().last?.path;
    let thumb = thumb(&path)?.shrink(crate::link::LAST_THUMB);
    Some(Update::LastThumb { path, thumb })
}

pub fn meta(path: &str) -> FileMeta {
    let d = demo(path);
    FileMeta {
        path: path.into(),
        estimated_time: d.map(|d| d.estimate),
        filament_g: d.map(|d| d.grams),
        layer_height: Some(0.2),
        filament_type: Some("ABS".into()),
        thumb: thumb(path),
    }
}

fn list_thumbs() -> Vec<Update> {
    FILES
        .iter()
        .filter_map(|f| Some(Update::FileThumb { path: f.path.into(), thumb: thumb(f.path)?.shrink(LIST_THUMB) }))
        .collect()
}

pub fn net_info() -> NetInfo {
    let net = |ssid: &str, signal: i32, secured: bool, saved: bool, current: bool| WifiNet {
        ssid: ssid.into(),
        signal,
        secured,
        saved,
        current,
    };
    NetInfo {
        available: true,
        eth: Iface { present: true, up: false, ip: None },
        wifi: Iface { present: true, up: true, ip: Some("192.168.1.50".into()) },
        ssid: "HomeWiFi".into(),
        signal: Some(-52),
        networks: vec![
            net("HomeWiFi", -52, true, true, true),
            net("Keenetic-5G", -61, true, false, false),
            net("Гостевая", -70, false, false, false),
            net("DIRECT-printer", -78, true, false, false),
        ],
        ..Default::default()
    }
}

/// Everything the demo shows at start, for snapshots.
pub fn initial(scenario: &str, select: Option<&str>) -> Vec<Update> {
    let st = state(scenario);
    let mut v = vec![Update::State(st.clone()), Update::Files(files()), Update::History(history())];
    v.extend(list_thumbs());
    v.extend(last_thumb());
    if let Some(t) = thumb(&st.filename) {
        v.push(Update::JobThumb { file: st.filename.clone(), thumb: t });
    }
    if let Some(p) = select {
        v.push(Update::Meta(meta(p)));
    }
    v.push(Update::Net(net_info()));
    v
}

/// Demo printer for the desktop window: answers file requests, simulates the print controls.
pub fn spawn(scenario: String, on_update: OnUpdate) -> Sender {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Command>();
    std::thread::spawn(move || {
        let mut st = state(&scenario);
        on_update(Update::State(st.clone()));
        if let Some(t) = thumb(&st.filename) {
            on_update(Update::JobThumb { file: st.filename.clone(), thumb: t });
        }
        while let Some(cmd) = rx.blocking_recv() {
            match cmd {
                Command::ListFiles => {
                    on_update(Update::Files(files()));
                    on_update(Update::History(history()));
                    if let Some(u) = last_thumb() {
                        on_update(u);
                    }
                    for u in list_thumbs() {
                        on_update(u);
                    }
                }
                Command::FileMeta(p) => {
                    std::thread::sleep(Duration::from_millis(150));
                    on_update(Update::Meta(meta(&p)));
                }
                Command::Pause if st.print_state == "printing" => {
                    st.print_state = "paused".into();
                    on_update(Update::State(st.clone()));
                }
                Command::Resume if st.print_state == "paused" => {
                    st.print_state = "printing".into();
                    on_update(Update::State(st.clone()));
                }
                Command::Cancel => {
                    st.print_state = "cancelled".into();
                    on_update(Update::State(st.clone()));
                }
                Command::SetTemp { heater, value } => {
                    let t = value as f32;
                    match heater.as_str() {
                        "nozzle" => st.nozzle.1 = t.min(350.0),
                        "bed" => st.bed.1 = t.min(120.0),
                        _ => st.chamber.1 = t.min(65.0),
                    }
                    on_update(Update::State(st.clone()));
                }
                Command::SetLight(on) => {
                    st.light = on;
                    on_update(Update::State(st.clone()));
                }
                Command::SetFan { fan, speed } => {
                    let i = match fan.as_str() {
                        "part" => 0,
                        "aux" => 1,
                        _ => 2,
                    };
                    st.fans[i] = speed as f32;
                    on_update(Update::State(st.clone()));
                }
                Command::SpeedFactor(p) => {
                    st.speed_factor = p as f64 / 100.0;
                    on_update(Update::State(st.clone()));
                }
                Command::FlowFactor(p) => {
                    st.extrude_factor = p as f64 / 100.0;
                    on_update(Update::State(st.clone()));
                }
                Command::ZReset => {
                    st.z_offset = 0.0;
                    on_update(Update::State(st.clone()));
                }
                Command::ClearJob => {
                    st.print_state = "standby".into();
                    st.filename.clear();
                    on_update(Update::State(st.clone()));
                }
                Command::Gcode(g) if st.print_state == "paused" && g.contains("G1 E60") => {
                    st.filament_detected = true;
                    on_update(Update::State(st.clone()));
                    on_update(Update::Toast("Демо: пластик загружен".into()));
                }
                Command::Script { tag, .. } => {
                    std::thread::sleep(Duration::from_millis(1500));
                    on_update(Update::ScriptDone { tag, error: None });
                }
                Command::ZAdjust(d) => {
                    st.z_offset += d;
                    on_update(Update::State(st.clone()));
                }
                Command::ExcludeObject(name) => {
                    st.excluded.push(name.clone());
                    on_update(Update::State(st.clone()));
                    on_update(Update::Toast(format!("Демо: исключён {}", crate::state::object_title(&name))));
                }
                other => on_update(Update::Toast(format!("Демо: {}", other.describe()))),
            }
        }
    });
    tx
}

/// Demo network for the desktop window.
pub fn net_loop(rx: mpsc::Receiver<NetCommand>, on_update: OnUpdate) {
    let mut info = net_info();
    on_update(Update::Net(info.clone()));
    for cmd in rx {
        match cmd {
            NetCommand::Refresh => {}
            NetCommand::Scan => {
                info.scanning = true;
                on_update(Update::Net(info.clone()));
                std::thread::sleep(Duration::from_millis(1500));
                info.scanning = false;
            }
            NetCommand::Connect { ssid, .. } => {
                std::thread::sleep(Duration::from_millis(800));
                for n in &mut info.networks {
                    n.current = n.ssid == ssid;
                    if n.current {
                        n.saved = true;
                        info.signal = Some(n.signal);
                    }
                }
                info.ssid = ssid.clone();
                on_update(Update::Toast(format!("Демо: подключено к «{ssid}»")));
            }
            NetCommand::Forget(ssid) => {
                for n in &mut info.networks {
                    if n.ssid == ssid {
                        n.saved = false;
                    }
                }
                on_update(Update::Toast(format!("Демо: сеть «{ssid}» забыта")));
            }
        }
        on_update(Update::Net(info.clone()));
    }
}
