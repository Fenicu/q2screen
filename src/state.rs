//! Printer status as the screen sees it, built from Moonraker's printer objects.

use std::cell::RefCell;

use serde_json::{Map, Value};
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::{MainWindow, PrintObject, Printer};

/// One object of the running print: its name in Klipper and footprint [x0, y0, x1, y1] in mm.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ObjectInfo {
    pub name: String,
    pub bbox: [f64; 4],
}

#[derive(Clone, Debug, Default)]
pub struct PrinterState {
    pub idle: bool,
    pub tilt: Option<bool>,
    pub air_probe: bool,
    pub manual_level: bool,
    pub probe_clearance: bool,
    /// WebSocket to Moonraker is up.
    pub connected: bool,
    /// `webhooks.state`: ready, startup, shutdown, error, disconnected.
    pub klippy_state: String,
    pub klippy_message: String,
    /// `print_stats.state`: standby, printing, paused, complete, cancelled, error.
    pub print_state: String,
    pub filename: String,
    pub message: String,
    pub progress: f32,
    pub layer: i32,
    pub total_layers: i32,
    /// Seconds spent actually printing (excludes heating and pauses).
    pub print_duration: f64,
    pub nozzle: (f32, f32),
    pub bed: (f32, f32),
    pub dryer_targets_known: bool,
    pub chamber: (f32, f32),
    pub z_offset: f64,
    pub homed: String,
    pub position: [f64; 3],
    /// Slicer's estimate for the whole print, from the file's metadata.
    pub slicer_estimate: Option<f64>,
    pub objects: Vec<ObjectInfo>,
    pub excluded: Vec<String>,
    pub current_object: String,
    /// Bed size, mm (toolhead axis maximum).
    pub bed_size: (f64, f64),
    pub light: bool,
    /// Part cooling, auxiliary, chamber circulation; 0..1
    pub fans: [f32; 3],
    /// M220 / M221 factors (1.0 = 100 %)
    pub speed_factor: f64,
    pub extrude_factor: f64,
    /// The filament sensor at the toolhead sees filament (true when there is no sensor).
    pub filament_detected: bool,
    /// Nozzle temperature QIDI's PAUSE saved for RESUME.
    pub resume_temp: f64,
    /// Filament used by the current/last job, mm.
    pub filament_used: f64,
}

impl PrinterState {
    pub fn disconnected() -> Self {
        Self::default()
    }

    /// Build a snapshot from the merged `printer.objects` status.
    pub fn from_status(status: &Map<String, Value>, klippy_state: &str) -> Self {
        let obj = |name: &str| status.get(name).and_then(Value::as_object);
        let f = |o: Option<&Map<String, Value>>, key: &str| {
            o.and_then(|o| o.get(key)).and_then(Value::as_f64).unwrap_or(0.0)
        };
        let s = |o: Option<&Map<String, Value>>, key: &str| {
            o.and_then(|o| o.get(key)).and_then(Value::as_str).unwrap_or("").to_string()
        };
        let heater = |name: &str| {
            let o = obj(name);
            (f(o, "temperature") as f32, f(o, "target") as f32)
        };
        let arr = |o: Option<&Map<String, Value>>, key: &str, i: usize| {
            o.and_then(|o| o.get(key)).and_then(|a| a.get(i)).and_then(Value::as_f64)
        };

        let webhooks = obj("webhooks");
        let ps = obj("print_stats");
        let info = ps.and_then(|o| o.get("info")).and_then(Value::as_object);
        let int = |key: &str| info.and_then(|i| i.get(key)).and_then(Value::as_i64).unwrap_or(0) as i32;
        let gm = obj("gcode_move");
        let th = obj("toolhead");
        let eo = obj("exclude_object");

        let objects = eo
            .and_then(|o| o.get("objects"))
            .and_then(Value::as_array)
            .map(|list| list.iter().filter_map(object_info).collect())
            .unwrap_or_default();
        let excluded = eo
            .and_then(|o| o.get("excluded_objects"))
            .and_then(Value::as_array)
            .map(|l| l.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
            .unwrap_or_default();

        let wh_state = s(webhooks, "state");
        Self {
            connected: true,
            idle: matches!(s(obj("idle_timeout"), "state").as_str(), "Idle" | "Ready"),
            tilt: obj("z_tilt").and_then(|o| o.get("applied")).and_then(Value::as_bool),
            air_probe: s(obj("probe"), "name") == "probe_air",
            manual_level: obj("bed_screws").is_some_and(|o| o.get("is_active") == Some(&Value::Bool(true))),
            probe_clearance: (0..2).all(|i| {
                arr(gm, "homing_origin", i) == Some(0.0)
                    && arr(th, "axis_minimum", i).is_some_and(|v| v <= 10.)
                    && arr(th, "axis_maximum", i).is_some_and(|v| v >= 260.)
            }) && arr(gm, "homing_origin", 2).is_some_and(|z| z.abs() < 2.)
                && arr(th, "axis_maximum", 2).is_some_and(|v| v >= 20.)
                && ["extruder", "heater_bed", "heater_generic chamber"]
                    .iter()
                    .all(|n| obj(n).and_then(|o| o.get("target")).is_some_and(Value::is_number)),
            dryer_targets_known: ["heater_bed", "heater_generic chamber"]
                .iter()
                .all(|name| obj(name).and_then(|o| o.get("target")).is_some_and(Value::is_number)),
            klippy_state: if wh_state.is_empty() { klippy_state.to_string() } else { wh_state },
            klippy_message: s(webhooks, "state_message"),
            print_state: s(ps, "state"),
            filename: s(ps, "filename"),
            message: s(ps, "message"),
            progress: f(obj("display_status"), "progress") as f32,
            layer: int("current_layer"),
            total_layers: int("total_layer"),
            print_duration: f(ps, "print_duration"),
            nozzle: heater("extruder"),
            bed: heater("heater_bed"),
            chamber: heater("heater_generic chamber"),
            z_offset: arr(gm, "homing_origin", 2).unwrap_or(0.0),
            homed: s(th, "homed_axes"),
            position: [0, 1, 2].map(|i| arr(gm, "gcode_position", i).unwrap_or(0.0)),
            slicer_estimate: None,
            objects,
            excluded,
            current_object: s(eo, "current_object"),
            bed_size: (
                arr(th, "axis_maximum", 0).filter(|v| *v > 0.0).unwrap_or(270.0),
                arr(th, "axis_maximum", 1).filter(|v| *v > 0.0).unwrap_or(270.0),
            ),
            light: f(obj("output_pin caselight"), "value") > 0.0,
            fans: [
                "fan_generic cooling_fan",
                "fan_generic auxiliary_cooling_fan",
                "fan_generic chamber_circulation_fan",
            ]
            .map(|n| f(obj(n), "speed") as f32),
            speed_factor: Some(f(gm, "speed_factor")).filter(|v| *v > 0.0).unwrap_or(1.0),
            extrude_factor: Some(f(gm, "extrude_factor")).filter(|v| *v > 0.0).unwrap_or(1.0),
            filament_detected: obj("filament_switch_sensor filament_switch_sensor")
                .and_then(|o| o.get("filament_detected"))
                .and_then(Value::as_bool)
                .unwrap_or(true),
            resume_temp: f(obj("gcode_macro RESUME_PRINT"), "etemp"),
            filament_used: f(ps, "filament_used"),
        }
    }

    /// Klipper and Moonraker are both up.
    pub fn ready(&self) -> bool {
        self.connected && self.klippy_state == "ready"
    }

    /// Paused with no filament at the toolhead sensor (QIDI's PAUSE turns the sensor off,
    /// but it still reports what it sees).
    pub fn runout(&self) -> bool {
        self.print_state == "paused" && !self.filament_detected
    }

    /// A finished job still on the status page: (kind, summary).
    fn finish(&self) -> Option<(&'static str, String)> {
        if self.filename.is_empty() {
            return None;
        }
        let time = format_duration(self.print_duration);
        match self.print_state.as_str() {
            "complete" => {
                Some(("complete", format!("Готово за {time} · пластика {:.1} м", self.filament_used / 1000.0)))
            }
            "cancelled" => Some(("cancelled", format!("Печать отменена через {time}"))),
            "error" => Some((
                "error",
                if self.message.is_empty() {
                    "Печать прервана ошибкой".into()
                } else {
                    format!("Ошибка: {}", self.message)
                },
            )),
            _ => None,
        }
    }

    pub fn job_running(&self) -> bool {
        matches!(self.print_state.as_str(), "printing" | "paused")
    }

    /// Header text and colour class.
    fn headline(&self) -> (String, &'static str) {
        if !self.connected {
            return ("Нет связи с принтером".into(), "offline");
        }
        match self.klippy_state.as_str() {
            "ready" => {}
            "startup" => return ("Klipper запускается…".into(), "standby"),
            "shutdown" => return ("Klipper остановлен".into(), "error"),
            "error" => return ("Ошибка Klipper".into(), "error"),
            "" | "disconnected" => return ("Klipper не подключён".into(), "error"),
            other => return (format!("Klipper: {other}"), "error"),
        }
        match self.print_state.as_str() {
            "printing" => ("Печать".into(), "printing"),
            "paused" => ("Пауза".into(), "paused"),
            "complete" => ("Готово".into(), "complete"),
            "cancelled" => ("Отменено".into(), "cancelled"),
            "error" => ("Ошибка печати".into(), "error"),
            _ => ("Ожидание".into(), "standby"),
        }
    }

    /// Remaining time: the average of the file-progress estimate and the slicer's estimate
    /// (as Fluidd does), or whichever of the two exists.
    fn remaining_secs(&self) -> Option<f64> {
        let p = self.progress as f64;
        let by_file = (p > 0.01 && self.print_duration > 0.0).then(|| self.print_duration / p - self.print_duration);
        let by_slicer = self.slicer_estimate.map(|e| (e - self.print_duration).max(0.0));
        match (by_file, by_slicer) {
            (Some(f), Some(s)) => Some((f + s) / 2.0),
            (f, s) => f.or(s),
        }
    }
}

/// `{"name": ..., "center": [x, y], "polygon": [[x, y], ...]}` → name and bounding box.
fn object_info(v: &Value) -> Option<ObjectInfo> {
    let name = v.get("name")?.as_str()?.to_string();
    let pts: Vec<(f64, f64)> = v
        .get("polygon")
        .and_then(Value::as_array)
        .map(|p| p.iter().filter_map(|pt| Some((pt.get(0)?.as_f64()?, pt.get(1)?.as_f64()?))).collect())
        .unwrap_or_default();
    let bbox = if pts.is_empty() {
        let c = v.get("center")?;
        let (x, y) = (c.get(0)?.as_f64()?, c.get(1)?.as_f64()?);
        [x - 5.0, y - 5.0, x + 5.0, y + 5.0]
    } else {
        pts.iter().fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |b, &(x, y)| {
            [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)]
        })
    };
    Some(ObjectInfo { name, bbox })
}

/// "CASE_BASE.STL_ID_0_COPY_0" → "case_base"
pub fn object_title(name: &str) -> String {
    let lower = name.to_lowercase();
    let base = match lower.rfind("_id_") {
        Some(i) => &lower[..i],
        None => lower.as_str(),
    };
    let base = match base.rsplit_once('.') {
        Some((stem, ext)) if ["stl", "obj", "3mf", "step", "stp", "amf"].contains(&ext) => stem,
        _ => base,
    };
    base.to_string()
}

/// Klipper's shutdown text is long; keep the first lines, without the "!! " prefixes.
fn klippy_message(msg: &str) -> String {
    let text: Vec<&str> =
        msg.lines().map(|l| l.trim_start_matches("!! ").trim()).filter(|l| !l.is_empty()).take(6).collect();
    let mut t = text.join("\n");
    if t.chars().count() > 400 {
        t = t.chars().take(400).collect::<String>() + "…";
    }
    t
}

fn local_tm(t: libc::time_t) -> Option<libc::tm> {
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    (!unsafe { libc::localtime_r(&t, &mut tm) }.is_null()).then_some(tm)
}

const MONTHS: [&str; 12] = ["янв", "фев", "мар", "апр", "мая", "июн", "июл", "авг", "сен", "окт", "ноя", "дек"];

/// Local wall time `secs` from now: "21:40", "завтра в 03:10", "2 дек в 03:10".
pub fn clock_after(secs: f64) -> String {
    let now = unsafe { libc::time(std::ptr::null_mut()) };
    let then = now + secs.max(0.0).round() as libc::time_t;
    let (Some(a), Some(b)) = (local_tm(now), local_tm(then)) else { return String::new() };
    let hm = format!("{:02}:{:02}", b.tm_hour, b.tm_min);
    // Days between the two local dates (noon of each, so DST shifts don't matter)
    let noon =
        |t: libc::time_t, tm: &libc::tm| t - (tm.tm_hour as libc::time_t - 12) * 3600 - tm.tm_min as libc::time_t * 60;
    let days = ((noon(then, &b) - noon(now, &a)) as f64 / 86400.0).round() as i64;
    match days {
        0 => hm,
        1 => format!("завтра в {hm}"),
        _ => format!("{} {} в {hm}", b.tm_mday, MONTHS[b.tm_mon.clamp(0, 11) as usize]),
    }
}

pub fn format_duration(secs: f64) -> String {
    let total = secs.max(0.0).round() as u64;
    let (h, m) = (total / 3600, (total % 3600) / 60);
    if h > 0 { format!("{h} ч {m:02} мин") } else { format!("{m} мин") }
}

thread_local! {
    /// What the UI last showed, to touch models and thumbnails only when something changed.
    static LAST: RefCell<(Vec<PrintObject>, String, String)> = const { RefCell::new((Vec::new(), String::new(), String::new())) };
}

/// Push a snapshot into the UI. Must run on the Slint event loop thread.
/// Returns true when the print reached a state worth waking the screen for.
pub fn apply(ui: &MainWindow, st: &PrinterState) -> bool {
    let p = ui.global::<Printer>();
    let (headline, kind) = st.headline();
    p.set_connected(st.connected);
    p.set_dryer_available(st.dryer_targets_known);
    p.set_state_text(headline.into());
    p.set_state_kind(kind.into());
    p.set_klippy_text(if st.connected { st.klippy_state.clone().into() } else { "нет связи".into() });
    p.set_nozzle_temp(st.nozzle.0);
    p.set_nozzle_target(st.nozzle.1);
    p.set_bed_temp(st.bed.0);
    p.set_bed_target(st.bed.1);
    p.set_chamber_temp(st.chamber.0);
    p.set_chamber_target(st.chamber.1);

    let active = !st.filename.is_empty()
        && matches!(st.print_state.as_str(), "printing" | "paused" | "complete" | "cancelled" | "error");
    p.set_job_active(active);
    p.set_job_running(st.job_running());
    p.set_filename(st.filename.clone().into());
    p.set_progress(if active { st.progress } else { 0.0 });
    p.set_layer(st.layer);
    p.set_total_layers(if active { st.total_layers } else { 0 });
    p.set_elapsed(if active { format_duration(st.print_duration).into() } else { "—".into() });
    let remaining = st.remaining_secs().filter(|_| st.job_running());
    p.set_remaining(remaining.map_or("—".into(), |r| format_duration(r).into()));
    // While paused the end keeps moving, so it is shown only while printing
    p.set_finish_at(match remaining {
        Some(r) if st.print_state == "printing" => clock_after(r).into(),
        _ => "".into(),
    });
    p.set_message(if st.ready() { st.message.clone().into() } else { "".into() });
    p.set_klippy_ready(st.ready());
    p.set_klippy_message(if st.ready() { "".into() } else { klippy_message(&st.klippy_message).into() });
    p.set_light_on(st.light);
    p.set_fan_part(st.fans[0]);
    p.set_fan_aux(st.fans[1]);
    p.set_fan_chamber(st.fans[2]);
    p.set_speed_factor((st.speed_factor * 100.0).round() as i32);
    p.set_flow_factor((st.extrude_factor * 100.0).round() as i32);
    p.set_filament_detected(st.filament_detected);
    p.set_runout(st.runout());
    p.set_resume_temp(st.resume_temp.round() as i32);
    let (finish_kind, finish_text) = st.finish().unwrap_or(("", String::new()));
    p.set_finish_kind(finish_kind.into());
    p.set_finish_text(finish_text.into());
    p.set_z_offset_text(format!("{:+.3}", st.z_offset).into());
    p.set_homed_all(["x", "y", "z"].iter().all(|a| st.homed.contains(a)));
    p.set_position(if st.homed.is_empty() {
        "Оси не запаркованы".into()
    } else {
        let [x, y, z] = st.position;
        format!("X {x:.1}  Y {y:.1}  Z {z:.2}").into()
    });

    let (bx, by) = st.bed_size;
    let objects: Vec<PrintObject> = if st.job_running() {
        st.objects
            .iter()
            .map(|o| {
                let [x0, y0, x1, y1] = o.bbox;
                PrintObject {
                    name: o.name.clone().into(),
                    title: object_title(&o.name).into(),
                    x: (x0 / bx) as f32,
                    y: (y0 / by) as f32,
                    w: ((x1 - x0) / bx) as f32,
                    h: ((y1 - y0) / by) as f32,
                    state: if st.excluded.contains(&o.name) {
                        "excluded"
                    } else if o.name == st.current_object {
                        "printing"
                    } else {
                        "waiting"
                    }
                    .into(),
                }
            })
            .collect()
    } else {
        Vec::new()
    };

    LAST.with(|last| {
        let mut last = last.borrow_mut();
        if last.0 != objects {
            p.set_objects(ModelRc::new(VecModel::from(objects.clone())));
            last.0 = objects;
        }
        // A new file: forget the previous print's thumbnail until the new one arrives.
        if last.1 != st.filename {
            p.set_job_has_thumb(false);
            last.1 = st.filename.clone();
        }
        let wake =
            last.2 != kind && !last.2.is_empty() && matches!(kind, "complete" | "error" | "paused" | "cancelled");
        last.2 = kind.to_string();
        wake
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn object_titles() {
        assert_eq!(object_title("CASE_BASE.STL_ID_0_COPY_0"), "case_base");
        assert_eq!(object_title("gear_m2.3mf_id_3_copy_1"), "gear_m2");
        assert_eq!(object_title("part1"), "part1");
    }
}
