//! `--mock <printing|paused|idle|offline>`: a fake printer and network for UI work
//! without touching real hardware. Thumbnails are real ones from the user's printer.

use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::link::{
    CalInfo, Command, FileEntry, FileMeta, History, JobStat, LIST_THUMB, LastJob, OnUpdate, Printed, Thumb, Totals,
    Update,
};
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
        path: "mini-frames-x12_ABS_3h46m.gcode",
        ago_secs: 345600.0,
        size: 32306791,
        estimate: 13585.0,
        grams: 27.24,
        png: Some(include_bytes!("../assets/mock/mini-frames-x12_ABS_3h46m.png")),
    },
    DemoFile {
        path: "cover-A_switch-1u_keystone-1u_ABS_11h0m.gcode",
        ago_secs: 72000.0,
        size: 39989166,
        estimate: 39599.0,
        grams: 213.08,
        png: Some(include_bytes!("../assets/mock/cover-A_switch-1u_keystone-1u_ABS_11h0m.png")),
    },
    DemoFile {
        path: "side-panels-2u-x2_opi-cover_ABS_10h9m.gcode",
        ago_secs: 86400.0,
        size: 25969245,
        estimate: 36531.0,
        grams: 226.92,
        png: Some(include_bytes!("../assets/mock/side-panels-2u-x2_opi-cover_ABS_10h9m.png")),
    },
    DemoFile {
        path: "side-panels-opi-3u_2u-x2_studs-19std_ABS_17h26m.gcode",
        ago_secs: 172800.0,
        size: 45459616,
        estimate: 62771.0,
        grams: 366.15,
        png: Some(include_bytes!("../assets/mock/side-panels-opi-3u_2u-x2_studs-19std_ABS_17h26m.png")),
    },
    DemoFile {
        path: "plinth-end_studs-19std-14long_ABS_9h6m.gcode",
        ago_secs: 259200.0,
        size: 37927993,
        estimate: 32738.0,
        grams: 130.29,
        png: Some(include_bytes!("../assets/mock/plinth-end_studs-19std-14long_ABS_9h6m.png")),
    },
    DemoFile {
        path: "rail-5u_handrail-posts-x4_studs-x12_ABS_6h32m.gcode",
        ago_secs: 432000.0,
        size: 42403869,
        estimate: 23526.0,
        grams: 128.9,
        png: Some(include_bytes!("../assets/mock/rail-5u_handrail-posts-x4_studs-x12_ABS_6h32m.png")),
    },
    DemoFile {
        path: "window_limiter_ABS_wood_v2.gcode",
        ago_secs: 777600.0,
        size: 14170029,
        estimate: 6630.0,
        grams: 36.2,
        png: Some(include_bytes!("../assets/mock/window_limiter_ABS_wood_v2.png")),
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
        idle: true,
        tilt: Some(false),
        air_probe: true,
        probe_clearance: true,
        dryer_targets_known: true,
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
        st.filament_used = 5600.0;
        st.resume_temp = 260.0;
        st.filament_detected = scenario != "runout";
        st.filename = FILES[0].path.into();
        st.progress = 0.62;
        st.layer = 28;
        st.total_layers = 46;
        st.print_duration = 8420.0;
        st.nozzle = (259.8, 260.0);
        st.bed = (90.1, 90.0);
        st.chamber = (54.6, 55.0);
        st.z_offset = 0.02;
        st.position = [118.4, 151.2, 19.2];
        st.slicer_estimate = Some(FILES[0].estimate);
        st.objects = vec![
            ObjectInfo {
                name: "baroque_frame_fixed_mesh.stl_id_0_copy_0".into(),
                bbox: [167.13, 171.09, 218.58, 240.09],
            },
            ObjectInfo {
                name: "baroque_frame_fixed_mesh.stl_id_0_copy_1".into(),
                bbox: [113.68, 171.09, 165.13, 240.09],
            },
            ObjectInfo {
                name: "baroque_frame_fixed_mesh.stl_id_0_copy_2".into(),
                bbox: [113.68, 100.09, 165.13, 169.09],
            },
            ObjectInfo { name: "frame_v3.stl_id_1_copy_0".into(), bbox: [58.68, 195.39, 111.63, 240.09] },
            ObjectInfo { name: "frame_v3.stl_id_1_copy_1".into(), bbox: [58.68, 148.69, 111.63, 193.39] },
            ObjectInfo { name: "frame_v3.stl_id_1_copy_2".into(), bbox: [58.68, 102.00, 111.63, 146.69] },
            ObjectInfo { name: "Object_1_id_2_copy_0".into(), bbox: [174.50, 124.09, 218.58, 169.09] },
            ObjectInfo { name: "Object_1_id_2_copy_1".into(), bbox: [174.50, 77.16, 218.58, 122.17] },
            ObjectInfo { name: "Object_1_id_2_copy_2".into(), bbox: [174.50, 30.24, 218.58, 75.25] },
            ObjectInfo { name: "bot.stl_id_3_copy_0".into(), bbox: [126.72, 65.08, 172.72, 98.12] },
            ObjectInfo { name: "bot.stl_id_3_copy_1".into(), bbox: [78.90, 65.08, 124.90, 98.12] },
            ObjectInfo { name: "bot.stl_id_3_copy_2".into(), bbox: [126.53, 29.97, 172.53, 63.01] },
            ObjectInfo { name: "top.stl_id_4_copy_0".into(), bbox: [99.04, 44.10, 124.53, 63.05] },
            ObjectInfo { name: "top.stl_id_4_copy_1".into(), bbox: [51.42, 81.05, 76.90, 100.00] },
            ObjectInfo { name: "top.stl_id_4_copy_2".into(), bbox: [71.56, 44.06, 97.04, 63.01] },
        ];
        st.current_object = "frame_v3.stl_id_1_copy_1".into();
    }
    if scenario == "complete" {
        st.progress = 1.0;
        st.print_duration = 13702.0;
        st.layer = 46;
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

/// Demo job history, newest first: the frames finished an hour ago, the cover before that
/// (it failed once earlier), a cancelled plinth and a failed window limiter.
pub fn history() -> History {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs_f64();
    let day = 86_400.0;
    let frames = "mini-frames-x12_ABS_3h46m.gcode";
    let cover = "cover-A_switch-1u_keystone-1u_ABS_11h0m.gcode";
    let plinth = "plinth-end_studs-19std-14long_ABS_9h6m.gcode";
    let panels = "side-panels-2u-x2_opi-cover_ABS_10h9m.gcode";
    let rail = "rail-5u_handrail-posts-x4_studs-x12_ABS_6h32m.gcode";
    let limiter = "window_limiter_ABS_wood_v2.gcode";
    // file, status, started this long ago, share printed
    let mut runs: Vec<(&str, &str, f64, f64)> = vec![
        (frames, "completed", 3_600.0 + 13_585.0, 1.0),
        (cover, "completed", 7_200.0 + 39_599.0, 1.0),
        (limiter, "error", 1.6 * day, 0.41),
        (plinth, "cancelled", 2.4 * day, 0.37),
        (cover, "error", 3.2 * day, 0.23),
        (panels, "completed", 4.5 * day, 1.0),
        (cover, "completed", 5.3 * day, 1.0),
    ];
    for i in 0..33 {
        let path = [frames, panels, rail, plinth][i % 4];
        runs.push((path, "completed", (6.0 + i as f64 * 2.5) * day, 1.0));
    }
    let jobs: Vec<JobStat> = runs
        .iter()
        .enumerate()
        .map(|(i, &(path, status, ago, fraction))| {
            let full = demo(path).map_or(4_000.0, |f| f.estimate);
            JobStat {
                path: path.into(),
                status: status.into(),
                start: now - ago,
                print_duration: full * fraction + (i % 3) as f64 * 60.0,
                filament_mm: (6_000.0 + (i % 4) as f64 * 4_000.0) * fraction,
                grams: demo(path).map(|f| f.grams * fraction),
                fraction: Some(fraction),
            }
        })
        .collect();
    let mut printed = std::collections::HashMap::new();
    for (rank, j) in jobs.iter().enumerate() {
        printed.entry(j.path.clone()).or_insert(Printed { rank, start: j.start });
    }
    History {
        printed,
        last: Some(LastJob {
            path: frames.into(),
            status: "completed".into(),
            end_time: now - 3_600.0,
            print_duration: 13_585.0,
            filament_mm: 6_130.0,
            exists: true,
        }),
        jobs,
    }
}

/// Calibration as on the user's printer (its SAVE_CONFIG block).
pub fn calibration() -> CalInfo {
    CalInfo {
        pid_nozzle: Some([33.555, 4.76, 59.141]),
        pid_bed: Some([71.231, 1.218, 1041.758]),
        shaper_x: Some(("2hump_ei".into(), 80.0)),
        shaper_y: Some(("2hump_ei".into(), 80.0)),
        mesh_name: "kamp".into(),
        mesh: vec![
            vec![-0.164, -0.111, 0.046, 0.076, 0.125, -0.011],
            vec![0.040, 0.177, 0.256, 0.176, 0.142, 0.127],
            vec![0.089, 0.200, 0.210, 0.134, 0.117, 0.085],
            vec![0.081, 0.068, 0.041, 0.049, 0.058, 0.051],
            vec![-0.020, -0.014, -0.007, 0.008, 0.025, -0.018],
            vec![-0.145, -0.160, -0.126, -0.177, -0.144, -0.139],
        ],
        corners: Some(crate::level::Layout::demo()),
        qidi_auto: true,
        qidi_sync: true,
        save_pending: false,
    }
}

pub fn totals() -> Totals {
    Totals { jobs: 149, print_time: 1_123_000.0, filament_mm: 1_402_000.0, longest_print: 70_436.0 }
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
        layer_height: Some(if path.starts_with("mini-frames") { 0.12 } else { 0.2 }),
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
    let mut v = vec![
        Update::State(st.clone()),
        Update::Files(files()),
        Update::History(history()),
        Update::Hardware(crate::hardware::Sample::demo()),
        Update::Calibration(calibration()),
        Update::Totals(totals()),
    ];
    v.extend(list_thumbs());
    v.extend(last_thumb());
    if let Some(t) = thumb(&st.filename) {
        v.push(Update::job_thumb(st.filename.clone(), t));
    }
    if let Some(p) = select {
        v.push(Update::Meta(meta(p)));
    }
    v.push(Update::Net(net_info()));
    v
}

/// Demo printer for the desktop window: answers file requests, simulates the print controls.
pub fn spawn(scenario: String, on_update: OnUpdate) {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Command>(16);
    tx.try_send(Command::ListFiles).unwrap();
    on_update(Update::Link(tx.clone(), tx));
    std::thread::spawn(move || {
        let mut st = state(&scenario);
        on_update(Update::Hardware(crate::hardware::Sample::demo()));
        on_update(Update::State(st.clone()));
        if let Some(t) = thumb(&st.filename) {
            on_update(Update::job_thumb(st.filename.clone(), t));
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
                Command::Script { tag, script } => {
                    if matches!(tag, crate::link::ScriptTag::DryStart | crate::link::ScriptTag::DryStop) {
                        let t = script
                            .split_once('S')
                            .and_then(|(_, tail)| tail.lines().next()?.parse().ok())
                            .unwrap_or(0.0);
                        st.chamber.1 = t;
                        st.bed.1 = t;
                        on_update(Update::State(st.clone()));
                    }
                    std::thread::sleep(Duration::from_millis(1500));
                    if let crate::link::ScriptTag::Level(a) = tag {
                        use crate::level::Action;
                        match a {
                            Action::Tilt => st.tilt = Some(true),
                            Action::Service => st.tilt = Some(false),
                            Action::Auto => {
                                on_update(Update::GcodeResponse("echo: Bed mesh calibrate complete".into()))
                            }
                            Action::Corners => {
                                for (i, z) in [0.02, 0.07, -0.01, -0.04].into_iter().enumerate() {
                                    on_update(Update::GcodeResponse(format!("echo: Q2SCREEN_CORNER_{}", i + 1)));
                                    on_update(Update::GcodeResponse(format!("// Result is z={z:.6}")));
                                }
                                on_update(Update::GcodeResponse("echo: Q2SCREEN_CORNER_END".into()));
                            }
                        }
                        on_update(Update::State(st.clone()));
                    }
                    let lines: &[&str] = match &tag {
                        crate::link::ScriptTag::Calibration(kind) if kind.starts_with("pid-") => {
                            &["// PID parameters: pid_Kp=22.865 pid_Ki=1.292 pid_Kd=101.178"]
                        }
                        crate::link::ScriptTag::Calibration(kind) if kind == "shaper" => &[
                            "// Recommended shaper_type_x = mzv, shaper_freq_x = 53.8 Hz",
                            "// Recommended shaper_type_y = ei, shaper_freq_y = 47.2 Hz",
                        ],
                        _ => &[],
                    };
                    for l in lines {
                        on_update(Update::GcodeResponse(l.to_string()));
                    }
                    on_update(Update::ScriptDone { tag, error: None });
                }
                Command::QueryCalibration => on_update(Update::Calibration(calibration())),
                Command::Stats => {
                    on_update(Update::Totals(totals()));
                    on_update(Update::History(history()));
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
