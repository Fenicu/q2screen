//! File list, card and history presentation.
use super::*;

/// The print going on now, as the file list shows it.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Printing {
    path: String,
    paused: bool,
    /// Whole per cent
    percent: u32,
}

impl Printing {
    fn of(st: &PrinterState) -> Option<Self> {
        (st.job_running() && !st.filename.is_empty()).then(|| Printing {
            path: st.filename.clone(),
            paused: st.print_state == "paused",
            percent: (st.progress.clamp(0.0, 1.0) * 100.0).floor() as u32,
        })
    }

    /// Colour key and word: "run", "печатается" or "pause", "на паузе".
    fn outcome(&self) -> (&'static str, &'static str) {
        if self.paused { ("pause", "на паузе") } else { ("run", "печатается") }
    }
}

/// Mark a file as selected while its metadata is on the way.
pub fn select(ui: &MainWindow, path: &str) {
    let p = ui.global::<Printer>();
    p.set_sel_path(path.into());
    let title = title_of(path);
    // Allow wrapping at common slicer separators without changing the actual file path.
    p.set_sel_title(title.replace('_', "_\u{200b}").replace('-', "-\u{200b}").into());
    p.set_sel_info("Загрузка…".into());
    p.set_sel_has_thumb(false);
    show_sel_history(ui);
}

/// The file printing now shows as such in the list and its card; the per cent ticks in place.
pub(super) fn on_printing(ui: &MainWindow, st: &PrinterState) {
    let now = Printing::of(st);
    let old = UI.with(|s| std::mem::replace(&mut s.borrow_mut().printing, now.clone()));
    if old == now {
        return;
    }
    let path = |p: &Option<Printing>| p.as_ref().map(|p| p.path.clone());
    if path(&old) != path(&now) {
        render_files();
    } else if let Some(n) = &now {
        UI.with(|s| {
            let s = s.borrow();
            let Some(&row) = s.file_rows.get(&n.path) else { return };
            if let Some(mut item) = s.files.row_data(row) {
                let (status, text, when) = row_status(&runs_of(&s.jobs, &n.path), Some(n));
                item.status = status.into();
                item.status_text = text.into();
                item.status_when = when.into();
                s.files.set_row_data(row, item);
            }
        });
    }
    let sel = ui.global::<Printer>().get_sel_path().to_string();
    if path(&old).as_deref() == Some(sel.as_str()) || path(&now).as_deref() == Some(sel.as_str()) {
        show_sel_history(ui);
    }
}

/// The history block of the selected file's card.
pub(super) fn show_sel_history(ui: &MainWindow) {
    let p = ui.global::<Printer>();
    let path = p.get_sel_path().to_string();
    let card = UI.with(|s| {
        let s = s.borrow();
        let now = s.printing.as_ref().filter(|n| n.path == path);
        card_history(&runs_of(&s.jobs, &path), now)
    });
    p.set_sel_hist_title(card.title.into());
    p.set_sel_hist_ok(card.ok.into());
    p.set_sel_hist_bad(card.bad.into());
    p.set_sel_hist_bad_kind(card.bad_kind.into());
    let rows: Vec<RunItem> = card
        .runs
        .into_iter()
        .map(|r| RunItem { kind: r.kind.into(), word: r.word.into(), when: r.when.into(), detail: r.detail.into() })
        .collect();
    p.set_sel_runs(ModelRc::new(VecModel::from(rows)));
}

/// The "last print" card on the main screen.
pub(super) fn show_last(ui: &MainWindow, last: Option<LastJob>) {
    let p = ui.global::<Printer>();
    let same = UI.with(|s| {
        let mut s = s.borrow_mut();
        let same = s.last.as_ref().map(|j| &j.path) == last.as_ref().map(|j| &j.path);
        s.last = last.clone();
        same
    });
    let Some(job) = last else {
        p.set_last_path("".into());
        return;
    };
    if !same {
        let small = UI.with(|s| s.borrow().thumbs.get(&job.path).cloned());
        p.set_last_has_thumb(small.is_some());
        p.set_last_thumb(small.unwrap_or_default());
    }
    let (status, info, detail) = last_texts(&job);
    p.set_last_path(job.path.as_str().into());
    p.set_last_title(title_of(&job.path).into());
    p.set_last_status(status.into());
    p.set_last_info(info.into());
    p.set_last_detail(detail.into());
    p.set_last_exists(job.exists);
}

/// Colour key (ok | warn | err), "Завершена · 2 ч назад", "1 ч 32 мин · 10.8 м пластика".
fn last_texts(job: &LastJob) -> (&'static str, String, String) {
    let (kind, word) = match job.status.as_str() {
        "completed" => ("ok", "Завершена"),
        "cancelled" => ("warn", "Отменена"),
        "error" => ("err", "Ошибка"),
        "klippy_shutdown" => ("err", "Прервана: Klipper остановлен"),
        "klippy_disconnect" => ("err", "Прервана: нет связи с Klipper"),
        _ => ("err", "Прервана"),
    };
    let info = if job.end_time > 0.0 { format!("{word} · {}", ago(job.end_time)) } else { word.to_string() };
    let mut detail = Vec::new();
    if job.print_duration > 0.0 {
        detail.push(format_duration(job.print_duration));
    }
    if job.filament_mm > 0.0 {
        detail.push(format!("{:.1} м пластика", job.filament_mm / 1000.0));
    }
    if !job.exists {
        detail.push("файла больше нет".into());
    }
    (kind, info, detail.join(" · "))
}

pub(super) fn to_image(t: &Thumb) -> Image {
    let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&t.rgba, t.width, t.height);
    Image::from_rgba8(buf)
}

/// Rebuild the file list model in the chosen order (keeps loaded thumbnails).
pub(super) fn render_files() {
    UI.with(|s| {
        let mut s = s.borrow_mut();
        let mut files = s.files_raw.clone();
        sort_files(&mut files, s.sort, &s.printed);
        let items: Vec<FileItem> = files
            .iter()
            .map(|f| {
                let thumb = s.thumbs.get(&f.path).cloned();
                let now = s.printing.as_ref().filter(|n| n.path == f.path);
                let (status, status_text, status_when) = row_status(&runs_of(&s.jobs, &f.path), now);
                FileItem {
                    path: f.path.clone().into(),
                    title: title_of(&f.path).into(),
                    subtitle: format!("{} · загружен {}", format_size(f.size), ago(f.modified)).into(),
                    has_thumb: thumb.is_some(),
                    thumb: thumb.unwrap_or_default(),
                    status: status.into(),
                    status_text: status_text.into(),
                    status_when: status_when.into(),
                }
            })
            .collect();
        s.file_rows = files.iter().enumerate().map(|(i, f)| (f.path.clone(), i)).collect();
        s.files.set_vec(items);
    });
}

/// A file's finished prints, newest first (the running one is not an outcome yet).
fn runs_of<'a>(jobs: &'a [JobStat], path: &str) -> Vec<&'a JobStat> {
    jobs.iter().filter(|j| j.path == path && j.status != "in_progress").collect()
}

/// Colour key and word for a job's outcome.
fn outcome(status: &str) -> (&'static str, &'static str) {
    match status {
        "completed" => ("ok", "готово"),
        "cancelled" => ("warn", "отменена"),
        "error" => ("err", "ошибка"),
        _ => ("err", "прервана"),
    }
}

/// When a job ended, near enough: history keeps its start and how long it printed.
fn ended(j: &JobStat) -> f64 {
    j.start + j.print_duration
}

/// "на 37%" for a print that did not finish, when the share is known.
fn stopped_at(j: &JobStat) -> Option<String> {
    let f = j.fraction.filter(|_| j.status != "completed")?;
    Some(format!("на {:.0}%", (f * 100.0).floor()))
}

/// 1 раз, 2 раза, 5 раз.
fn plural<'a>(n: usize, one: &'a str, few: &'a str, many: &'a str) -> &'a str {
    match (n % 10, n % 100) {
        (1, r) if r != 11 => one,
        (2..=4, r) if !(12..=14).contains(&r) => few,
        _ => many,
    }
}

/// The status column of a file row: colour key, "готово ×4", "2 дн назад · 2 из 3".
/// While the file prints: "печатается", "62% · 2 из 3".
fn row_status(runs: &[&JobStat], now: Option<&Printing>) -> (&'static str, String, String) {
    if let Some(n) = now {
        let (kind, word) = n.outcome();
        let ok = runs.iter().filter(|j| j.status == "completed").count();
        let when = if runs.is_empty() {
            format!("{}%, впервые", n.percent)
        } else {
            format!("{}% · до этого {ok} из {}", n.percent, runs.len())
        };
        return (kind, word.into(), when);
    }
    let Some(last) = runs.first() else { return ("", "не печатался".into(), String::new()) };
    let (kind, word) = outcome(&last.status);
    let n = runs.len();
    let ok = runs.iter().filter(|j| j.status == "completed").count();
    let when = ago(ended(last));
    if kind == "ok" {
        if ok == n {
            let text = if n > 1 { format!("{word} ×{n}") } else { word.into() };
            (kind, text, when)
        } else {
            (kind, word.into(), format!("{when} · {ok} из {n}"))
        }
    } else {
        let when = stopped_at(last).map_or(when.clone(), |at| format!("{at}, {when}"));
        (kind, word.into(), when)
    }
}

struct Run {
    kind: &'static str,
    word: &'static str,
    when: String,
    detail: String,
}

struct CardHistory {
    title: String,
    ok: String,
    bad: String,
    bad_kind: &'static str,
    runs: Vec<Run>,
}

/// "Печаталась 3 раза:", "2 готово", "1 ошибка" and the last three prints.
/// The print going on now comes first in the list of runs.
fn card_history(runs: &[&JobStat], now: Option<&Printing>) -> CardHistory {
    let n = runs.len();
    let count = |st: &[&str]| runs.iter().filter(|j| st.contains(&j.status.as_str())).count();
    let ok = count(&["completed"]);
    let cancelled = count(&["cancelled"]);
    let failed = n - ok - cancelled;
    let mut bad = Vec::new();
    if failed > 0 {
        bad.push(format!("{failed} {}", plural(failed, "ошибка", "ошибки", "ошибок")));
    }
    if cancelled > 0 {
        bad.push(format!("{cancelled} {}", plural(cancelled, "отмена", "отмены", "отмен")));
    }
    let current = now.map(|p| {
        let (kind, word) = p.outcome();
        Run { kind, word, when: "сейчас".into(), detail: format!("{}%", p.percent) }
    });
    CardHistory {
        title: match (n, now) {
            (0, Some(_)) => "Печатается впервые".into(),
            _ if n == 0 => "Ещё не печаталась".into(),
            _ => format!("Печаталась {n} {}:", plural(n, "раз", "раза", "раз")),
        },
        ok: if ok > 0 { format!("{ok} готово") } else { String::new() },
        bad: bad.join(", "),
        bad_kind: if failed > 0 { "err" } else { "warn" },
        runs: current
            .into_iter()
            .chain(runs.iter().map(|j| {
                let (kind, word) = outcome(&j.status);
                let time = (j.print_duration > 0.0).then(|| format_duration(j.print_duration));
                let detail: Vec<String> = stopped_at(j).into_iter().chain(time).collect();
                Run { kind, word, when: ago(ended(j)), detail: detail.join(" · ") }
            }))
            .take(3)
            .collect(),
    }
}

/// Date: newest first. Name: alphabetical, ignoring case. Printed: most recently printed
/// first, then files never printed, newest first.
pub fn sort_files(files: &mut [FileEntry], sort: FileSort, printed: &HashMap<String, Printed>) {
    use std::cmp::Ordering;
    let newest = |a: &FileEntry, b: &FileEntry| b.modified.total_cmp(&a.modified).then_with(|| a.path.cmp(&b.path));
    match sort {
        FileSort::Date => files.sort_by(newest),
        FileSort::Name => files.sort_by_cached_key(|f| title_of(&f.path).to_lowercase()),
        FileSort::Printed => files.sort_by(|a, b| match (printed.get(&a.path), printed.get(&b.path)) {
            (Some(x), Some(y)) => x.rank.cmp(&y.rank),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => newest(a, b),
        }),
    }
}

pub(super) fn title_of(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.strip_suffix(".gcode").unwrap_or(name).to_string()
}

fn format_size(bytes: u64) -> String {
    let mb = bytes as f64 / 1_048_576.0;
    if mb >= 1.0 { format!("{mb:.1} МБ") } else { format!("{} КБ", (bytes / 1024).max(1)) }
}

pub(super) fn ago(modified: f64) -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
    let secs = (now - modified).max(0.0);
    let (m, h, d) = (secs / 60.0, secs / 3600.0, secs / 86400.0);
    if m < 1.0 {
        "только что".into()
    } else if h < 1.0 {
        format!("{} мин назад", m as u64)
    } else if d < 1.0 {
        format!("{} ч назад", h as u64)
    } else {
        format!("{} дн назад", d as u64)
    }
}

/// Two short lines, so a file name over two lines still leaves room for the history:
/// "10 ч 59 мин · 213 г", "ABS · слой 0.20 мм".
pub(super) fn meta_info(m: &FileMeta) -> String {
    let first: Vec<String> = [m.estimated_time.map(format_duration), m.filament_g.map(|g| format!("{g:.0} г"))]
        .into_iter()
        .flatten()
        .collect();
    let second: Vec<String> = [
        m.filament_type.as_ref().map(|t| t.split(';').next().unwrap_or(t).to_string()),
        m.layer_height.map(|h| format!("слой {h:.2} мм")),
    ]
    .into_iter()
    .flatten()
    .collect();
    let lines: Vec<String> = [first.join(" · "), second.join(" · ")].into_iter().filter(|l| !l.is_empty()).collect();
    if lines.is_empty() { "Нет данных слайсера".into() } else { lines.join("\n") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(path: &str, modified: f64) -> FileEntry {
        FileEntry { path: path.into(), modified, size: 1 }
    }

    #[test]
    fn sorts_files() {
        let files = vec![f("b.gcode", 10.0), f("A.gcode", 30.0), f("c/Ёж.gcode", 20.0)];
        // The newest job has the oldest clock: the printer's clock used to reset on boot
        let printed: HashMap<String, Printed> = [
            ("b.gcode".to_string(), Printed { rank: 0, start: 10.0 }),
            ("c/Ёж.gcode".to_string(), Printed { rank: 1, start: 99.0 }),
        ]
        .into();
        let order = |sort| {
            let mut v = files.clone();
            sort_files(&mut v, sort, &printed);
            v.into_iter().map(|e| e.path).collect::<Vec<_>>()
        };
        assert_eq!(order(FileSort::Date), ["A.gcode", "c/Ёж.gcode", "b.gcode"]);
        assert_eq!(order(FileSort::Name), ["A.gcode", "b.gcode", "c/Ёж.gcode"]);
        assert_eq!(order(FileSort::Printed), ["b.gcode", "c/Ёж.gcode", "A.gcode"]);
    }

    #[test]
    fn last_job_texts() {
        let job = LastJob {
            path: "a.gcode".into(),
            status: "cancelled".into(),
            end_time: 0.0,
            print_duration: 5547.0,
            filament_mm: 10779.0,
            exists: false,
        };
        let (kind, info, detail) = last_texts(&job);
        assert_eq!(kind, "warn");
        assert_eq!(info, "Отменена");
        assert_eq!(detail, "1 ч 32 мин · 10.8 м пластика · файла больше нет");
    }

    fn job(status: &str, fraction: f64) -> JobStat {
        JobStat {
            path: "a.gcode".into(),
            status: status.into(),
            fraction: Some(fraction),
            print_duration: 600.0,
            ..Default::default()
        }
    }

    #[test]
    fn file_status_and_card_history() {
        let (ok, err) = (job("completed", 1.0), job("error", 0.237));
        let mixed = [&ok, &err, &ok];
        let (kind, text, when) = row_status(&mixed, None);
        assert_eq!((kind, text.as_str()), ("ok", "готово"));
        assert!(when.ends_with(" · 2 из 3"));
        assert_eq!(row_status(&[&ok, &ok], None).1, "готово ×2");
        let (kind, _, when) = row_status(&[&err, &ok], None);
        assert_eq!(kind, "err");
        assert!(when.starts_with("на 23%, "));
        assert_eq!(row_status(&[], None), ("", "не печатался".into(), String::new()));

        let card = card_history(&mixed, None);
        assert_eq!(
            (card.title.as_str(), card.ok.as_str(), card.bad.as_str()),
            ("Печаталась 3 раза:", "2 готово", "1 ошибка")
        );
        assert_eq!(card.runs[1].detail, "на 23% · 10 мин");
        assert_eq!(card.runs[0].detail, "10 мин");
        assert_eq!(plural(5, "раз", "раза", "раз"), "раз");
        let now = Printing { path: "a.gcode".into(), paused: false, percent: 62 };
        assert_eq!(row_status(&mixed, Some(&now)), ("run", "печатается".into(), "62% · до этого 2 из 3".into()));
        assert_eq!(row_status(&[], Some(&now)).2, "62%, впервые");
        let card = card_history(&mixed, Some(&now));
        assert_eq!((card.runs.len(), card.runs[0].word, card.runs[0].detail.as_str()), (3, "печатается", "62%"));
        assert_eq!(card_history(&[], Some(&now)).title, "Печатается впервые");
        assert_eq!(plural(22, "ошибка", "ошибки", "ошибок"), "ошибки");
    }
}
