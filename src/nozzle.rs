//! Nozzle wipe («Очистить сопло» on the filament page), step by step.
//!
//! QIDI's `CLEAR_NOZZLE HOTEND=T` runs as one script: parks over the purge chute, heats to T
//! (M109), pushes 85 mm through, cools to T−30 with the part fan (target 140, then
//! TEMPERATURE_WAIT) and wipes on the silicone brush. Klipper says nothing along the way, so the
//! steps are read off the nozzle's target and temperature; the end of the script ends the wipe.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::ComponentHandle;

use crate::link::Command;
use crate::state::PrinterState;
use crate::task::{self, View};
use crate::{MainWindow, Printer};

const STEPS: [&str; 6] = [
    "Парковка над лотком",
    "Нагрев",
    "Выдавливание 85 мм",
    "Остывание с обдувом",
    "Протирка о щётку",
    "Нагрев выключен",
];
/// 5 mm at F80 and 80 mm at F300, plus the pauses
const PURGE: Duration = Duration::from_secs(22);
/// Ten strokes over the brush
const WIPE: Duration = Duration::from_secs(12);
/// CLEAR_NOZZLE's cooling target while it waits for T−30
const COOL_TARGET: f64 = 140.0;

#[derive(Default)]
struct State {
    send: Option<Rc<dyn Fn(Command)>>,
    /// Temperature of the wipe; None when no wipe is going on
    temp: Option<i32>,
    phase: usize,
    started: Option<Instant>,
    phase_since: Option<Instant>,
    /// Nozzle temperature when heating or cooling began
    from: f64,
    nozzle: (f64, f64),
    error: Option<String>,
    done: bool,
    timer: slint::Timer,
}

thread_local! {
    static S: RefCell<State> = RefCell::new(State::default());
}

pub fn wire(ui: &MainWindow, send: Rc<dyn Fn(Command)>) {
    S.with(|s| s.borrow_mut().send = Some(send));
    let w = ui.as_weak();
    ui.global::<Printer>().on_clean_nozzle(move |temp, prefix| {
        if let Some(ui) = w.upgrade()
            && ui.global::<crate::Printer>().get_can_start()
        {
            start(&ui, temp, &prefix);
        }
    });
}

fn start(ui: &MainWindow, temp: i32, prefix: &str) {
    if S.with(|s| s.borrow().temp.is_some() && !s.borrow().done && s.borrow().error.is_none()) {
        crate::task::open(ui, view());
        return;
    }
    let send = S.with(|s| {
        let mut s = s.borrow_mut();
        let nozzle = s.nozzle;
        *s = State { send: s.send.take(), temp: Some(temp), nozzle, ..State::default() };
        s.started = Some(Instant::now());
        s.phase_since = s.started;
        let w = ui.as_weak();
        s.timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
            if let Some(ui) = w.upgrade() {
                refresh(&ui);
            }
        });
        s.send.clone()
    });
    let script = format!("{prefix}CLEAR_NOZZLE HOTEND={temp}\nM104 S0\nM106 S0");
    if let Some(send) = send {
        send(Command::Script { tag: crate::link::ScriptTag::Nozzle, script });
    }
    task::open(ui, view());
}

fn enter(s: &mut State, phase: usize) {
    if phase > s.phase {
        s.phase = phase;
        s.phase_since = Some(Instant::now());
        s.from = s.nozzle.0;
    }
}

/// Moves the wipe on by what the nozzle does.
pub fn on_state(ui: &MainWindow, st: &PrinterState) {
    let moved = S.with(|s| {
        let mut s = s.borrow_mut();
        s.nozzle = (st.nozzle.0 as f64, st.nozzle.1 as f64);
        let Some(t) = s.temp else { return false };
        if s.done || s.error.is_some() {
            return false;
        }
        let t = t as f64;
        let (now, target) = s.nozzle;
        let before = s.phase;
        if (target - COOL_TARGET).abs() < 0.5 && s.phase >= 1 {
            enter(&mut s, 3);
        }
        match s.phase {
            0 if (target - t).abs() < 0.5 => enter(&mut s, 1),
            1 if now >= t - 2.0 => enter(&mut s, 2),
            3 if now <= t - 30.0 => enter(&mut s, 4),
            _ => {}
        }
        s.phase != before
    });
    if moved {
        refresh(ui);
    }
}

pub fn on_script_done(ui: &MainWindow, error: Option<String>) {
    S.with(|s| {
        let mut s = s.borrow_mut();
        s.timer.stop();
        match error {
            Some(e) => s.error = Some(e),
            None => {
                s.done = true;
                s.phase = STEPS.len();
            }
        }
    });
    refresh(ui);
}

fn refresh(ui: &MainWindow) {
    if S.with(|s| s.borrow().temp.is_some()) {
        task::show(ui, view());
    }
}

fn view() -> View {
    S.with(|s| {
        let s = s.borrow();
        let t = s.temp.unwrap_or(0);
        let mut steps = task::staged(&STEPS, s.phase, s.error.is_some());
        steps[1].text = format!("Нагрев до {t}°");
        let since = s.phase_since.unwrap_or_else(Instant::now);
        let (now, _) = s.nozzle;
        if let Some(step) = steps.get_mut(s.phase).filter(|_| s.error.is_none()) {
            match s.phase {
                1 => {
                    step.value = task::temps(now, t as f64);
                    let span = (t as f64 - s.from).max(1.0);
                    step.progress = Some(((now - s.from) / span) as f32);
                }
                2 => step.progress = Some(task::by_time(since, PURGE)),
                3 => {
                    step.value = task::temps(now, (t - 30) as f64);
                    let span = (s.from - (t - 30) as f64).max(1.0);
                    step.progress = Some(((s.from - now) / span) as f32);
                }
                4 => step.progress = Some(task::by_time(since, WIPE)),
                _ => {}
            }
        }
        let time = s.started.map(task::elapsed).unwrap_or_default();
        let (hint, state) = match (&s.error, s.done) {
            (Some(e), _) => (format!("Очистка прервалась: {e}"), "failed"),
            (None, true) => ("Сопло очищено, нагрев и обдув выключены.".to_string(), "done"),
            _ if s.phase <= 3 => (
                "Ничего делать не нужно. Сопло горячее, не трогайте его. Для остановки нажмите «СТОП».".to_string(),
                "running",
            ),
            _ => ("Ничего делать не нужно: сопло протирается о щётку.".to_string(), "running"),
        };
        View { title: "Очистка сопла".into(), info: format!("{t}° · {time}"), steps, hint, state }
    })
}

/// Snapshot mode: a wipe cooling down after the purge.
pub fn demo(ui: &MainWindow) {
    S.with(|s| {
        let mut s = s.borrow_mut();
        s.temp = Some(260);
        s.phase = 3;
        s.started = Instant::now().checked_sub(Duration::from_secs(100));
        s.phase_since = Some(Instant::now());
        s.from = 262.0;
        s.nozzle = (247.0, 140.0);
    });
    task::open(ui, view());
}
