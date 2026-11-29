//! Wire UI callbacks to the printer and network links, and apply their updates to the UI.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use slint::{ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};

use crate::display::Display;
use crate::link::{Command, FileEntry, FileMeta, History, LastJob, Printed, Sender, Thumb, Update};
use crate::net::{NetCommand, NetInfo, NetSender, WifiNet};
use crate::state::{self, format_duration};
use crate::settings::FileSort;
use crate::touch::TouchEvent;
use crate::{FileItem, Kb, MainWindow, Net, Printer, Screen, WifiItem};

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
}

pub fn apply(ui: &MainWindow, update: Update) {
    let p = ui.global::<Printer>();
    match update {
        Update::State(st) => {
            if state::apply(ui, &st) {
                activity();
            }
            crate::change::on_state(ui, &st);
            crate::dryer::on_state(ui, &st);
            crate::calib::on_state(ui, &st);
        }
        Update::ScriptDone { tag, error } if tag.starts_with("cal:") => crate::calib::on_script_done(ui, &tag, error),
        Update::ScriptDone { tag, error } => crate::change::on_script_done(ui, &tag, error),
        Update::GcodeResponse(line) => crate::calib::on_response(&line),
        Update::Calibration(info) => crate::calib::on_info(ui, &info),
        Update::Totals(t) => crate::stats::on_totals(ui, t),
        Update::Files(files) => {
            UI.with(|s| s.borrow_mut().files_raw = files);
            render_files();
        }
        Update::History(History { printed, last, jobs }) => {
            crate::stats::on_history(ui, &jobs);
            UI.with(|s| s.borrow_mut().printed = printed);
            render_files();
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
                let when = match (s.sort, s.printed.get(&f.path)) {
                    (FileSort::Printed, Some(t)) => format!("печать {}", ago(t.start)),
                    (FileSort::Printed, None) => "не печатался".into(),
                    _ => ago(f.modified),
                };
                FileItem {
                    path: f.path.clone().into(),
                    title: title_of(&f.path).into(),
                    subtitle: format!("{} · {when}", format_size(f.size)).into(),
                    has_thumb: thumb.is_some(),
                    thumb: thumb.unwrap_or_default(),
                }
            })
            .collect();
        s.file_rows = files.iter().enumerate().map(|(i, f)| (f.path.clone(), i)).collect();
        s.files.set_vec(items);
    });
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

fn meta_info(m: &FileMeta) -> String {
    let mut lines = Vec::new();
    if let Some(t) = m.estimated_time {
        lines.push(format!("Время: {}", format_duration(t)));
    }
    if let Some(g) = m.filament_g {
        lines.push(format!("Пластик: {g:.0} г"));
    }
    if let Some(t) = &m.filament_type {
        lines.push(format!("Материал: {}", t.split(';').next().unwrap_or(t)));
    }
    if let Some(h) = m.layer_height {
        lines.push(format!("Слой: {h:.2} мм"));
    }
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
}
