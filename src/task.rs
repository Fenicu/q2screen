//! Longer printer jobs shown step by step (the `Task` overlay: nozzle wipe, calibrations) and
//! the busy line in the header for any command from the screen that takes a while.
//!
//! A job module (nozzle.rs, calib.rs) works out where it is and calls [`show`] with the whole
//! picture; this module only puts it on screen. The header shows the job's current step while
//! the overlay is hidden, or "Парковка · 12 с" for a plain command started with
//! [`start_busy`] and ended with [`end_busy`].

use std::cell::RefCell;
use std::time::{Duration, Instant};

use slint::{ComponentHandle, ModelRc, VecModel};

use crate::{MainWindow, Printer, Task, TaskStep};

/// One line of the step list.
#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub text: String,
    /// done | now | todo | fail
    pub state: &'static str,
    /// Live reading of the current step: "212° → 260°"
    pub value: String,
    /// 0..1 draws a bar under way; None, no bar
    pub progress: Option<f32>,
}

impl Step {
    pub fn new(text: impl Into<String>, state: &'static str) -> Self {
        Step { text: text.into(), state, value: String::new(), progress: None }
    }
}

/// Steps before `current` done, `current` now (or failed), the rest still to come;
/// `current == names.len()` means all done.
pub fn staged(names: &[&str], current: usize, failed: bool) -> Vec<Step> {
    names
        .iter()
        .enumerate()
        .map(|(i, n)| {
            let state = match i.cmp(&current) {
                std::cmp::Ordering::Less => "done",
                std::cmp::Ordering::Equal if failed => "fail",
                std::cmp::Ordering::Equal => "now",
                std::cmp::Ordering::Greater => "todo",
            };
            Step::new(*n, state)
        })
        .collect()
}

pub fn model(steps: &[Step]) -> ModelRc<TaskStep> {
    let rows: Vec<TaskStep> = steps
        .iter()
        .map(|s| TaskStep {
            text: s.text.clone().into(),
            state: s.state.into(),
            value: s.value.clone().into(),
            progress: s.progress.map_or(-1.0, |p| p.clamp(0.0, 1.0)),
        })
        .collect();
    ModelRc::new(VecModel::from(rows))
}

/// "212° → 260°"
pub fn temps(now: f64, target: f64) -> String {
    format!("{:.0}° → {:.0}°", now, target)
}

/// "1 мин 40 с", "35 с"
pub fn elapsed(since: Instant) -> String {
    let s = since.elapsed().as_secs();
    if s >= 60 { format!("{} мин {:02} с", s / 60, s % 60) } else { format!("{s} с") }
}

/// Share of `total` gone since `since`, for steps that take a known time.
pub fn by_time(since: Instant, total: Duration) -> f32 {
    (since.elapsed().as_secs_f32() / total.as_secs_f32()).min(0.97)
}

/// Everything the overlay shows. `state`: running | done | failed.
pub struct View {
    pub title: String,
    pub info: String,
    pub steps: Vec<Step>,
    pub hint: String,
    pub state: &'static str,
}

#[derive(Default)]
struct State {
    /// The job's title and current step, for the header while it runs
    job: Option<String>,
    /// A plain command running: its label and start
    busy: Option<(String, Instant)>,
    timer: slint::Timer,
}

thread_local! {
    static S: RefCell<State> = RefCell::new(State::default());
}

pub fn wire(ui: &MainWindow) {
    let w = ui.as_weak();
    ui.global::<Task>().on_close(move || {
        if let Some(ui) = w.upgrade() {
            close(&ui);
        }
    });
    let w = ui.as_weak();
    S.with(|s| {
        s.borrow().timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
            if let Some(ui) = w.upgrade() {
                header(&ui);
            }
        })
    });
}

/// Open the overlay with a new job.
pub fn open(ui: &MainWindow, view: View) {
    ui.global::<Task>().set_shown(true);
    show(ui, view);
}

/// Update the job on screen (the overlay stays open or hidden as it is).
pub fn show(ui: &MainWindow, view: View) {
    let t = ui.global::<Task>();
    t.set_active(true);
    t.set_title(view.title.clone().into());
    t.set_info(view.info.into());
    t.set_steps(model(&view.steps));
    t.set_hint(view.hint.into());
    t.set_state(view.state.into());
    let job = (view.state == "running").then(|| {
        let now = view.steps.iter().find(|s| s.state == "now").map(|s| s.text.as_str()).unwrap_or("");
        let value = view.steps.iter().find(|s| s.state == "now").map(|s| s.value.as_str()).unwrap_or("");
        let mut text = format!("{}: {now}", view.title);
        if !value.is_empty() {
            text += &format!(" · {value}");
        }
        text
    });
    S.with(|s| s.borrow_mut().job = job);
    header(ui);
}

pub fn close(ui: &MainWindow) {
    let t = ui.global::<Task>();
    t.set_active(false);
    t.set_shown(false);
    S.with(|s| s.borrow_mut().job = None);
    header(ui);
}

/// A plain command started: the header says so until [`end_busy`].
pub fn start_busy(ui: &MainWindow, label: &str) {
    S.with(|s| s.borrow_mut().busy = Some((label.to_string(), Instant::now())));
    header(ui);
}

pub fn end_busy(ui: &MainWindow) {
    S.with(|s| s.borrow_mut().busy = None);
    header(ui);
}

fn header(ui: &MainWindow) {
    let text = S.with(|s| {
        let s = s.borrow();
        if let Some(job) = &s.job {
            return job.clone();
        }
        s.busy.as_ref().map_or(String::new(), |(label, since)| format!("{label} · {}", elapsed(*since)))
    });
    let p = ui.global::<Printer>();
    if p.get_busy() != text.as_str() {
        p.set_busy(text.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_before_are_done_after_are_todo() {
        let s = staged(&["a", "b", "c"], 1, false);
        assert_eq!(s.iter().map(|s| s.state).collect::<Vec<_>>(), ["done", "now", "todo"]);
        assert_eq!(staged(&["a", "b"], 1, true)[1].state, "fail");
        assert!(staged(&["a", "b"], 2, false).iter().all(|s| s.state == "done"));
    }
}
