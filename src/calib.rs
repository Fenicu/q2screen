//! Calibrations (System → «Калибровка»): PID of the nozzle and the bed, bed mesh, input shaper.
//!
//! Each run is one `printer.gcode.script` call, which Moonraker answers only when the G-code has
//! finished; meanwhile Klipper's console lines arrive as `notify_gcode_response` and carry the
//! results (PID values, recommended shapers). PID and shaper results wait for SAVE_CONFIG; the
//! mesh goes through QIDI's `G29`, which saves the `kamp` profile and restarts the firmware itself.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::{Color, ComponentHandle, Model, ModelRc, VecModel};

use crate::link::{CalInfo, Command};
use crate::state::PrinterState;
use crate::{Calib, MainWindow, MeshCell, Printer};

#[derive(Default)]
struct State {
    send: Option<Rc<dyn Fn(Command)>>,
    running: Option<(String, Instant)>,
    lines: Vec<String>,
    timer: slint::Timer,
    ready: bool,
    /// Step of the run on screen (see `steps_of`)
    phase: usize,
    /// Target of the run: the heater's temperature for PID and mesh
    target: f64,
    /// Heater being calibrated or warmed: (now, target)
    heater: (f64, f64),
    nozzle: (f64, f64),
    bed: (f64, f64),
    /// Mesh: probe points so far, and how many there are (from the last mesh)
    probes: u32,
    points: u32,
    /// Shaper: last test frequency
    freq: f64,
    /// The finished run, kept on screen until closed: (result, failed)
    result: Option<(String, bool)>,
}

/// The steps of each run.
fn steps_of(kind: &str) -> &'static [&'static str] {
    match kind {
        "pid-nozzle" | "pid-bed" => &["Нагрев", "Замеры колебаний температуры", "Результат"],
        "mesh" => &["Нагрев стола", "Парковка", "Замеры стола", "Сохранение и перезапуск Klipper"],
        "shaper" => &["Парковка", "Вибрации по оси X", "Вибрации по оси Y", "Расчёт шейперов"],
        _ => &[],
    }
}

/// QIDI's SHAPER_CALIBRATE sweeps this range on each axis.
const SHAPER_FREQ: (f64, f64) = (20.0, 150.0);

thread_local! {
    static S: RefCell<State> = RefCell::new(State::default());
}

fn label(kind: &str) -> &'static str {
    match kind {
        "pid-nozzle" => "PID сопла",
        "pid-bed" => "PID стола",
        "mesh" => "Сетка стола",
        "shaper" => "Input shaper",
        _ => "Калибровка",
    }
}

pub fn wire(ui: &MainWindow, send: Rc<dyn Fn(Command)>) {
    S.with(|s| s.borrow_mut().send = Some(send));
    let c = ui.global::<Calib>();
    c.on_refresh(|| send_cmd(Command::QueryCalibration));
    let w = ui.as_weak();
    c.on_start(move |kind| {
        if let Some(ui) = w.upgrade() {
            start(&ui, &kind);
        }
    });
    let w = ui.as_weak();
    c.on_save(move || {
        if let Some(ui) = w.upgrade() {
            if !ui.global::<Printer>().get_can_start() {
                return;
            }
            let c = ui.global::<Calib>();
            c.set_status("Сохраняю. Klipper перезапустится…".into());
            c.set_status_error(false);
            send_cmd(Command::Gcode("SAVE_CONFIG".into()));
        }
    });
}

fn send_cmd(cmd: Command) {
    if let Some(send) = S.with(|s| s.borrow().send.clone()) {
        send(cmd);
    }
}

fn start(ui: &MainWindow, kind: &str) {
    let p = ui.global::<Printer>();
    let c = ui.global::<Calib>();
    if !p.get_can_start() || S.with(|s| s.borrow().running.is_some()) {
        return;
    }
    let script = match kind {
        "pid-nozzle" => format!("PID_CALIBRATE HEATER=extruder TARGET={}", c.get_nozzle_target()),
        "pid-bed" => format!("PID_CALIBRATE HEATER=heater_bed TARGET={}", c.get_bed_target()),
        // QIDI's G29: G28, BED_MESH_CALIBRATE PROFILE=kamp, SAVE_CONFIG_QD (restarts the firmware)
        "mesh" => format!("M190 S{}\nG29", c.get_bed_target()),
        // QIDI's SHAPER_CALIBRATE sweeps 20–150 Hz on both axes
        "shaper" => "G28\nSHAPER_CALIBRATE".into(),
        _ => return,
    };
    S.with(|s| {
        let mut s = s.borrow_mut();
        s.running = Some((kind.to_string(), Instant::now()));
        s.lines.clear();
        s.phase = 0;
        s.probes = 0;
        s.freq = 0.0;
        s.result = None;
        s.target = match kind {
            "pid-nozzle" => c.get_nozzle_target() as f64,
            "pid-bed" | "mesh" => c.get_bed_target() as f64,
            _ => 0.0,
        };
        let cells = c.get_mesh().row_count() as u32;
        s.points = if cells > 0 { cells } else { 36 };
        let w = ui.as_weak();
        s.timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
            if let Some(ui) = w.upgrade() {
                show_running(&ui);
            }
        });
    });
    c.set_running(kind.into());
    c.set_status_error(false);
    show_running(ui);
    crate::task::open(ui, view());
    send_cmd(Command::Script { tag: crate::link::ScriptTag::Calibration(kind.into()), script });
}

fn show_running(ui: &MainWindow) {
    let text = S.with(|s| {
        let s = s.borrow();
        let (kind, since) = s.running.as_ref()?;
        let secs = since.elapsed().as_secs();
        let mut t = format!("{}: идёт {} мин {:02} с", label(kind), secs / 60, secs % 60);
        if let Some(l) = s.lines.last() {
            t += &format!(" · {}", l.trim_start_matches("// ").trim_start_matches("echo: "));
        }
        Some(t)
    });
    if let Some(t) = text {
        ui.global::<Calib>().set_status(t.into());
        crate::task::show(ui, view());
    }
}

/// The run as the Task overlay shows it.
fn view() -> crate::task::View {
    use crate::task::{self, View};
    S.with(|s| {
        let s = s.borrow();
        let kind = s.running.as_ref().map(|r| r.0.clone()).unwrap_or_default();
        let since = s.running.as_ref().map(|r| r.1);
        let names = steps_of(&kind);
        let failed = matches!(s.result, Some((_, true)));
        let phase = if s.result.is_some() && !failed { names.len() } else { s.phase };
        let mut steps = task::staged(names, phase, failed);
        let heating = |label: &str| format!("{label} до {:.0}°", s.target);
        match kind.as_str() {
            "pid-nozzle" | "pid-bed" => steps[0].text = heating("Нагрев"),
            "mesh" => steps[0].text = heating("Нагрев стола"),
            _ => {}
        }
        if let (Some(step), None) = (steps.get_mut(phase), &s.result) {
            match (kind.as_str(), phase) {
                ("pid-nozzle" | "pid-bed", 0) | ("mesh", 0) => {
                    step.value = task::temps(s.heater.0, s.target);
                    step.progress = Some((s.heater.0 / s.target.max(1.0)) as f32);
                }
                ("pid-nozzle" | "pid-bed", 1) => step.value = "обычно 3–6 мин".into(),
                ("mesh", 2) => {
                    step.value = format!("{} из {}", s.probes.min(s.points), s.points);
                    step.progress = Some(s.probes as f32 / s.points.max(1) as f32);
                }
                ("shaper", 1 | 2) => {
                    step.value = format!("{:.0} Гц", s.freq);
                    step.progress = Some(((s.freq - SHAPER_FREQ.0) / (SHAPER_FREQ.1 - SHAPER_FREQ.0)) as f32);
                }
                _ => {}
            }
        }
        let time = since.map(task::elapsed).unwrap_or_default();
        let (hint, state) = match &s.result {
            Some((text, true)) => (text.clone(), "failed"),
            Some((text, false)) => (text.clone(), "done"),
            None if kind == "shaper" => {
                ("Ничего делать не нужно. Принтер будет громко вибрировать — это нормально.".into(), "running")
            }
            None if kind == "mesh" => {
                ("Ничего делать не нужно. Стол должен быть пустым; в конце Klipper перезапустится.".into(), "running")
            }
            None => ("Ничего делать не нужно. Не открывайте дверцу: сквозняк портит замер.".into(), "running"),
        };
        View { title: label(&kind).to_string(), info: time, steps, hint, state }
    })
}

/// A console line from Klipper.
pub fn on_response(line: &str) {
    S.with(|s| {
        let mut s = s.borrow_mut();
        if let Some(kind) = s.running.as_ref().map(|r| r.0.clone()) {
            match kind.as_str() {
                "mesh" if line.contains("probe at ") => {
                    s.probes += 1;
                    s.phase = s.phase.max(2);
                }
                "mesh" if line.contains("Mesh Bed Leveling Complete") => s.phase = 3,
                "shaper" => {
                    let freq = line
                        .split("Testing frequency ")
                        .nth(1)
                        .and_then(|r| r.split_whitespace().next())
                        .and_then(|f| f.parse::<f64>().ok());
                    if let Some(f) = freq {
                        // a new sweep starts low again: the next axis
                        if s.phase == 0 {
                            s.phase = 1;
                        } else if f + 5.0 < s.freq {
                            s.phase = (s.phase + 1).min(2);
                        }
                        s.freq = f;
                    } else if line.contains("Testing axis y") || line.contains("Recommended shaper_type_x") {
                        s.phase = s.phase.max(2);
                    } else if line.contains("Calculating the best input shaper")
                        || (line.contains("Wait for calculations") && s.phase >= 2)
                    {
                        // the X data is processed between the sweeps too: only after Y it is the last step
                        s.phase = 3;
                    }
                }
                _ => {}
            }
            s.lines.push(line.to_string());
            if s.lines.len() > 60 {
                s.lines.remove(0);
            }
        }
    });
}

/// "PID parameters: pid_Kp=22.865 pid_Ki=1.292 pid_Kd=101.178" → [Kp, Ki, Kd]
fn parse_pid(lines: &[String]) -> Option<[f64; 3]> {
    let line = lines.iter().rev().find(|l| l.contains("pid_Kp="))?;
    let val = |key: &str| -> Option<f64> {
        let rest = &line[line.find(key)? + key.len()..];
        rest.split(|c: char| c.is_whitespace() || c == ',').next()?.parse().ok()
    };
    Some([val("pid_Kp=")?, val("pid_Ki=")?, val("pid_Kd=")?])
}

/// "Recommended shaper_type_x = mzv, shaper_freq_x = 53.8 Hz" → per axis
fn parse_shapers(lines: &[String]) -> Vec<(String, String, f64)> {
    let mut out = Vec::new();
    for l in lines {
        let Some(i) = l.find("Recommended shaper_type_") else { continue };
        let rest = &l[i + "Recommended shaper_type_".len()..];
        let axis = rest.chars().next().unwrap_or('?').to_string();
        let ty = rest.split('=').nth(1).and_then(|s| s.split(',').next()).map(|s| s.trim().to_string());
        let freq = rest.split('=').nth(2).and_then(|s| s.split_whitespace().next()).and_then(|s| s.parse().ok());
        if let (Some(ty), Some(freq)) = (ty, freq) {
            out.retain(|(a, _, _)| *a != axis);
            out.push((axis, ty, freq));
        }
    }
    out
}

pub fn on_script_done(ui: &MainWindow, tag: &str, error: Option<String>) {
    let kind = tag.to_string();
    let lines = S.with(|s| {
        let mut s = s.borrow_mut();
        s.timer.stop();
        std::mem::take(&mut s.lines)
    });
    let c = ui.global::<Calib>();
    c.set_running("".into());
    // A shutdown may also mean a failed probe. Never infer success from an error.
    let (text, err) = match (kind.as_str(), &error) {
        ("mesh", Some(e)) => (format!("Сохранение сетки не подтверждено. Проверьте профиль после запуска: {e}"), true),
        (_, Some(e)) => (format!("{}: ошибка — {e}", label(&kind)), true),
        ("pid-nozzle" | "pid-bed", None) => match parse_pid(&lines) {
            Some([p, i, d]) => {
                (format!("{}: Kp {p:.2} · Ki {i:.3} · Kd {d:.1}. Сохраните, чтобы применить", label(&kind)), false)
            }
            None => (format!("{}: готово. Сохраните, чтобы применить", label(&kind)), false),
        },
        ("shaper", None) => {
            let s = parse_shapers(&lines);
            if s.is_empty() {
                ("Input shaper: готово. Сохраните, чтобы применить".to_string(), false)
            } else {
                let parts: Vec<String> =
                    s.iter().map(|(a, t, f)| format!("{} {t} {f:.1} Гц", a.to_uppercase())).collect();
                (format!("Шейпер: {}. Сохраните, чтобы применить", parts.join(" · ")), false)
            }
        }
        _ => ("Сетка снята и сохранена".to_string(), false),
    };
    c.set_status(text.clone().into());
    c.set_status_error(err);
    let shown = ui.global::<crate::Task>().get_active();
    S.with(|s| {
        let mut s = s.borrow_mut();
        s.result = Some((text, err));
        s.running = Some((kind.clone(), s.running.as_ref().map_or_else(Instant::now, |r| r.1)));
    });
    if shown {
        crate::task::show(ui, view());
    }
    S.with(|s| s.borrow_mut().running = None);
    send_cmd(Command::QueryCalibration);
}

pub fn on_state(ui: &MainWindow, st: &PrinterState) {
    S.with(|s| {
        let mut s = s.borrow_mut();
        s.nozzle = (st.nozzle.0 as f64, st.nozzle.1 as f64);
        s.bed = (st.bed.0 as f64, st.bed.1 as f64);
        let kind = s.running.as_ref().map(|r| r.0.clone()).unwrap_or_default();
        s.heater = if kind == "pid-nozzle" { s.nozzle } else { s.bed };
        let hot = s.heater.0 >= s.target - 1.0;
        match kind.as_str() {
            "pid-nozzle" | "pid-bed" if s.phase == 0 && hot => s.phase = 1,
            "mesh" if s.phase == 0 && hot => s.phase = 1,
            _ => {}
        }
    });
    let ready = st.ready();
    let was = S.with(|s| std::mem::replace(&mut s.borrow_mut().ready, ready));
    if ready && !was {
        // Klipper came (back) up, e.g. after SAVE_CONFIG: what it runs with may have changed
        send_cmd(Command::QueryCalibration);
    }
    // The link dropped mid-run: no answer will come
    let lost = !st.connected && S.with(|s| s.borrow().running.is_some());
    if lost {
        let kind = S.with(|s| s.borrow().running.as_ref().map(|r| r.0.clone())).unwrap_or_default();
        on_script_done(ui, &kind, Some("нет связи с принтером".into()));
    }
}

/// Blue (low) → green → red (high).
fn heat(t: f64) -> Color {
    let stops = [(0.0, (59.0, 130.0, 246.0)), (0.5, (60.0, 207.0, 122.0)), (1.0, (255.0, 77.0, 79.0))];
    let t = t.clamp(0.0, 1.0);
    let (a, b) = if t <= 0.5 { (stops[0], stops[1]) } else { (stops[1], stops[2]) };
    let f = (t - a.0) / (b.0 - a.0);
    let mix = |x: f64, y: f64| (x + (y - x) * f).round() as u8;
    Color::from_rgb_u8(mix(a.1.0, b.1.0), mix(a.1.1, b.1.1), mix(a.1.2, b.1.2))
}

pub fn on_info(ui: &MainWindow, info: &CalInfo) {
    let c = ui.global::<Calib>();
    let pid =
        |v: Option<[f64; 3]>| v.map_or("—".to_string(), |[p, i, d]| format!("Kp {p:.2} · Ki {i:.3} · Kd {d:.1}"));
    c.set_pid_nozzle(pid(info.pid_nozzle).into());
    c.set_pid_bed(pid(info.pid_bed).into());
    let axis = |a: &str, v: &Option<(String, f64)>| v.as_ref().map(|(t, f)| format!("{a} {t} {f:.0} Гц"));
    let shaper: Vec<String> = if info.shaper_x.is_some() && info.shaper_x == info.shaper_y {
        axis("XY", &info.shaper_x).into_iter().collect()
    } else {
        [axis("X", &info.shaper_x), axis("Y", &info.shaper_y)].into_iter().flatten().collect()
    };
    c.set_shaper(if shaper.is_empty() { "—".into() } else { shaper.join(" · ").into() });
    c.set_save_pending(info.save_pending);

    let values: Vec<f64> = info.mesh.iter().flatten().copied().collect();
    let (min, max) = values.iter().fold((f64::MAX, f64::MIN), |(a, b), v| (a.min(*v), b.max(*v)));
    let cols = info.mesh.first().map_or(0, Vec::len);
    let cells: Vec<MeshCell> = info
        .mesh
        .iter()
        .rev() // back of the bed at the top of the screen
        .flat_map(|row| row.iter())
        .map(|v| MeshCell {
            text: format!("{v:.2}").replace("-0.00", "0.00").into(),
            color: heat(if max > min { (v - min) / (max - min) } else { 0.5 }),
        })
        .collect();
    c.set_mesh_cols(cols.max(1) as i32);
    c.set_mesh(ModelRc::new(VecModel::from(cells)));
    c.set_mesh_name(info.mesh_name.clone().into());
    c.set_mesh_range(if values.is_empty() {
        "".into()
    } else {
        format!("разброс {:.2} мм · от {min:.2} до {max:.2}", max - min).into()
    });
}

/// Snapshot mode: a run under way (mesh: point 14 of 36; shaper: Y axis at 85 Hz).
pub fn demo(ui: &MainWindow, kind: &str) {
    S.with(|s| {
        let mut s = s.borrow_mut();
        s.running = Instant::now().checked_sub(Duration::from_secs(150)).map(|t| (kind.to_string(), t));
        s.target = 90.0;
        s.bed = (90.0, 90.0);
        s.points = 36;
        match kind {
            "mesh" => {
                s.phase = 2;
                s.probes = 14;
            }
            _ => {
                s.phase = 2;
                s.freq = 85.0;
            }
        }
    });
    crate::task::open(ui, view());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shaper_steps_follow_klipper_messages() {
        // What RESHAPER_CALIBRATE FREQ_START=20 FREQ_END=150 prints, in order
        S.with(|s| {
            let mut s = s.borrow_mut();
            s.running = Some(("shaper".into(), Instant::now()));
            s.phase = 0;
        });
        let phase = || S.with(|s| s.borrow().phase);
        on_response("// Testing axis x");
        on_response("// Testing frequency 20 Hz");
        assert_eq!(phase(), 1);
        on_response("// Testing frequency 150 Hz");
        on_response("// Wait for calculations..");
        assert_eq!(phase(), 1);
        on_response("// Testing axis y");
        on_response("// Testing frequency 20 Hz");
        assert_eq!(phase(), 2);
        on_response("// Testing frequency 87 Hz");
        assert_eq!(S.with(|s| s.borrow().freq), 87.0);
        on_response("// Calculating the best input shaper parameters for x axis");
        assert_eq!(phase(), 3);
        S.with(|s| s.borrow_mut().running = None);
    }

    #[test]
    fn reads_pid_and_shaper_results() {
        let lines: Vec<String> = [
            "// PID parameters: pid_Kp=22.865 pid_Ki=1.292 pid_Kd=101.178",
            "// Recommended shaper_type_x = mzv, shaper_freq_x = 53.8 Hz",
            "// Recommended shaper_type_y = ei, shaper_freq_y = 47.2 Hz",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(parse_pid(&lines), Some([22.865, 1.292, 101.178]));
        let s = parse_shapers(&lines);
        assert_eq!(s, vec![("x".into(), "mzv".into(), 53.8), ("y".into(), "ei".into(), 47.2)]);
    }
}
