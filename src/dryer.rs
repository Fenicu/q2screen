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
enum Phase {
    #[default]
    Running,
    Starting,
    Stopping,
    Failed,
}

#[derive(Default)]
struct State {
    phase: Phase,
    requested: i64,
    confirmed: bool,
    ready: bool,
    at_target: bool,
    off: bool,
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
            stop(&ui);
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
    if !p.get_can_start() || !p.get_dryer_available() {
        p.set_toast("Во время печати сушка недоступна".into());
        return;
    }
    let d = ui.global::<Dryer>();
    let Some(material) = Material::from_index(d.get_material()) else { return };
    let temp = d.get_temp().clamp(MIN_TEMP, MAX_TEMP);
    let hours = d.get_hours().clamp(1, MAX_HOURS);
    let job = DryJob { stopping: false, material, temp: temp as u32, start: now(), minutes: hours as u32 * 60 };
    S.with(|s| {
        let mut s = s.borrow_mut();
        s.job = Some(job);
        s.phase = Phase::Starting;
        s.requested = now();
        s.confirmed = false;
        s.at_target = false;
    });
    persist(Some(job));
    send(Command::Script { tag: crate::link::ScriptTag::DryStart, script: format!("M141 S{temp}\nM140 S{temp}") });
    show(ui);
}

fn stop(ui: &MainWindow) {
    let Some(mut job) = S.with(|s| s.borrow().job) else { return };
    if !ui.global::<Printer>().get_can_control() || ui.global::<Printer>().get_job_running() {
        return;
    }
    job.stopping = true;
    S.with(|s| {
        let mut s = s.borrow_mut();
        s.job = Some(job);
        s.phase = Phase::Stopping;
        s.confirmed = false;
        s.requested = now();
    });
    persist(Some(job));
    send(Command::Script { tag: crate::link::ScriptTag::DryStop, script: "M141 S0\nM140 S0".into() });
    show(ui);
}

fn finish(ui: &MainWindow, note: &str) {
    S.with(|s| {
        let mut s = s.borrow_mut();
        s.job = None;
        s.phase = Phase::Running;
    });
    persist(None);
    ui.global::<Printer>().set_toast(note.into());
    show(ui);
    crate::bridge::activity();
}

fn failed(ui: &MainWindow, reason: &str) {
    S.with(|s| s.borrow_mut().phase = Phase::Failed);
    ui.global::<Printer>().set_fault(format!("Сушка: {reason}. Проверьте нагрев камеры и стола.").into());
    show(ui);
}

pub fn completed(ui: &MainWindow, tag: crate::link::ScriptTag, error: Option<String>) {
    if !S.with(|s| {
        matches!(
            (&s.borrow().phase, tag),
            (Phase::Starting, crate::link::ScriptTag::DryStart) | (Phase::Stopping, crate::link::ScriptTag::DryStop)
        )
    }) {
        return;
    }
    if let Some(e) = error {
        return failed(ui, &e);
    }
    S.with(|s| s.borrow_mut().confirmed = true);
    tick(ui);
}

fn tick(ui: &MainWindow) {
    let Some(job) = S.with(|s| s.borrow().job) else { return };
    let (ready, pending, expired, confirmed, off, at_target, failed_before) = S.with(|s| {
        let s = s.borrow();
        (
            s.ready,
            matches!(s.phase, Phase::Starting | Phase::Stopping),
            now() - s.requested >= 30,
            s.confirmed,
            s.off,
            s.at_target,
            matches!(s.phase, Phase::Failed),
        )
    });
    if ready && pending && confirmed && job.stopping && off {
        return finish(ui, "Сушка завершена, нагрев выключен");
    }
    if ready && pending && confirmed && !job.stopping && at_target {
        S.with(|s| s.borrow_mut().phase = Phase::Running);
    } else if pending && expired {
        return failed(ui, "нет подтверждения");
    } else if ready && !pending && (!failed_before || !job.stopping) && (job.stopping || now() >= job.end()) {
        return stop(ui);
    }
    show(ui);
}

pub fn on_state(ui: &MainWindow, st: &PrinterState) {
    let ready = st.dryer_targets_known
        && st.ready()
        && !st.print_state.is_empty()
        && ui.global::<Printer>().get_control_enabled();
    let job = S.with(|s| {
        let mut s = s.borrow_mut();
        s.ready = ready;
        s.off = st.chamber.1 == 0.0 && st.bed.1 == 0.0;
        s.at_target = s.job.is_some_and(|j| st.chamber.1 == j.temp as f32 && st.bed.1 == j.temp as f32);
        s.job
    });
    let Some(job) = job else { return };
    if st.job_running() {
        finish(ui, "Сушка прервана: началась печать");
    } else if ready
        && S.with(|s| matches!(s.borrow().phase, Phase::Running))
        && !job.stopping
        && st.chamber.1 <= 0.0
        && now() - job.start > GRACE_SECS
    {
        if st.bed.1 == 0.0 {
            finish(ui, "Нагрев выключен");
        } else {
            stop(ui);
        }
    } else if ready {
        tick(ui);
    }
}

fn show(ui: &MainWindow) {
    let d = ui.global::<Dryer>();
    let job = S.with(|s| s.borrow().job);
    let label = S.with(|s| match s.borrow().phase {
        Phase::Starting => "Включаем нагрев…",
        Phase::Stopping => "Выключаем нагрев…",
        Phase::Failed => "Проверьте нагрев",
        Phase::Running => "",
    });
    d.set_pending(S.with(|s| matches!(s.borrow().phase, Phase::Starting | Phase::Stopping)));
    d.set_active(job.is_some());
    let Some(job) = job else { return };
    let left = (job.end() - now()).max(0);
    let total = (job.minutes as i64 * 60).max(1);
    d.set_title(format!("{} · {}°", job.material.name(), job.temp).into());
    d.set_remaining(if label.is_empty() {
        format!("осталось {}", format_duration(left as f64)).into()
    } else {
        label.into()
    });
    d.set_until(clock_after(left as f64).into());
    d.set_progress((1.0 - left as f32 / total as f32).clamp(0.0, 1.0));
}

/// Snapshot mode: a drying job started 1 h 20 min ago.
pub fn demo(ui: &MainWindow) {
    let job = DryJob { stopping: false, material: Material::Pa, temp: 65, start: now() - 80 * 60, minutes: 10 * 60 };
    S.with(|s| s.borrow_mut().job = Some(job));
    choose(ui, job.material.index());
    show(ui);
}
