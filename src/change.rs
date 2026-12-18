//! Guided filament change («Заменить пластик» on the filament page).
//!
//! Built on the printer's own macros: QIDI's `M603` heats, cuts the strand with the toolhead
//! cutter and pulls it back, QIDI's `M604` loads and purges 80 mm over the purge chute. In
//! between, the toolhead filament sensor tells when the old strand is out and the new one is in,
//! so loading starts by itself. Klipper's idle_timeout on the Q2 is 12 hours, so a change left
//! halfway turns the heater off here after a few minutes.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::{ComponentHandle, ModelRc, VecModel};

use crate::link::Command;
use crate::material::Material;
use crate::state::PrinterState;
use crate::{Change, MainWindow, MaterialItem, Printer};

/// How long the new strand must stay in the sensor before loading starts (time to push it
/// down to the extruder gears).
const INSERT_SETTLE: Duration = Duration::from_secs(2);
/// Heater off when the change has waited for the user this long.
const IDLE_HEATER_OFF: Duration = Duration::from_secs(5 * 60);
/// The nozzle wipe QIDI's M603 ends with: over the purge chute between `clear_x_position`
/// (88 on the Q2, PRINTER_PARAM) and 20 mm to the right.
const WIPE: &str = "G1 X108 F15000\nG1 X88 F5000\nG1 X108 F15000\nG1 X88 F5000\nG1 X108 F15000\nG1 X88 F5000";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Step {
    #[default]
    Closed,
    /// M603 is running
    Unloading,
    /// Waiting for the old strand to leave the sensor
    Remove,
    /// Waiting for the new strand
    Insert,
    /// M604 (or a further purge) is running
    Loading,
    /// Asking whether the colour is clean
    Check,
    /// Retract, heater off, wipe
    Finishing,
    Failed,
}

impl Step {
    pub fn as_str(self) -> &'static str {
        match self {
            Step::Closed => "",
            Step::Unloading => "unloading",
            Step::Remove => "remove",
            Step::Insert => "insert",
            Step::Loading => "loading",
            Step::Check => "check",
            Step::Finishing => "finishing",
            Step::Failed => "failed",
        }
    }

    fn parse(s: &str) -> Step {
        [Step::Unloading, Step::Remove, Step::Insert, Step::Loading, Step::Check, Step::Finishing, Step::Failed]
            .into_iter()
            .find(|st| st.as_str() == s)
            .unwrap_or(Step::Closed)
    }

    /// Waiting for the user, possibly with a hot nozzle.
    fn waits(self) -> bool {
        matches!(self, Step::Remove | Step::Insert | Step::Check)
    }
}

#[derive(Default)]
struct State {
    step: Step,
    /// What was in the printer; None = the extruder was empty, so only loading
    old: Option<Material>,
    new: Material,
    /// Nozzle °C for loading and purging: the hotter of the two, so the old plastic flows out
    purge: i32,
    /// Tag of the printer script in flight
    running: Option<&'static str>,
    /// Close as soon as the running script ends
    cancel: bool,
    since: Option<Instant>,
    /// When the sensor last saw a strand go in (Insert step)
    inserted: Option<Instant>,
    sensor: bool,
    heater_off: bool,
    error: String,
    send: Option<Rc<dyn Fn(Command)>>,
    timer: slint::Timer,
}

thread_local! {
    static S: RefCell<State> = RefCell::new(State::default());
}

/// Material list for the UI and what is in the printer now.
pub fn init(ui: &MainWindow, loaded: Option<Material>) {
    let c = ui.global::<Change>();
    let items: Vec<MaterialItem> =
        Material::ALL.iter().map(|m| MaterialItem { name: m.name().into(), nozzle: m.nozzle() }).collect();
    c.set_materials(ModelRc::new(VecModel::from(items)));
    c.set_loaded_index(loaded.map_or(-1, Material::index));
}

pub fn wire(ui: &MainWindow, send: Rc<dyn Fn(Command)>) {
    S.with(|s| s.borrow_mut().send = Some(send));
    let c = ui.global::<Change>();
    let w = ui.as_weak();
    c.on_begin(move |old, new| {
        if let Some(ui) = w.upgrade() {
            begin(&ui, old, new);
        }
    });
    let w = ui.as_weak();
    c.on_removed(move || {
        act(&w, |ui, s| {
            if s.step == Step::Remove {
                enter(s, Step::Insert);
                show(ui, s);
            }
        })
    });
    let w = ui.as_weak();
    c.on_load_now(move || {
        act(&w, |ui, s| {
            if s.step == Step::Insert && s.running.is_none() {
                start_load(ui, s);
            }
        })
    });
    let w = ui.as_weak();
    c.on_more(move || {
        act(&w, |ui, s| {
            if s.step == Step::Check && s.running.is_none() {
                s.heater_off = false;
                enter(s, Step::Loading);
                let script = format!("MOVE_TO_TRASH\nM83\nM109 S{}\nG1 E30 F300\nM400", s.purge);
                run(s, "more", script);
                show(ui, s);
            }
        })
    });
    let w = ui.as_weak();
    c.on_finish(move || {
        act(&w, |ui, s| {
            if s.step == Step::Check && s.running.is_none() {
                enter(s, Step::Finishing);
                run(s, "finish", format!("M83\nG1 E-2 F1800\nM104 S0\n{WIPE}\nM400"));
                show(ui, s);
            }
        })
    });
    let w = ui.as_weak();
    c.on_skip_load(move || {
        act(&w, |ui, s| {
            if s.step == Step::Insert && s.running.is_none() {
                gcode(s, "M104 S0");
                close(ui, s);
                ui.global::<Printer>().set_toast("Экструдер пуст, нагрев выключен".into());
            }
        })
    });
    let w = ui.as_weak();
    c.on_cancel(move || {
        act(&w, |ui, s| {
            if s.running.is_some() {
                // A running macro can't be stopped short of an emergency stop: finish it first
                s.cancel = true;
                show(ui, s);
            } else {
                gcode(s, "M104 S0");
                close(ui, s);
            }
        })
    });
}

fn act(w: &slint::Weak<MainWindow>, f: impl FnOnce(&MainWindow, &mut State)) {
    let Some(ui) = w.upgrade() else { return };
    S.with(|s| f(&ui, &mut s.borrow_mut()));
}

/// `old` / `new` are positions in [`Material::ALL`]; `old` < 0 = the extruder is empty.
fn begin(ui: &MainWindow, old: i32, new: i32) {
    if ui.global::<Printer>().get_job_running() {
        return;
    }
    S.with(|s| {
        let s = &mut *s.borrow_mut();
        if s.step != Step::Closed && s.step != Step::Failed {
            return;
        }
        s.old = Material::from_index(old);
        s.new = Material::from_index(new).unwrap_or_default();
        s.purge = s.old.map_or(s.new.nozzle(), |o| o.nozzle().max(s.new.nozzle()));
        s.cancel = false;
        s.heater_off = false;
        s.error.clear();
        match s.old {
            Some(o) => {
                enter(s, Step::Unloading);
                // M603 ends with the heater off; heat straight back up for the new strand
                run(s, "unload", format!("M603 S{}\nM104 S{}", o.nozzle(), s.purge));
            }
            None => {
                gcode(s, &format!("M104 S{}", s.purge));
                enter(s, Step::Insert);
            }
        }
        let w = ui.as_weak();
        s.timer.start(slint::TimerMode::Repeated, Duration::from_millis(500), move || {
            if let Some(ui) = w.upgrade() {
                tick(&ui);
            }
        });
        show(ui, s);
    });
}

/// Sensor and connection from every status update.
pub fn on_state(ui: &MainWindow, st: &PrinterState) {
    S.with(|s| {
        let s = &mut *s.borrow_mut();
        let was = s.sensor;
        s.sensor = st.filament_detected;
        if s.step == Step::Closed {
            return;
        }
        if s.running.is_some() && !st.connected {
            s.running = None;
            fail(ui, s, "связь с принтером прервалась".into());
            return;
        }
        match s.step {
            Step::Remove if !s.sensor => {
                enter(s, Step::Insert);
                show(ui, s);
            }
            Step::Insert if s.sensor && !was => s.inserted = Some(Instant::now()),
            Step::Insert if !s.sensor => s.inserted = None,
            _ => {}
        }
    });
}

/// A script sent with [`Command::Script`] has finished.
pub fn on_script_done(ui: &MainWindow, tag: &str, error: Option<String>) {
    S.with(|s| {
        let s = &mut *s.borrow_mut();
        if s.running != Some(tag) {
            return;
        }
        s.running = None;
        if let Some(e) = error {
            fail(ui, s, e);
            return;
        }
        match tag {
            "unload" => save_loaded(ui, None),
            "load" => save_loaded(ui, Some(s.new)),
            _ => {}
        }
        if s.cancel {
            gcode(s, "M104 S0");
            close(ui, s);
            return;
        }
        match tag {
            // The cut strand may already be out of the sensor
            "unload" => enter(s, if s.sensor { Step::Remove } else { Step::Insert }),
            "load" | "more" => enter(s, Step::Check),
            _ => {
                let name = s.new.name();
                close(ui, s);
                ui.global::<Printer>().set_toast(format!("Заряжен {name}").into());
                return;
            }
        }
        show(ui, s);
    });
}

fn tick(ui: &MainWindow) {
    S.with(|s| {
        let s = &mut *s.borrow_mut();
        if s.step == Step::Insert
            && s.sensor
            && s.running.is_none()
            && s.inserted.is_some_and(|t| t.elapsed() >= INSERT_SETTLE)
        {
            start_load(ui, s);
            return;
        }
        if s.step.waits() && !s.heater_off && s.since.is_some_and(|t| t.elapsed() >= IDLE_HEATER_OFF) {
            gcode(s, "M104 S0");
            s.heater_off = true;
            show(ui, s);
        }
    });
}

fn start_load(ui: &MainWindow, s: &mut State) {
    s.heater_off = false;
    enter(s, Step::Loading);
    run(s, "load", format!("M604 S{}", s.purge));
    show(ui, s);
}

fn enter(s: &mut State, step: Step) {
    s.step = step;
    s.since = Some(Instant::now());
    s.inserted = None;
}

fn fail(ui: &MainWindow, s: &mut State, error: String) {
    log::warn!("filament change failed: {error}");
    gcode(s, "M104 S0");
    s.error = error;
    s.cancel = false;
    enter(s, Step::Failed);
    show(ui, s);
}

fn close(ui: &MainWindow, s: &mut State) {
    s.step = Step::Closed;
    s.running = None;
    s.cancel = false;
    s.timer.stop();
    show(ui, s);
}

fn run(s: &mut State, tag: &'static str, script: String) {
    s.running = Some(tag);
    if let Some(send) = &s.send {
        send(Command::Script { tag: crate::link::ScriptTag::Change(tag), script });
    }
}

fn gcode(s: &State, script: &str) {
    if let Some(send) = &s.send {
        send(Command::Gcode(script.into()));
    }
}

fn save_loaded(ui: &MainWindow, m: Option<Material>) {
    ui.global::<Change>().set_loaded_index(m.map_or(-1, Material::index));
    if let Some(d) = crate::bridge::display() {
        d.update_settings(|st| st.loaded = m);
    }
}

fn text(s: &State) -> String {
    let new = s.new.name();
    match s.step {
        Step::Closed => String::new(),
        Step::Unloading => format!(
            "Нагреваю до {}°, отрезаю пруток и вытягиваю его из экструдера.",
            s.old.map_or(s.purge, Material::nozzle)
        ),
        Step::Remove => "Вытащите остаток старого прутка из экструдера.".into(),
        Step::Insert => {
            format!("Вставьте пруток {new} в экструдер и протолкните до шестерёнок: загрузка начнётся сама.")
        }
        Step::Loading if s.running == Some("more") => "Выдавливаю ещё 30 мм.".into(),
        Step::Loading => format!("Загружаю и прочищаю сопло: 80 мм при {}°.", s.purge),
        Step::Check => format!("Из сопла идёт чистый {new}? Если видна старая пластмасса, выдавите ещё."),
        Step::Finishing => "Втягиваю пруток, выключаю нагрев и вытираю сопло.".into(),
        Step::Failed => format!("Не получилось: {}", s.error),
    }
}

fn show(ui: &MainWindow, s: &State) {
    let c = ui.global::<Change>();
    c.set_step(s.step.as_str().into());
    c.set_text(text(s).into());
    c.set_busy(s.running.is_some());
    c.set_cancelling(s.cancel);
    c.set_heater_off(s.heater_off);
    c.set_unload_skipped(s.old.is_none());
    c.set_title(
        match s.old {
            Some(o) => format!("{} → {}", o.name(), s.new.name()),
            None => format!("Загрузка {}", s.new.name()),
        }
        .into(),
    );
}

/// `--snapshot --change STEP`: show one step of an ABS → PLA change.
pub fn preview(ui: &MainWindow, step: &str) {
    let c = ui.global::<Change>();
    if step == "setup" {
        c.set_old_index(Material::Abs.index());
        c.set_new_index(Material::Pla.index());
        c.set_step("setup".into());
        return;
    }
    let step = Step::parse(step);
    let s = State {
        step,
        old: Some(Material::Abs),
        new: Material::Pla,
        purge: 260,
        running: match step {
            Step::Unloading => Some("unload"),
            Step::Loading => Some("load"),
            Step::Finishing => Some("finish"),
            _ => None,
        },
        error: "Must home axis first".into(),
        ..Default::default()
    };
    show(ui, &s);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_round_trip() {
        for st in
            [Step::Unloading, Step::Remove, Step::Insert, Step::Loading, Step::Check, Step::Finishing, Step::Failed]
        {
            assert_eq!(Step::parse(st.as_str()), st);
        }
        assert_eq!(Step::parse("setup"), Step::Closed);
    }
}

#[cfg(test)]
mod flow_tests {
    use std::rc::Rc;

    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{Platform, WindowAdapter};

    use super::*;

    struct TestPlatform(Rc<MinimalSoftwareWindow>);

    impl Platform for TestPlatform {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }

    type Sent = Rc<RefCell<Vec<Command>>>;

    fn setup(loaded: Option<Material>) -> (MainWindow, Sent) {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let _ = slint::platform::set_platform(Box::new(TestPlatform(window)));
        let ui = MainWindow::new().unwrap();
        init(&ui, loaded);
        let sent: Sent = Rc::default();
        let log = sent.clone();
        wire(&ui, Rc::new(move |c| log.borrow_mut().push(c)));
        (ui, sent)
    }

    fn printer(sensor: bool) -> PrinterState {
        PrinterState { connected: true, filament_detected: sensor, ..Default::default() }
    }

    /// The last command, as text: a script's G-code, or plain G-code.
    fn last(sent: &Sent) -> String {
        match sent.borrow().last() {
            Some(Command::Script { tag: crate::link::ScriptTag::Change(tag), script }) => format!("{tag}: {script}"),
            Some(Command::Gcode(g)) => format!("gcode: {g}"),
            other => format!("{other:?}"),
        }
    }

    #[test]
    fn abs_to_pla() {
        let (ui, sent) = setup(Some(Material::Abs));
        let c = ui.global::<Change>();
        on_state(&ui, &printer(true));

        c.invoke_begin(Material::Abs.index(), Material::Pla.index());
        assert_eq!(c.get_step(), "unloading");
        assert_eq!(c.get_title(), "ABS/ASA → PLA");
        // Unload at the old temperature, then keep the nozzle hot for purging ABS out with PLA
        assert_eq!(last(&sent), "unload: M603 S260\nM104 S260");

        on_script_done(&ui, "unload", None);
        assert_eq!(c.get_step(), "remove");
        assert_eq!(c.get_loaded_index(), -1);

        on_state(&ui, &printer(false));
        assert_eq!(c.get_step(), "insert");

        // New strand seen: loading waits until it has stayed in for a moment
        on_state(&ui, &printer(true));
        tick(&ui);
        assert_eq!(c.get_step(), "insert");
        S.with(|s| s.borrow_mut().inserted = Some(Instant::now() - INSERT_SETTLE));
        tick(&ui);
        assert_eq!(c.get_step(), "loading");
        assert_eq!(last(&sent), "load: M604 S260");

        on_script_done(&ui, "load", None);
        assert_eq!(c.get_step(), "check");
        assert_eq!(c.get_loaded_index(), Material::Pla.index());

        c.invoke_more();
        assert_eq!(c.get_step(), "loading");
        assert!(last(&sent).starts_with("more: MOVE_TO_TRASH\nM83\nM109 S260\nG1 E30"));
        on_script_done(&ui, "more", None);
        assert_eq!(c.get_step(), "check");

        c.invoke_finish();
        assert_eq!(c.get_step(), "finishing");
        assert!(last(&sent).starts_with("finish: M83\nG1 E-2 F1800\nM104 S0\n"));
        on_script_done(&ui, "finish", None);
        assert_eq!(c.get_step(), "");
        assert_eq!(ui.global::<Printer>().get_toast(), "Заряжен PLA");
    }

    #[test]
    fn empty_extruder_only_loads() {
        let (ui, sent) = setup(None);
        let c = ui.global::<Change>();
        on_state(&ui, &printer(false));
        c.invoke_begin(-1, Material::Pa.index());
        assert_eq!(c.get_step(), "insert");
        assert!(c.get_unload_skipped());
        assert_eq!(last(&sent), "gcode: M104 S270");
        c.invoke_load_now();
        assert_eq!(last(&sent), "load: M604 S270");
    }

    #[test]
    fn cancel_waits_for_the_running_macro() {
        let (ui, sent) = setup(Some(Material::Pla));
        let c = ui.global::<Change>();
        on_state(&ui, &printer(true));
        c.invoke_begin(Material::Pla.index(), Material::Petg.index());
        c.invoke_cancel();
        assert_eq!(c.get_step(), "unloading");
        assert!(c.get_cancelling());
        on_script_done(&ui, "unload", None);
        assert_eq!(c.get_step(), "");
        assert_eq!(last(&sent), "gcode: M104 S0");
    }

    #[test]
    fn klipper_error_and_lost_link_stop_the_change() {
        let (ui, sent) = setup(Some(Material::Abs));
        let c = ui.global::<Change>();
        on_state(&ui, &printer(true));
        c.invoke_begin(Material::Abs.index(), Material::Abs.index());
        on_script_done(&ui, "unload", Some("Must home axis first".into()));
        assert_eq!(c.get_step(), "failed");
        assert_eq!(c.get_text(), "Не получилось: Must home axis first");
        assert_eq!(last(&sent), "gcode: M104 S0");

        c.invoke_cancel();
        assert_eq!(c.get_step(), "");
        c.invoke_begin(Material::Abs.index(), Material::Abs.index());
        on_state(&ui, &PrinterState { connected: false, ..printer(true) });
        assert_eq!(c.get_step(), "failed");
    }

    #[test]
    fn heater_goes_off_while_nobody_comes() {
        let (ui, sent) = setup(Some(Material::Abs));
        let c = ui.global::<Change>();
        on_state(&ui, &printer(true));
        c.invoke_begin(Material::Abs.index(), Material::Pla.index());
        on_script_done(&ui, "unload", None);
        assert_eq!(c.get_step(), "remove");
        S.with(|s| s.borrow_mut().since = Some(Instant::now() - IDLE_HEATER_OFF));
        tick(&ui);
        assert!(c.get_heater_off());
        assert_eq!(last(&sent), "gcode: M104 S0");
    }
}
