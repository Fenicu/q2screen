//! Stock QIDI full calibration, independent Z drives and a four-point survey without saving changes.
use crate::{
    Level, MainWindow, Printer,
    link::{CalInfo, Command, ScriptTag},
    state::PrinterState,
};
use slint::ComponentHandle;
use std::{cell::RefCell, fmt::Write, rc::Rc};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Tilt,
    Service,
    Auto,
    Corners,
}

/// Klipper reports bed_screws in front-left, front-right, rear-right, rear-left order.
/// Only use validated positions inside the configured probing envelope of a Q2.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Layout([(f64, f64); 4]);

// Shared cold preparation. Klipper stops the script on any failed homing or probe.
const LEVEL_Z: &str = "G28\nZ_TILT_ADJUST PROBE_SPEED=2\nG28\nM400";

impl Layout {
    pub fn from_settings(settings: &serde_json::Value) -> Option<Self> {
        let pair = |v: &serde_json::Value| Some((v.get(0)?.as_f64()?, v.get(1)?.as_f64()?));
        let screws = &settings["bed_screws"];
        let probe = &settings["probe_air"];
        if screws.get("screw5").is_some()
            || !settings["respond"].is_object()
            || probe["x_offset"].as_f64()? != 0.0
            || probe["y_offset"].as_f64()? != 0.0
        {
            return None;
        }
        let min = pair(&settings["bed_mesh"]["mesh_min"])?;
        let max = pair(&settings["bed_mesh"]["mesh_max"])?;
        let mut points = [(0., 0.); 4];
        for (i, p) in points.iter_mut().enumerate() {
            let (x, y) = pair(&screws[format!("screw{}", i + 1)])?;
            if !(min.0.max(10.)..=max.0.min(260.)).contains(&x) || !(min.1.max(10.)..=max.1.min(260.)).contains(&y) {
                return None;
            }
            *p = (x, y);
        }
        let [fl, fr, rr, rl] = points;
        (fl.0.max(rl.0) < fr.0.min(rr.0) && fl.1.max(fr.1) < rl.1.min(rr.1)).then_some(Self(points))
    }

    pub fn demo() -> Self {
        Self([(30., 30.), (240., 30.), (240., 240.), (30., 240.)])
    }

    pub fn script(self) -> String {
        // One serialized job. No heater, mesh, offset, screw adjustment or save commands.
        let mut s = format!("{LEVEL_Z}\nG90\nG1 Z10 F600\n");
        for (i, (x, y)) in self.0.iter().enumerate() {
            writeln!(
                s,
                "G1 X{x:.3} Y{y:.3} F6000\nM400\nM118 Q2SCREEN_CORNER_{}\nPROBE PROBE_SPEED=2\nG1 Z10 F600",
                i + 1
            )
            .unwrap();
        }
        s.push_str("M400\nM118 Q2SCREEN_CORNER_END");
        s
    }
}

impl Action {
    pub fn allowed(self, st: &PrinterState) -> bool {
        if !st.ready()
            || !st.idle
            || st.manual_level
            || !matches!(st.print_state.as_str(), "standby" | "complete" | "cancelled")
        {
            return false;
        }
        match self {
            Self::Auto => st.tilt.is_some() && st.air_probe,
            Self::Tilt | Self::Corners | Self::Service => {
                st.tilt.is_some()
                    && st.nozzle.0 <= 50.
                    && st.air_probe
                    && st.probe_clearance
                    && st.nozzle.1 == 0.
                    && st.bed.1 == 0.
                    && st.chamber.1 == 0.
            }
        }
    }
}

#[derive(Default)]
struct Survey {
    results: Vec<f64>,
    awaiting: bool,
    complete: bool,
    invalid: bool,
}

impl Survey {
    fn read(&mut self, line: &str) {
        let line = line.trim();
        if let Some((_, marker)) = line.split_once("Q2SCREEN_CORNER_") {
            if self.awaiting || self.complete {
                self.invalid = true;
            }
            if marker == "END" {
                self.complete = self.results.len() == 4;
                self.invalid |= !self.complete;
            } else if marker.parse::<usize>().ok() == Some(self.results.len() + 1) && self.results.len() < 4 {
                self.awaiting = true;
            } else {
                self.invalid = true;
            }
        } else if let Some((_, value)) = line.split_once("Result is z=") {
            // Ignore homing output before the first marker. Never use individual probe samples.
            if !self.awaiting {
                if !self.results.is_empty() {
                    self.invalid = true;
                }
                return;
            }
            self.awaiting = false;
            if let Some(z) = value.trim().parse::<f64>().ok().filter(|z| z.is_finite()) {
                self.results.push(z);
            } else {
                self.invalid = true;
            }
        }
    }
    fn values(&self) -> Option<[f64; 4]> {
        if self.invalid || !self.complete || self.awaiting {
            return None;
        }
        self.results.as_slice().try_into().ok()
    }
}

#[derive(Default)]
struct State {
    layout: Option<Layout>,
    current: Option<Action>,
    survey: Survey,
    mesh_measured: bool,
}
thread_local! { static STATE:RefCell<State>=RefCell::new(State::default()); }

pub fn configure(ui: &MainWindow, info: &CalInfo) {
    STATE.with(|s| s.borrow_mut().layout = info.corners);
    let l = ui.global::<Level>();
    l.set_layout_known(info.corners.is_some());
    l.set_auto_supported(info.qidi_auto);
    l.set_sync_supported(info.qidi_sync);
}

pub fn wire(ui: &MainWindow, send: Rc<dyn Fn(Command)>) {
    let weak = ui.as_weak();
    ui.global::<Level>().on_run(move |kind| {
        let Some(ui) = weak.upgrade() else { return };
        let l = ui.global::<Level>();
        if !ui.global::<Printer>().get_can_start() || !l.get_idle() {
            return;
        }
        let (action, script, note) = match kind.as_str() {
            "tilt" if l.get_can_tilt() => (Action::Tilt, LEVEL_Z.to_string(), "Парковка перед выравниванием…"),
            "service" if l.get_can_service() => {
                (Action::Service, "M4031\nG28\nM400".to_string(), "Механическая синхронизация Z…")
            }
            "auto" if l.get_can_auto() => (Action::Auto, "M4029".to_string(), "Подготовка и нагрев…"),
            "corners" if l.get_can_probe() => {
                let Some(layout) = STATE.with(|s| s.borrow().layout) else { return };
                (Action::Corners, layout.script(), "Парковка перед выравниванием…")
            }
            _ => return,
        };
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.current = Some(action);
            s.survey = Survey::default();
            s.mesh_measured = false;
        });
        l.set_pending(true);
        l.set_show_results(false);
        l.set_note(note.into());
        send(Command::Script { tag: ScriptTag::Level(action), script });
    });
}

pub fn state(ui: &MainWindow, st: &PrinterState) {
    let l = ui.global::<Level>();
    l.set_idle(st.idle && !st.manual_level && matches!(st.print_state.as_str(), "standby" | "complete" | "cancelled"));
    l.set_tilt_supported(st.tilt.is_some());
    l.set_applied(st.tilt == Some(true));
    l.set_air_probe(st.air_probe);
    l.set_clearance(st.probe_clearance);
    l.set_manual(st.manual_level);
    if !st.ready() {
        l.set_layout_known(false);
        l.set_auto_supported(false);
        l.set_sync_supported(false);
        let current = STATE.with(|s| s.borrow().current);
        if let Some(action) = current {
            done(ui, action, Some("Klipper отключился".into()));
        }
    }
}

pub fn response(ui: &MainWindow, line: &str) {
    let l = ui.global::<Level>();
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        if matches!(s.current, Some(Action::Tilt | Action::Corners))
            && s.survey.results.is_empty()
            && !s.survey.awaiting
        {
            if line.contains("probe at ") {
                l.set_note("Проверка наклона стола…".into());
            } else if line.contains("Making the following Z adjustments") {
                l.set_note("Коррекция Z и повторная парковка…".into());
            }
        }
        match s.current {
            Some(Action::Corners) => {
                s.survey.read(line);
                if s.survey.awaiting {
                    l.set_note(format!("Измеряем угол {} из 4…", s.survey.results.len() + 1).into());
                }
            }
            Some(Action::Auto) => {
                let note = if line.ends_with("Position init complete") {
                    "Очистка сопла…"
                } else if line.ends_with("Nozzle cooled") {
                    "Выравнивание приводов Z…"
                } else if line.ends_with("Bed mesh calibrate complete") {
                    s.mesh_measured = true;
                    "Сохранение сетки и перезапуск…"
                } else if line.contains("probe at ") {
                    "Измерение поверхности…"
                } else {
                    return;
                };
                l.set_note(note.into());
            }
            _ => {}
        }
    });
}

pub fn display(ui: &MainWindow, values: [f64; 4]) {
    let l = ui.global::<Level>();
    let avg = values.iter().sum::<f64>() / 4.;
    let span = values.into_iter().fold(f64::NEG_INFINITY, f64::max) - values.into_iter().fold(f64::INFINITY, f64::min);
    l.set_offsets(values.map(|z| slint::SharedString::from(format!("{:+.3}", z - avg))).into());
    l.set_span(format!("{span:.3} мм").into());
    l.set_show_results(true);
}

pub fn done(ui: &MainWindow, a: Action, error: Option<String>) {
    let l = ui.global::<Level>();
    let Some((values, measured, corner)) = STATE.with(|s| {
        let mut s = s.borrow_mut();
        if s.current != Some(a) {
            return None;
        }
        s.current = None;
        let corner = (s.survey.awaiting && !s.survey.invalid).then(|| s.survey.results.len());
        Some((s.survey.values(), s.mesh_measured, corner))
    }) else {
        return;
    };
    l.set_pending(false);
    if let Some(e) = error {
        if e.contains("No trigger on probe after full movement") {
            let at = if a == Action::Corners {
                corner
                    .and_then(|i| ["спереди слева", "спереди справа", "сзади справа", "сзади слева"].get(i))
                    .map(|name| format!(" ({name})"))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            l.set_note("Датчик не сработал. Замер остановлен.".into());
            ui.global::<Printer>().set_fault(format!(
                "Датчик не сработал{at}. Достигнут предел Z. Не перемещайте головку по X/Y, пока не проверите зазор между соплом и столом. Проверьте наклон стола и датчик.\n{e}"
            ).into());
            return;
        }
        let text = if measured {
            "Сетка измерена. Проверьте сохранение после перезапуска."
        } else {
            "Операция прервана. Проверьте принтер."
        };
        l.set_note(text.into());
        ui.global::<Printer>().set_fault(format!("{text}\n{e}").into());
        return;
    }
    let note = match a {
        Action::Tilt if l.get_applied() => "Наклон по Z скорректирован.",
        Action::Tilt => "Коррекция Z не подтверждена.",
        Action::Service => "Синхронизация завершена. Проверьте наклон по Z.",
        Action::Auto => "После перезапуска проверьте новую сетку.",
        Action::Corners => {
            if let Some(v) = values {
                display(ui, v);
                "Последний замер четырёх углов"
            } else {
                "Не получены все четыре замера."
            }
        }
    };
    l.set_note(note.into());
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_validated_layout_can_generate_motion() {
        let mut v = serde_json::json!({"bed_screws":{"screw1":[30,30],"screw2":[240,30],"screw3":[240,240],"screw4":[30,240]},
            "probe_air":{"x_offset":0,"y_offset":0},"respond":{},"bed_mesh":{"mesh_min":[10,10],"mesh_max":[260,260]}});
        assert_eq!(Layout::from_settings(&v), Some(Layout::demo()));
        v["bed_screws"]["screw2"] = serde_json::json!([290, 30]);
        assert!(Layout::from_settings(&v).is_none());
        v["bed_screws"]["screw2"] = serde_json::json!([30, 30]);
        assert!(Layout::from_settings(&v).is_none());
    }
    #[test]
    fn rejects_duplicates_missing_points_and_invalid_samples() {
        for invalid in ["// Result is z=NaN", "// Result is z=0.1\n// Result is z=0.3", "echo: Q2SCREEN_CORNER_1", ""] {
            let mut s = Survey::default();
            for i in 1..=4 {
                s.read(&format!("echo: Q2SCREEN_CORNER_{i}"));
                for line in (if i == 2 { invalid } else { "// Result is z=0.2" }).lines() {
                    s.read(line);
                }
            }
            s.read("echo: Q2SCREEN_CORNER_END");
            assert!(s.values().is_none());
        }
    }
}
