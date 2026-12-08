//! Wire UI callbacks to the printer and network links, and apply their updates to the UI.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use slint::{ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};

use crate::display::Display;
use crate::link::{Command, FileEntry, FileMeta, History, JobStat, LastJob, Printed, Sender, Thumb, Update};
use crate::net::{NetCommand, NetInfo, NetSender, WifiNet};
use crate::state::{self, PrinterState, format_duration};
use crate::settings::FileSort;
use crate::touch::TouchEvent;
use crate::{FileItem, Kb, MainWindow, Net, Printer, RunItem, Screen, WifiItem};

/// The print going on now, as the file list shows it.
#[derive(Debug, Clone, PartialEq)]
struct Printing {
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

/// UI-thread state that does not live in Slint properties.
#[derive(Default)]
struct UiState {
    files: Rc<VecModel<FileItem>>,
    file_rows: HashMap<String, usize>,
    /// Small list thumbnails by file path (kept across list refreshes)
    thumbs: HashMap<String, Image>,
    networks: Rc<VecModel<WifiItem>>,
    display: Option<Rc<Display>>,
    kb: String,
    kb_reveal: bool,
    /// The file list as Moonraker sent it, and when each file was last printed
    files_raw: Vec<FileEntry>,
    printed: HashMap<String, Printed>,
    /// Every job of the history, newest first
    jobs: Vec<JobStat>,
    /// The file printing now
    printing: Option<Printing>,
    /// Newest finished job, shown on the main screen when idle
    last: Option<LastJob>,
    sort: FileSort,
    clock: slint::Timer,
}

thread_local! {
    static UI: RefCell<UiState> = RefCell::new(UiState::default());
}

pub fn init(ui: &MainWindow, display: Option<Rc<Display>>) {
    let sort = display.as_ref().map(|d| d.settings().files_sort).unwrap_or_default();
    let settings = display.as_ref().map(|d| d.settings()).unwrap_or_default();
    crate::change::init(ui, settings.loaded);
    crate::dryer::init(ui, settings.dry);
    crate::lock::init(ui, settings.pin);
    UI.with(|s| {
        let mut s = s.borrow_mut();
        ui.global::<Printer>().set_files(ModelRc::from(s.files.clone()));
        ui.global::<Printer>().set_version(env!("CARGO_PKG_VERSION").into());
        ui.global::<Net>().set_networks(ModelRc::from(s.networks.clone()));
        s.display = display;
        s.sort = sort;
        // Clock in the header: checked every second, the text changes once a minute
        let weak = ui.as_weak();
        s.clock.start(slint::TimerMode::Repeated, std::time::Duration::from_secs(1), move || {
            if let Some(ui) = weak.upgrade() {
                let p = ui.global::<Printer>();
                let now = local_hhmm();
                if p.get_clock() != now.as_str() {
                    p.set_clock(now.into());
                }
            }
        });
    });
    let p = ui.global::<Printer>();
    p.set_files_sort(sort.as_str().into());
    p.set_clock(local_hhmm().into());
    update_kb(ui);
}

/// Re-sort the file list.
pub fn set_sort(ui: &MainWindow, sort: FileSort) {
    UI.with(|s| s.borrow_mut().sort = sort);
    ui.global::<Printer>().set_files_sort(sort.as_str().into());
    render_files();
}

/// Local time (the printer's time zone), HH:MM.
fn local_hhmm() -> String {
    let now = unsafe { libc::time(std::ptr::null_mut()) };
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&now, &mut tm) }.is_null() {
        return String::new();
    }
    format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
}

pub(crate) fn display() -> Option<Rc<Display>> {
    UI.with(|s| s.borrow().display.clone())
}

/// Any touch on a control, or an event worth showing.
pub fn activity() {
    if let Some(d) = display() {
        d.activity();
    }
}

/// A touch from the panel (printer build): wake the screen and hand it to Slint as a pointer.
pub fn touch(ui: &MainWindow, ev: TouchEvent) {
    use slint::LogicalPosition;
    use slint::platform::{PointerEventButton, WindowEvent};
    let w = ui.window();
    match ev {
        TouchEvent::Down(x, y) => {
            activity();
            let position = LogicalPosition::new(x, y);
            w.dispatch_event(WindowEvent::PointerMoved { position });
            w.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
        }
        TouchEvent::Move(x, y) => {
            w.dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(x, y) });
        }
        TouchEvent::Up(x, y) => {
            let position = LogicalPosition::new(x, y);
            w.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
            w.dispatch_event(WindowEvent::PointerExited);
        }
    }
}

pub fn wire(ui: &MainWindow, tx: Sender, net: NetSender) {
    let p = ui.global::<Printer>();
    let send = move |cmd: Command| {
        let _ = tx.send(cmd);
    };
    crate::change::wire(ui, Rc::new(send.clone()));
    crate::dryer::wire(ui, Rc::new(send.clone()));
    crate::calib::wire(ui, Rc::new(send.clone()));
    crate::stats::wire(ui, Rc::new(send.clone()));
    crate::lock::wire(ui);
    crate::task::wire(ui);
    crate::nozzle::wire(ui, Rc::new(send.clone()));
    crate::runout::wire(ui, Rc::new(send.clone()));

    {
        let send = send.clone();
        let weak = ui.as_weak();
        p.on_gcode(move |script| {
            let Some(ui) = weak.upgrade() else { return };
            let p = ui.global::<Printer>();
            // Second line of defence: the pages already disable these buttons during a print.
            if p.get_job_running() {
                p.set_toast("Недоступно во время печати".into());
                return;
            }
            send(Command::Gcode(script.to_string()));
        });
    }
    {
        let send = send.clone();
        p.on_z_adjust(move |d| send(Command::ZAdjust(d as f64)));
    }
    {
        let send = send.clone();
        p.on_exclude_object(move |name| send(Command::ExcludeObject(name.to_string())));
    }
    {
        let send = send.clone();
        p.on_set_temp(move |heater, value| send(Command::SetTemp { heater: heater.to_string(), value }));
    }
    {
        let send = send.clone();
        p.on_set_light(move |on| send(Command::SetLight(on)));
    }
    {
        let send = send.clone();
        p.on_set_fan(move |fan, speed| send(Command::SetFan { fan: fan.to_string(), speed: speed as f64 }));
    }
    {
        let send = send.clone();
        p.on_set_speed(move |pct| send(Command::SpeedFactor(pct)));
    }
    {
        let send = send.clone();
        p.on_set_flow(move |pct| send(Command::FlowFactor(pct)));
    }
    {
        let send = send.clone();
        p.on_z_reset(move || send(Command::ZReset));
    }
    {
        let send = send.clone();
        p.on_clear_job(move || send(Command::ClearJob));
    }
    {
        let send = send.clone();
        let weak = ui.as_weak();
        p.on_reprint(move || {
            if let Some(ui) = weak.upgrade() {
                let file = ui.global::<Printer>().get_filename();
                if !file.is_empty() {
                    send(Command::PrintStart(file.to_string()));
                }
            }
        });
    }
    {
        // Longer commands (homing, extrude): the header says what runs until it ends
        let send = send.clone();
        let weak = ui.as_weak();
        p.on_busy_gcode(move |label, script| {
            let Some(ui) = weak.upgrade() else { return };
            let p = ui.global::<Printer>();
            if p.get_job_running() {
                p.set_toast("Недоступно во время печати".into());
                return;
            }
            if !p.get_busy().is_empty() {
                p.set_toast("Принтер занят, подождите".into());
                return;
            }
            crate::task::start_busy(&ui, &label);
            send(Command::Script { tag: format!("busy:{label}"), script: script.to_string() });
        });
    }
    {
        // Load / unload on the runout screen: only while the print is paused.
        let send = send.clone();
        let weak = ui.as_weak();
        p.on_paused_gcode(move |script| {
            let Some(ui) = weak.upgrade() else { return };
            let p = ui.global::<Printer>();
            if p.get_state_kind() != "paused" {
                p.set_toast("Доступно только на паузе".into());
                return;
            }
            send(Command::Gcode(script.to_string()));
        });
    }
    {
        let send = send.clone();
        p.on_print_start(move |path| send(Command::PrintStart(path.to_string())));
    }
    {
        let send = send.clone();
        p.on_pause(move || send(Command::Pause));
    }
    {
        let send = send.clone();
        p.on_resume(move || send(Command::Resume));
    }
    {
        let send = send.clone();
        p.on_cancel(move || send(Command::Cancel));
    }
    {
        let send = send.clone();
        p.on_estop(move || send(Command::EmergencyStop));
    }
    {
        let send = send.clone();
        p.on_firmware_restart(move || send(Command::FirmwareRestart));
    }
    {
        let send = send.clone();
        p.on_klipper_restart(move || send(Command::KlipperRestart));
    }
    {
        let send = send.clone();
        p.on_refresh_files(move || send(Command::ListFiles));
    }
    {
        let weak = ui.as_weak();
        p.on_set_files_sort(move |name| {
            let sort = FileSort::parse(&name);
            if let Some(ui) = weak.upgrade() {
                set_sort(&ui, sort);
            }
            if let Some(d) = display() {
                d.update_settings(|s| s.files_sort = sort);
            }
        });
    }
    {
        let weak = ui.as_weak();
        p.on_select_file(move |path| {
            if let Some(ui) = weak.upgrade() {
                select(&ui, &path);
            }
            send(Command::FileMeta(path.to_string()));
        });
    }

    let n = ui.global::<Net>();
    {
        let net = net.clone();
        n.on_refresh(move || {
            let _ = net.send(NetCommand::Refresh);
        });
    }
    {
        let net = net.clone();
        n.on_scan(move || {
            let _ = net.send(NetCommand::Scan);
        });
    }
    {
        let net = net.clone();
        n.on_connect(move |ssid, psk| {
            let _ = net.send(NetCommand::Connect { ssid: ssid.to_string(), psk: psk.to_string() });
        });
    }
    n.on_forget(move |ssid| {
        let _ = net.send(NetCommand::Forget(ssid.to_string()));
    });

    let sc = ui.global::<Screen>();
    sc.on_activity(activity);
    sc.on_set_sleep(|m| {
        if let Some(d) = display() {
            d.update_settings(|s| s.sleep_minutes = m.max(0) as u32);
        }
    });
    sc.on_set_brightness(|b| {
        if let Some(d) = display() {
            d.update_settings(|s| s.brightness = b.clamp(10, 100) as u32);
        }
    });

    let kb = ui.global::<Kb>();
    let edit = |ui: &slint::Weak<MainWindow>, f: &dyn Fn(&mut UiState)| {
        UI.with(|s| f(&mut s.borrow_mut()));
        if let Some(ui) = ui.upgrade() {
            update_kb(&ui);
        }
    };
    {
        let weak = ui.as_weak();
        kb.on_key(move |k| edit(&weak, &|s| s.kb.push_str(&k)));
    }
    {
        let weak = ui.as_weak();
        kb.on_backspace(move || {
            edit(&weak, &|s| {
                s.kb.pop();
            })
        });
    }
    {
        let weak = ui.as_weak();
        kb.on_toggle_reveal(move || edit(&weak, &|s| s.kb_reveal = !s.kb_reveal));
    }
    {
        let weak = ui.as_weak();
        kb.on_clear(move || {
            edit(&weak, &|s| {
                s.kb.clear();
                s.kb_reveal = false;
            })
        });
    }
}

/// Typed password state → the keyboard dialog.
fn update_kb(ui: &MainWindow) {
    let (text, reveal) = UI.with(|s| {
        let s = s.borrow();
        (s.kb.clone(), s.kb_reveal)
    });
    let n = text.chars().count();
    let k = ui.global::<Kb>();
    k.set_shown(if reveal { text.clone().into() } else { "•".repeat(n).into() });
    k.set_valid((8..=63).contains(&n));
    k.set_reveal(reveal);
    k.set_text(text.into());
}

/// For snapshots: pretend this was typed.
pub fn kb_type(ui: &MainWindow, text: &str) {
    UI.with(|s| s.borrow_mut().kb = text.to_string());
    update_kb(ui);
}

/// Mark a file as selected while its metadata is on the way.
pub fn select(ui: &MainWindow, path: &str) {
    let p = ui.global::<Printer>();
    p.set_sel_path(path.into());
    p.set_sel_title(title_of(path).into());
    p.set_sel_info("Загрузка…".into());
    p.set_sel_has_thumb(false);
    show_sel_history(ui);
}

/// The file printing now shows as such in the list and its card; the per cent ticks in place.
fn on_printing(ui: &MainWindow, st: &PrinterState) {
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
fn show_sel_history(ui: &MainWindow) {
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

pub fn apply(ui: &MainWindow, update: Update) {
    let p = ui.global::<Printer>();
    match update {
        Update::State(st) => {
            if state::apply(ui, &st) {
                activity();
            }
            on_printing(ui, &st);
            crate::prep::on_state(ui, &st);
            if !ui.global::<Printer>().get_prep().is_empty() {
                ui.global::<Printer>().set_state_text("Подготовка к печати".into());
            }
            crate::nozzle::on_state(ui, &st);
            crate::runout::on_state(ui, &st);
            crate::change::on_state(ui, &st);
            crate::dryer::on_state(ui, &st);
            crate::calib::on_state(ui, &st);
        }
        Update::ScriptDone { tag, error } if tag.starts_with("cal:") => crate::calib::on_script_done(ui, &tag, error),
        Update::ScriptDone { tag, error } if tag == crate::nozzle::TAG => crate::nozzle::on_script_done(ui, error),
        Update::ScriptDone { tag, error } if tag.starts_with(crate::runout::TAG) => crate::runout::on_script_done(ui, &tag, error),
        Update::ScriptDone { tag, error } if tag.starts_with("busy:") => {
            crate::task::end_busy(ui);
            if let Some(e) = error {
                p.set_toast(format!("{}: {e}", tag.trim_start_matches("busy:")).into());
            }
        }
        Update::ScriptDone { tag, error } => crate::change::on_script_done(ui, &tag, error),
        Update::GcodeResponse(line) => {
            crate::calib::on_response(&line);
            crate::prep::on_response(&line);
        }
        Update::Calibration(info) => crate::calib::on_info(ui, &info),
        Update::Totals(t) => crate::stats::on_totals(ui, t),
        Update::Files(files) => {
            UI.with(|s| s.borrow_mut().files_raw = files);
            render_files();
        }
        Update::History(History { printed, last, jobs }) => {
            crate::stats::on_history(ui, &jobs);
            UI.with(|s| {
                let mut s = s.borrow_mut();
                s.printed = printed;
                s.jobs = jobs;
            });
            render_files();
            show_sel_history(ui);
            show_last(ui, last);
        }
        Update::LastThumb { path, thumb } => {
            if p.get_last_path() == path.as_str() {
                p.set_last_thumb(to_image(&thumb));
                p.set_last_has_thumb(true);
            }
        }
        Update::FileThumb { path, thumb } => {
            let img = to_image(&thumb);
            UI.with(|s| {
                let mut s = s.borrow_mut();
                s.thumbs.insert(path.clone(), img.clone());
                // Until the bigger one arrives, the list thumbnail will do for the last print
                if p.get_last_path() == path.as_str() && !p.get_last_has_thumb() {
                    p.set_last_thumb(img.clone());
                    p.set_last_has_thumb(true);
                }
                if let Some(&row) = s.file_rows.get(&path) {
                    if let Some(mut item) = s.files.row_data(row) {
                        item.thumb = img;
                        item.has_thumb = true;
                        s.files.set_row_data(row, item);
                    }
                }
            });
        }
        Update::Meta(meta) => {
            if p.get_sel_path() != meta.path.as_str() {
                return;
            }
            p.set_sel_info(meta_info(&meta).into());
            match &meta.thumb {
                Some(t) => {
                    p.set_sel_thumb(to_image(t));
                    p.set_sel_has_thumb(true);
                }
                None => p.set_sel_has_thumb(false),
            }
        }
        Update::JobThumb { file, thumb } => {
            if p.get_filename() == file.as_str() {
                p.set_job_thumb(to_image(&thumb));
                // full-screen preview area: 464×232
                p.set_job_preview(to_image(&thumb.grow(464, 232)));
                p.set_job_has_thumb(true);
            }
        }
        Update::Net(info) => apply_net(ui, &info),
        Update::Toast(text) => p.set_toast(text.into()),
    }
}

/// The "last print" card on the main screen.
fn show_last(ui: &MainWindow, last: Option<LastJob>) {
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

fn to_image(t: &Thumb) -> Image {
    let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&t.rgba, t.width, t.height);
    Image::from_rgba8(buf)
}

/// Rebuild the file list model in the chosen order (keeps loaded thumbnails).
fn render_files() {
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

fn apply_net(ui: &MainWindow, info: &NetInfo) {
    let n = ui.global::<Net>();
    n.set_available(info.available);
    n.set_unavailable_text(info.reason.clone().into());
    n.set_eth_up(info.eth.up);
    n.set_eth_text(
        if !info.eth.present {
            "нет адаптера".to_string()
        } else if info.eth.up {
            info.eth.ip.clone().unwrap_or_else(|| "кабель подключён, нет адреса".into())
        } else {
            "кабель не подключён".into()
        }
        .into(),
    );
    let wifi_up = info.wifi.up && !info.ssid.is_empty();
    n.set_wifi_up(wifi_up);
    n.set_wifi_text(
        if !info.wifi.present {
            "нет адаптера".to_string()
        } else if wifi_up {
            let mut t = info.ssid.clone();
            if let Some(ip) = &info.wifi.ip {
                t += &format!(" · {ip}");
            }
            if let Some(s) = info.signal {
                t += &format!(" · {s} dBm");
            }
            t
        } else {
            "не подключено".into()
        }
        .into(),
    );
    n.set_scanning(info.scanning);
    let items: Vec<WifiItem> = info.networks.iter().map(wifi_item).collect();
    UI.with(|s| s.borrow().networks.set_vec(items));
}

fn wifi_item(w: &WifiNet) -> WifiItem {
    let info = if w.current {
        format!("подключено · {} dBm", w.signal)
    } else {
        let mut parts = Vec::new();
        if w.signal > -100 {
            parts.push(format!("{} dBm", w.signal));
        } else {
            parts.push("не в зоне".into());
        }
        parts.push(if w.secured { "защищена".into() } else { "открытая".to_string() });
        if w.saved {
            parts.push("сохранена".into());
        }
        parts.join(" · ")
    };
    WifiItem { ssid: w.ssid.clone().into(), info: info.into(), secured: w.secured, saved: w.saved, current: w.current }
}

fn title_of(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.strip_suffix(".gcode").unwrap_or(name).to_string()
}

fn format_size(bytes: u64) -> String {
    let mb = bytes as f64 / 1_048_576.0;
    if mb >= 1.0 { format!("{mb:.1} МБ") } else { format!("{} КБ", (bytes / 1024).max(1)) }
}

fn ago(modified: f64) -> String {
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
fn meta_info(m: &FileMeta) -> String {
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
        JobStat { path: "a.gcode".into(), status: status.into(), fraction: Some(fraction), print_duration: 600.0, ..Default::default() }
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
        assert_eq!((card.title.as_str(), card.ok.as_str(), card.bad.as_str()), ("Печаталась 3 раза:", "2 готово", "1 ошибка"));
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
