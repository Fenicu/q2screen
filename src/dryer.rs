//! Filament drying with the chamber heater («Сушка» on the filament page).
//!
//! The spool stands on the bed with the lid closed; chamber and bed heat to the same
//! temperature, so nothing touching the spool is hotter than the air around it. The job is
//! kept in settings.json: if q2screen restarts it carries on, and if it was down when the time
//! ran out, the heaters go off as soon as it is back.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use slint::{ComponentHandle, ModelRc, VecModel};

use crate::link::Command;
use crate::material::Material;
use crate::settings::DryJob;
use crate::state::{PrinterState, clock_after, format_duration};
use crate::{DryPreset, Dryer, MainWindow, Printer};

/// QIDI's M141 caps the chamber here.
pub const MAX_TEMP: i32 = 65;
pub const MIN_TEMP: i32 = 35;
/// Klipper's idle_timeout on the Q2 turns the heaters off after 12 h without G-code.
pub const MAX_HOURS: i32 = 11;
/// After this long, a chamber target of 0 means someone turned the heat off elsewhere.
const GRACE_SECS: i64 = 60;

#[derive(Default)]
struct State {
    job: Option<DryJob>,
    send: Option<Rc<dyn Fn(Command)>>,
    timer: slint::Timer,
}

thread_local! {
    static S: RefCell<State> = RefCell::new(State::default());
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

pub fn init(ui: &MainWindow, job: Option<DryJob>) {
    let presets: Vec<DryPreset> = Material::ALL
        .iter()
        .map(|m| {
            let (temp, hours) = m.drying();
            DryPreset { name: m.name().into(), temp, hours }
        })
        .collect();
    ui.global::<Dryer>().set_presets(ModelRc::new(VecModel::from(presets)));
    choose(ui, job.map_or(Material::Abs, |j| j.material).index());
    S.with(|s| {
        let mut s = s.borrow_mut();
        s.job = job;
        let w = ui.as_weak();
        s.timer.start(slint::TimerMode::Repeated, Duration::from_secs(5), move || {
            if let Some(ui) = w.upgrade() {
                tick(&ui);
            }
        });
    });
    show(ui);
}

pub fn wire(ui: &MainWindow, send: Rc<dyn Fn(Command)>) {
    S.with(|s| s.borrow_mut().send = Some(send));
    let d = ui.global::<Dryer>();
    let w = ui.as_weak();
    d.on_choose(move |i| {
        if let Some(ui) = w.upgrade() {
            choose(&ui, i);
        }
    });
    let w = ui.as_weak();
    d.on_start(move || {
        if let Some(ui) = w.upgrade() {
            start(&ui);
        }
    });
    let w = ui.as_weak();
    d.on_stop(move || {
        if let Some(ui) = w.upgrade() {
            end(&ui, true, "Сушка остановлена");
        }
    });
}

/// A material's own temperature and time.
fn choose(ui: &MainWindow, index: i32) {
    let Some(m) = Material::from_index(index) else { return };
    let (t, h) = m.drying();
    let d = ui.global::<Dryer>();
    d.set_material(index);
    d.set_temp(t);
    d.set_hours(h);
}

fn send(cmd: Command) {
    if let Some(send) = S.with(|s| s.borrow().send.clone()) {
        send(cmd);
    }
}

fn persist(job: Option<DryJob>) {
    if let Some(d) = crate::bridge::display() {
        d.update_settings(|s| s.dry = job);
    }
}

fn start(ui: &MainWindow) {
    let p = ui.global::<Printer>();
    if p.get_job_running() {
        p.set_toast("Во время печати сушка недоступна".into());
        return;
    }
    let d = ui.global::<Dryer>();
    let Some(material) = Material::from_index(d.get_material()) else { return };
    let temp = d.get_temp().clamp(MIN_TEMP, MAX_TEMP);
    let hours = d.get_hours().clamp(1, MAX_HOURS);
    let job = DryJob { material, temp: temp as u32, start: now(), minutes: hours as u32 * 60 };
    send(Command::Gcode(format!("M141 S{temp}\nM140 S{temp}")));
    S.with(|s| s.borrow_mut().job = Some(job));
    persist(Some(job));
    p.set_toast(format!("Сушка {}: {temp}° на {hours} ч", material.name()).into());
    show(ui);
}

/// Stop drying; `heaters_off` sends M141/M140 S0 (not when a print took the heaters over).
fn end(ui: &MainWindow, heaters_off: bool, note: &str) {
    if S.with(|s| s.borrow_mut().job.take()).is_none() {
        return;
    }
    if heaters_off {
        send(Command::Gcode("M141 S0\nM140 S0".into()));
    }
    persist(None);
    ui.global::<Printer>().set_toast(note.into());
    show(ui);
}

fn tick(ui: &MainWindow) {
    let Some(job) = S.with(|s| s.borrow().job) else { return };
    if now() >= job.end() {
        end(ui, true, "Сушка закончена, нагрев выключен");
        crate::bridge::activity();
        return;
    }
    show(ui);
}

pub fn on_state(ui: &MainWindow, st: &PrinterState) {
    let Some(job) = S.with(|s| s.borrow().job) else { return };
    if st.job_running() {
        // A print started: its own temperatures win
        end(ui, false, "Сушка прервана: началась печать");
    } else if st.ready() && st.chamber.1 <= 0.0 && now() - job.start > GRACE_SECS {
        end(ui, true, "Сушка прервана: нагрев камеры выключили");
    }
}

fn show(ui: &MainWindow) {
    let d = ui.global::<Dryer>();
    let job = S.with(|s| s.borrow().job);
    d.set_active(job.is_some());
    let Some(job) = job else { return };
    let left = (job.end() - now()).max(0);
    let total = (job.minutes as i64 * 60).max(1);
    d.set_title(format!("{} · {}°", job.material.name(), job.temp).into());
    d.set_remaining(format!("осталось {}", format_duration(left as f64)).into());
    d.set_until(clock_after(left as f64).into());
    d.set_progress((1.0 - left as f32 / total as f32).clamp(0.0, 1.0));
}

/// Snapshot mode: a drying job started 1 h 20 min ago.
pub fn demo(ui: &MainWindow) {
    let job = DryJob { material: Material::Pa, temp: 65, start: now() - 80 * 60, minutes: 10 * 60 };
    S.with(|s| s.borrow_mut().job = Some(job));
    choose(ui, job.material.index());
    show(ui);
}
