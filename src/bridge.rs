//! Wire UI callbacks to the printer and network links, and apply their updates to the UI.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use slint::{ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};

mod files;
use crate::display::Display;
use crate::link::{Command, FileEntry, FileMeta, History, JobStat, LastJob, Printed, ScriptTag, Sender, Thumb, Update};
use crate::net::{NetCommand, NetInfo, NetSender, WifiNet};
use crate::settings::FileSort;
use crate::state::{self, PrinterState, format_duration};
use crate::touch::TouchEvent;
use crate::{FileItem, Kb, MainWindow, Net, Printer, RunItem, Screen, WifiItem};
pub use files::select;
use files::*;

/// UI-thread state that does not live in Slint properties.
#[derive(Default)]
struct UiState {
    sender: Option<(Sender, Sender)>,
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

pub fn wire(ui: &MainWindow, net: NetSender) {
    let p = ui.global::<Printer>();
    let weak = ui.as_weak();
    let send = move |cmd: Command| {
        let Some(ui) = weak.upgrade() else { return };
        let p = ui.global::<Printer>();
        let reason = if cmd.is_control() && !p.get_control_enabled() {
            "только просмотр"
        } else if matches!(cmd, Command::PrintStart(_)) && !p.get_can_start() {
            "принтер недоступен или занят"
        } else if let Some((normal, urgent)) = UI.with(|s| s.borrow().sender.clone()) {
            let tx = if matches!(cmd, Command::EmergencyStop) { urgent } else { normal };
            match tx.try_send(cmd.clone()) {
                Ok(()) => return,
                Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => "очередь команд занята",
                Err(_) => "нет связи",
            }
        } else {
            "нет связи"
        };
        // Failure may be synchronous while an operation holds its RefCell.
        let w = ui.as_weak();
        slint::Timer::single_shot(std::time::Duration::ZERO, move || {
            if let Some(ui) = w.upgrade() {
                apply(&ui, cmd.rejected(reason));
            }
        });
    };
    crate::change::wire(ui, Rc::new(send.clone()));
    crate::dryer::wire(ui, Rc::new(send.clone()));
    crate::calib::wire(ui, Rc::new(send.clone()));
    crate::stats::wire(ui, Rc::new(send.clone()));
    crate::lock::wire(ui);
    crate::task::wire(ui);
    crate::level::wire(ui, Rc::new(send.clone()));
    crate::nozzle::wire(ui, Rc::new(send.clone()));
    crate::runout::wire(ui, Rc::new(send.clone()));

    {
        let send = send.clone();
        let weak = ui.as_weak();
        p.on_gcode(move |script| {
            let Some(ui) = weak.upgrade() else { return };
            let p = ui.global::<Printer>();
            // Second line of defence: the pages already disable these buttons during a print.
            if !p.get_can_start() {
                p.set_toast("Принтер занят или недоступен".into());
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
        // Longer commands (homing, extrude): the header says what runs until it ends
        let send = send.clone();
        let weak = ui.as_weak();
        p.on_busy_gcode(move |label, script| {
            let Some(ui) = weak.upgrade() else { return };
            let p = ui.global::<Printer>();
            if !p.get_can_start() {
                p.set_toast("Принтер занят или недоступен".into());
                return;
            }
            crate::task::start_busy(&ui, &label);
            send(Command::Script { tag: ScriptTag::Busy(label.to_string()), script: script.to_string() });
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

pub fn apply(ui: &MainWindow, update: Update) {
    let p = ui.global::<Printer>();
    match update {
        Update::Link(tx, urgent) => UI.with(|s| s.borrow_mut().sender = Some((tx, urgent))),
        Update::Fault(text) => p.set_fault(text.into()),
        Update::ResumeFailed(text) => {
            if !crate::runout::resume_failed(ui, &text) {
                p.set_fault(text.into());
            }
        }
        Update::Hardware(sample) => sample.apply(ui),
        Update::State(st) => {
            crate::level::state(ui, &st);
            if !st.connected {
                UI.with(|s| s.borrow_mut().sender = None);
                ui.global::<crate::Hardware>().set_revision(0);
                ui.set_temp_heater("".into());
                ui.set_confirm("".into());
            }
            if state::apply(ui, &st) {
                activity();
            }
            on_printing(ui, &st);
            crate::prep::on_state(ui, &st);
            if !ui.global::<Printer>().get_prep().is_empty() {
                ui.global::<Printer>().set_state_text("Подготовка к печати".into());
            }
            crate::nozzle::on_state(ui, &st);
            if p.get_control_enabled() {
                crate::runout::on_state(ui, &st);
            }
            crate::change::on_state(ui, &st);
            crate::dryer::on_state(ui, &st);
            crate::calib::on_state(ui, &st);
        }
        Update::ScriptDone { tag, error } => match tag {
            ScriptTag::Level(action) => crate::level::done(ui, action, error),
            ScriptTag::Calibration(kind) => crate::calib::on_script_done(ui, &kind, error),
            ScriptTag::Nozzle => crate::nozzle::on_script_done(ui, error),
            ScriptTag::Runout(step) => crate::runout::on_script_done(ui, step, error),
            ScriptTag::Change(step) => crate::change::on_script_done(ui, step, error),
            ScriptTag::DryStart | ScriptTag::DryStop => crate::dryer::completed(ui, tag, error),
            ScriptTag::Busy(label) => {
                crate::task::end_busy(ui);
                if let Some(e) = error {
                    p.set_fault(format!("{label}: {e}").into());
                }
            }
        },
        Update::GcodeResponse(line) => {
            crate::level::response(ui, &line);
            crate::calib::on_response(&line);
            crate::prep::on_response(&line);
        }
        Update::Calibration(info) => {
            crate::level::configure(ui, &info);
            crate::calib::on_info(ui, &info);
        }
        Update::Totals(t) => crate::stats::on_totals(ui, t),
        Update::Files(files) => {
            UI.with(|s| {
                let mut s = s.borrow_mut();
                let paths: std::collections::HashSet<_> = files.iter().map(|f| f.path.as_str()).collect();
                s.thumbs.retain(|name, _| paths.contains(name.as_str()));
                s.files_raw = files;
            });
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
                if let Some(&row) = s.file_rows.get(&path)
                    && let Some(mut item) = s.files.row_data(row)
                {
                    item.thumb = img;
                    item.has_thumb = true;
                    s.files.set_row_data(row, item);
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
        Update::JobThumb { file, thumb, preview } => {
            if p.get_filename() == file.as_str() {
                p.set_job_thumb(to_image(&thumb));
                // full-screen preview area: 464×232
                p.set_job_preview(to_image(&preview));
                p.set_job_has_thumb(true);
            }
        }
        Update::Net(info) => apply_net(ui, &info),
        Update::Toast(text) => p.set_toast(text.into()),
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
