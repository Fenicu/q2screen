//! The filament ran out mid-print: a guided change while the print waits on pause.
//!
//! Klipper pauses the print when the toolhead sensor goes empty. The screen then stays until
//! the print goes on or is cancelled — also once the sensor sees the new strand, which is
//! exactly when the user needs to know what comes next. Steps: unload the leftover (or say it
//! is already out), insert the new strand (loading starts by itself), load and purge, check the
//! colour (purge more if needed), resume.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::ComponentHandle;

use crate::link::Command;
use crate::state::PrinterState;
use crate::task::{self, Step};
use crate::{MainWindow, Runout};

/// How long the new strand must stay in the sensor before loading starts.
const SETTLE: Duration = Duration::from_secs(2);
/// G1 E10 F300, E-15, a pause, E-60 F1200
const UNLOAD_TIME: Duration = Duration::from_secs(8);
/// G1 E60 F300 + E30 F150
const LOAD_TIME: Duration = Duration::from_secs(24);
const MORE_TIME: Duration = Duration::from_secs(7);
const LOAD_MM: f32 = 90.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Stage {
    #[default]
    Unload,
    Insert,
    Load,
    Check,
    Resume,
}

impl Stage {
    fn key(self) -> &'static str {
        match self {
            Stage::Unload => "unload",
            Stage::Insert => "insert",
            Stage::Load => "load",
            Stage::Check => "check",
            Stage::Resume => "resume",
        }
    }
    fn index(self) -> usize {
        self as usize
    }
}

#[derive(Default)]
struct State {
    send: Option<Rc<dyn Fn(Command)>>,
    active: bool,
    step: Stage,
    /// The printer script in flight and when it started
    running: Option<(&'static str, Instant)>,
    /// Nozzle when the script began (for the heating bar)
    heat_from: f64,
    /// The leftover was pulled back by the printer (false: the user said it is out)
    unloaded: bool,
    inserted: Option<Instant>,
    /// Purges after the first load
    purges: u32,
    error: Option<String>,
    temp: i32,
    nozzle: (f64, f64),
    sensor: bool,
    timer: slint::Timer,
}

thread_local! {
    static S: RefCell<State> = RefCell::new(State::default());
}

fn act(w: &slint::Weak<MainWindow>, f: impl FnOnce(&MainWindow, &mut State)) {
    let Some(ui) = w.upgrade() else { return };
    S.with(|s| f(&ui, &mut s.borrow_mut()));
    show(&ui);
}

pub fn wire(ui: &MainWindow, send: Rc<dyn Fn(Command)>) {
    S.with(|s| s.borrow_mut().send = Some(send));
    let r = ui.global::<Runout>();
    let w = ui.as_weak();
    r.on_unload(move || {
        act(&w, |_, s| {
            if s.step == Stage::Unload && s.running.is_none() {
                let t = s.temp;
                run(
                    s,
                    "unload",
                    format!("MOVE_TO_TRASH\nM109 S{t}\nM83\nG1 E10 F300\nG1 E-15 F2400\nG4 P1500\nG1 E-60 F1200\nM400"),
                );
            }
        })
    });
    let w = ui.as_weak();
    r.on_skip_unload(move || {
        act(&w, |_, s| {
            if s.step == Stage::Unload && s.running.is_none() {
                s.step = Stage::Insert;
                s.error = None;
            }
        })
    });
    let w = ui.as_weak();
    r.on_load(move || {
        act(&w, |_, s| {
            if s.step == Stage::Insert && s.running.is_none() && s.sensor {
                load(s);
            }
        })
    });
    let w = ui.as_weak();
    r.on_more(move || {
        act(&w, |_, s| {
            if s.step == Stage::Check && s.running.is_none() {
                let t = s.temp;
                s.purges += 1;
                run(s, "more", format!("MOVE_TO_TRASH\nM109 S{t}\nM83\nG1 E30 F300\nG1 E-2 F1800\nM400"));
            }
        })
    });
    let w = ui.as_weak();
    r.on_resume(move || {
        act(&w, |_, s| {
            if s.step == Stage::Check && s.running.is_none() && s.sensor {
                s.error = None;
                s.step = Stage::Resume;
                if let Some(send) = &s.send {
                    send(Command::Resume);
                }
            }
        })
    });
}

fn run(s: &mut State, what: &'static str, script: String) {
    s.error = None;
    s.running = Some((what, Instant::now()));
    s.heat_from = s.nozzle.0;
    if let Some(send) = &s.send {
        send(Command::Script { tag: crate::link::ScriptTag::Runout(what), script });
    }
}

fn load(s: &mut State) {
    s.step = Stage::Load;
    let t = s.temp;
    run(s, "load", format!("MOVE_TO_TRASH\nM109 S{t}\nM83\nG1 E60 F300\nG1 E30 F150\nG1 E-2 F1800\nM400"));
}

pub fn on_state(ui: &MainWindow, st: &PrinterState) {
    let changed = S.with(|s| {
        let mut s = s.borrow_mut();
        s.nozzle = (st.nozzle.0 as f64, st.nozzle.1 as f64);
        let was = (s.active, s.step, s.sensor);
        s.sensor = st.filament_detected;
        if !st.ready() || st.print_state != "paused" {
            s.active = false;
            s.running = None;
            s.timer.stop();
        } else if !s.active {
            if st.runout() {
                let send = s.send.take();
                *s = State { send, active: true, nozzle: s.nozzle, sensor: false, ..State::default() };
                s.temp = if st.resume_temp > 0.0 { st.resume_temp.round() as i32 } else { 250 };
                let w = ui.as_weak();
                s.timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
                    if let Some(ui) = w.upgrade() {
                        show(&ui);
                    }
                });
            }
        } else if s.error.is_none() {
            if s.step == Stage::Unload && s.running.is_none() && s.sensor {
                // A strand in the sensor while unloading waits: the leftover is out and the
                // new one is in already
                s.step = Stage::Insert;
            }
            if s.step == Stage::Insert && s.running.is_none() {
                if !s.sensor {
                    s.inserted = None;
                } else if s.inserted.get_or_insert_with(Instant::now).elapsed() >= SETTLE {
                    load(&mut s);
                }
            }
        }
        was != (s.active, s.step, s.sensor)
    });
    if changed {
        show(ui);
    }
}

pub fn resume_failed(ui: &MainWindow, message: &str) -> bool {
    let handled = S.with(|s| {
        let mut s = s.borrow_mut();
        if !s.active || s.step != Stage::Resume {
            return false;
        }
        s.step = Stage::Check;
        s.error = Some(message.into());
        true
    });
    if handled {
        show(ui);
    }
    handled
}

pub fn on_script_done(ui: &MainWindow, tag: &str, error: Option<String>) {
    S.with(|s| {
        let mut s = s.borrow_mut();
        let what = tag;
        if s.running.map(|r| r.0) != Some(what) {
            return;
        }
        s.running = None;
        if let Some(e) = error {
            s.error = Some(e);
            if what == "load" {
                s.step = Stage::Insert;
                s.inserted = None;
            }
            return;
        }
        match what {
            "unload" => {
                s.unloaded = true;
                s.step = Stage::Insert;
                s.inserted = None;
            }
            "load" | "more" => s.step = Stage::Check,
            _ => {}
        }
    });
    show(ui);
}

/// Heating, then the moves by time: (bar 0..1, value).
fn script_progress(s: &State, length: Duration, mm: Option<f32>) -> (f32, String) {
    let Some((_, since)) = s.running else { return (0.0, String::new()) };
    let (now, target) = s.nozzle;
    if target > 0.0 && now < target - 3.0 {
        let span = (target - s.heat_from).max(1.0);
        return (((now - s.heat_from) / span * 0.3) as f32, format!("нагрев {}", task::temps(now, target)));
    }
    // Time spent heating counts as nothing here; restart the clock once it is hot
    let p = task::by_time(since, length + heat_secs(s));
    let value = mm.map_or(String::new(), |mm| format!("{:.0} / {mm:.0} мм", (p * mm).min(mm)));
    (0.3 + 0.7 * p, value)
}

/// Rough time the nozzle took to heat, so the bar does not jump ahead.
fn heat_secs(s: &State) -> Duration {
    let rise = (s.temp as f64 - s.heat_from).max(0.0);
    Duration::from_secs_f64(rise / 3.0)
}

fn show(ui: &MainWindow) {
    let r = ui.global::<Runout>();
    S.with(|s| {
        let s = s.borrow_mut();
        r.set_active(s.active);
        if !s.active {
            r.set_busy(false);
            return;
        }
        let names = ["Выгрузка остатка", "Вставьте новый пруток", "Загрузка и прочистка", "Проверьте, что цвет чистый", "Продолжение печати"];
        let mut steps: Vec<Step> = task::staged(&names, s.step.index(), s.error.is_some());
        if s.step.index() > 0 {
            steps[0].text = if s.unloaded { "Остаток выгружен".into() } else { "Остаток вынут".into() };
        }
        if s.step.index() > 1 {
            steps[1].text = "Новый пруток вставлен".into();
        }
        if s.step.index() > 2 {
            steps[2].text = if s.purges > 0 { format!("Загружен, прочищено ещё {} мм", s.purges * 30) } else { "Загружен и прочищен".into() };
        }
        let busy = s.running.is_some();
        let mut warn = false;
        let mut hint: String = match s.step {
            Stage::Unload if busy => {
                let (p, v) = script_progress(&s, UNLOAD_TIME, None);
                steps[0].progress = Some(p);
                steps[0].value = if v.is_empty() { "вытягиваю".into() } else { v };
                "Ничего делать не нужно: сопло греется и вытягивает остаток прутка.".into()
            }
            Stage::Unload => {
                "Нажмите «Выгрузить остаток»: сопло нагреется и вытянет кусок прутка из экструдера. \
                        Если остатка нет — «Уже вынут»."
                    .into()
            }
            Stage::Insert => {
                steps[1].value = if s.sensor { "датчик: есть".into() } else { "датчик: нет".into() };
                if s.sensor {
                    "Пруток на месте, загрузка начнётся через пару секунд…".into()
                } else if s.unloaded {
                    "Вытащите остаток прутка, вставьте новый в экструдер и протолкните до шестерёнок — загрузка начнётся сама.".into()
                } else {
                    "Вставьте новый пруток в экструдер и протолкните до шестерёнок — загрузка начнётся сама.".into()
                }
            }
            Stage::Load => {
                let (p, v) = script_progress(&s, LOAD_TIME, Some(LOAD_MM));
                steps[2].progress = Some(p);
                steps[2].value = v;
                "Ничего делать не нужно: пластик идёт через сопло в лоток.".into()
            }
            Stage::Check if busy => {
                let (p, v) = script_progress(&s, MORE_TIME, Some(30.0));
                steps[3].text = "Выдавливаю ещё".into();
                steps[3].progress = Some(p);
                steps[3].value = v;
                "Ничего делать не нужно: выдавливаю ещё 30 мм.".into()
            }
            Stage::Check if !s.sensor => {
                warn = true;
                "Датчик не видит пруток: проверьте, что он вставлен.".into()
            }
            Stage::Check => {
                "Посмотрите на пластик из сопла. Цвет чистый — «Продолжить печать», остался старый — «Ещё 30 мм».".into()
            }
            Stage::Resume => "Печать продолжается…".into(),
        };
        if let Some(e) = &s.error {
            hint = format!("Не получилось: {e}. Попробуйте ещё раз.");
            warn = true;
        }
        r.set_step(s.step.key().into());
        r.set_busy(busy);
        r.set_info(format!("на паузе · сопло {}", task::temps(s.nozzle.0, s.nozzle.1.max(s.temp as f64))).into());
        r.set_steps(task::model(&steps));
        r.set_hint(hint.into());
        r.set_hint_warn(warn);
    });
}

/// Snapshot mode: the runout screen at this step (unload | insert | load | check).
pub fn demo(ui: &MainWindow, step: &str) {
    S.with(|s| {
        let mut s = s.borrow_mut();
        s.active = true;
        s.temp = 260;
        s.nozzle = (259.0, 260.0);
        s.unloaded = true;
        s.step = match step {
            "insert" => Stage::Insert,
            "load" => Stage::Load,
            "check" => Stage::Check,
            _ => Stage::Unload,
        };
        s.sensor = s.step != Stage::Insert;
        if s.step == Stage::Load {
            s.heat_from = 259.0;
            s.running = Instant::now().checked_sub(Duration::from_secs(10)).map(|t| ("load", t));
        }
    });
    show(ui);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_load_never_repeats_until_requested() {
        let (ui, mut rx) = crate::flow_tests::setup();
        let mut st = crate::mock::state("runout");
        on_state(&ui, &st);
        st.filament_detected = true;
        on_state(&ui, &st);
        S.with(|s| s.borrow_mut().inserted = Instant::now().checked_sub(SETTLE));
        on_state(&ui, &st);
        on_script_done(&ui, "load", Some("failed".into()));
        on_state(&ui, &st);
        S.with(|s| s.borrow_mut().inserted = Instant::now().checked_sub(SETTLE));
        on_state(&ui, &st);
        assert_eq!(ui.global::<Runout>().get_step(), "insert");
        let mut count = 0;
        while let Ok(cmd) = rx.try_recv() {
            if matches!(cmd, Command::Script { .. }) {
                count += 1;
            }
        }
        assert_eq!(count, 1);
        ui.global::<Runout>().invoke_load();
        assert!(matches!(rx.try_recv(), Ok(Command::Script { .. })));
    }
}
