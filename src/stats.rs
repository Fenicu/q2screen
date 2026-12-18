//! Statistics page (System → «Статистика»): Moonraker's job totals plus what the job history
//! says about outcomes, the last 30 days and the most printed files.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use slint::{ComponentHandle, ModelRc, VecModel};

use crate::link::{Command, JobStat, Totals};
use crate::state::format_duration;
use crate::{MainWindow, StatTile, Stats};

#[derive(Default)]
struct State {
    jobs: Vec<JobStat>,
    totals: Option<Totals>,
}

thread_local! {
    static S: RefCell<State> = RefCell::new(State::default());
}

pub fn wire(ui: &MainWindow, send: Rc<dyn Fn(Command)>) {
    ui.global::<Stats>().on_refresh(move || send(Command::Stats));
}

pub fn on_history(ui: &MainWindow, jobs: &[JobStat]) {
    S.with(|s| s.borrow_mut().jobs = jobs.to_vec());
    render(ui);
}

pub fn on_totals(ui: &MainWindow, totals: Totals) {
    S.with(|s| s.borrow_mut().totals = Some(totals));
    render(ui);
}

fn metres(mm: f64) -> String {
    let m = mm / 1000.0;
    if m >= 1000.0 { format!("{:.2} км", m / 1000.0) } else { format!("{m:.0} м") }
}

fn hours(secs: f64) -> String {
    let h = secs / 3600.0;
    if h >= 10.0 { format!("{h:.0} ч") } else { format!("{h:.1} ч") }
}

fn title(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    let name = name.strip_suffix(".gcode.3mf").or_else(|| name.strip_suffix(".gcode")).unwrap_or(name);
    if name.chars().count() > 22 { name.chars().take(21).collect::<String>() + "…" } else { name.to_string() }
}

pub fn tiles(jobs: &[JobStat], totals: Option<&Totals>, now: f64) -> (Vec<StatTile>, String) {
    let finished: Vec<&JobStat> = jobs.iter().filter(|j| j.status != "in_progress").collect();
    let count = |st: &str| finished.iter().filter(|j| j.status == st).count();
    let (done, cancelled) = (count("completed"), count("cancelled"));
    let failed = finished.len() - done - cancelled;
    let success = if finished.is_empty() { 0.0 } else { done as f64 * 100.0 / finished.len() as f64 };

    let total_jobs = totals.map_or(jobs.len() as u64, |t| t.jobs);
    let print_time = totals.map_or_else(|| jobs.iter().map(|j| j.print_duration).sum(), |t| t.print_time);
    let filament = totals.map_or_else(|| jobs.iter().map(|j| j.filament_mm).sum(), |t| t.filament_mm);
    let longest = totals.map_or_else(|| jobs.iter().map(|j| j.print_duration).fold(0.0, f64::max), |t| t.longest_print);
    let grams: f64 = jobs.iter().filter_map(|j| j.grams).sum();

    let month: Vec<&JobStat> = jobs.iter().filter(|j| j.start >= now - 30.0 * 86400.0).collect();
    let month_time: f64 = month.iter().map(|j| j.print_duration).sum();
    let month_fil: f64 = month.iter().map(|j| j.filament_mm).sum();

    let completed: Vec<&&JobStat> = finished.iter().filter(|j| j.status == "completed").collect();
    let avg = if completed.is_empty() {
        0.0
    } else {
        completed.iter().map(|j| j.print_duration).sum::<f64>() / completed.len() as f64
    };

    let tile = |label: &str, value: String, note: String| StatTile {
        label: label.into(),
        value: value.into(),
        note: note.into(),
    };
    let v = vec![
        tile("Печатей", total_jobs.to_string(), format!("успешно {success:.0}%")),
        tile("Время печати", hours(print_time), format!("самая долгая {}", format_duration(longest))),
        tile(
            "Пластик",
            metres(filament),
            if grams > 0.0 {
                format!("≈ {:.1} кг", grams / 1000.0)
            } else {
                "по слайсеру нет данных".into()
            },
        ),
        tile("За 30 дней", month.len().to_string(), format!("{} · {}", hours(month_time), metres(month_fil))),
        tile("Отменено / ошибки", format!("{cancelled} / {failed}"), format!("из последних {}", finished.len())),
        tile("Средняя печать", if avg > 0.0 { format_duration(avg) } else { "—".into() }, format!("{done} завершено")),
    ];

    let mut by_file: HashMap<&str, usize> = HashMap::new();
    for j in &finished {
        *by_file.entry(j.path.as_str()).or_default() += 1;
    }
    let mut top: Vec<(&str, usize)> = by_file.into_iter().filter(|(_, n)| *n > 1).collect();
    top.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let top = if top.is_empty() {
        String::new()
    } else {
        "Чаще всего: ".to_string()
            + &top.iter().take(3).map(|(p, n)| format!("{} ×{n}", title(p))).collect::<Vec<_>>().join(" · ")
    };
    (v, top)
}

fn render(ui: &MainWindow) {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
    let (v, top) = S.with(|s| {
        let s = s.borrow();
        tiles(&s.jobs, s.totals.as_ref(), now)
    });
    let st = ui.global::<Stats>();
    st.set_tiles(ModelRc::new(VecModel::from(v)));
    st.set_top(top.into());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(path: &str, status: &str, start: f64, dur: f64) -> JobStat {
        JobStat {
            path: path.into(),
            status: status.into(),
            start,
            print_duration: dur,
            filament_mm: 1000.0,
            grams: Some(3.0),
            fraction: None,
        }
    }

    #[test]
    fn counts_outcomes_and_favourites() {
        let jobs = vec![
            job("a.gcode", "in_progress", 990.0, 10.0),
            job("a.gcode", "completed", 900.0, 3600.0),
            job("a.gcode", "completed", 800.0, 7200.0),
            job("b.gcode", "cancelled", 0.0, 60.0),
            job("c.gcode", "error", 0.0, 60.0),
        ];
        let (t, top) = tiles(&jobs, None, 1000.0);
        assert_eq!(t[0].note.as_str(), "успешно 50%");
        assert_eq!(t[4].value.as_str(), "1 / 1");
        assert_eq!(t[5].value.as_str(), "1 ч 30 мин");
        assert_eq!(top, "Чаще всего: a ×2");
    }
}
