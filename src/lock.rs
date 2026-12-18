//! Screen lock with a 4-digit PIN. Set on the System page; the screen locks when it goes to
//! sleep, when q2screen starts, and from the lock button in the header. The lock screen keeps
//! the emergency STOP. A forgotten PIN: remove "lock_pin" from settings.json over ssh.

use std::cell::RefCell;

use slint::ComponentHandle;

use crate::{Lock, MainWindow, Printer};

#[derive(Default)]
struct State {
    pin: Option<[u8; 4]>,
    typed: Vec<u8>,
    /// First entry of a new PIN, waiting for the repeat
    new_pin: Option<[u8; 4]>,
}

thread_local! {
    static S: RefCell<State> = RefCell::new(State::default());
}

pub fn init(ui: &MainWindow, pin: Option<[u8; 4]>) {
    S.with(|s| s.borrow_mut().pin = pin);
    let l = ui.global::<Lock>();
    l.set_enabled(pin.is_some());
    if pin.is_some() {
        lock(ui);
    }
}

pub fn wire(ui: &MainWindow) {
    let l = ui.global::<Lock>();
    let w = ui.as_weak();
    l.on_digit(move |d| {
        if let Some(ui) = w.upgrade() {
            digit(&ui, d);
        }
    });
    let w = ui.as_weak();
    l.on_back(move || {
        if let Some(ui) = w.upgrade() {
            S.with(|s| s.borrow_mut().typed.pop());
            show_typed(&ui);
        }
    });
    let w = ui.as_weak();
    l.on_lock_now(move || {
        if let Some(ui) = w.upgrade()
            && S.with(|s| s.borrow().pin.is_some())
        {
            lock(&ui);
        }
    });
    let w = ui.as_weak();
    l.on_setup(move || {
        if let Some(ui) = w.upgrade() {
            set_mode(&ui, "new");
        }
    });
    let w = ui.as_weak();
    l.on_disable(move || {
        if let Some(ui) = w.upgrade() {
            set_mode(&ui, "disable");
        }
    });
    let w = ui.as_weak();
    l.on_cancel(move || {
        if let Some(ui) = w.upgrade()
            && ui.global::<Lock>().get_mode() != "unlock"
        {
            set_mode(&ui, "");
        }
    });
}

/// The screen went to sleep.
pub fn on_sleep(ui: &MainWindow) {
    if S.with(|s| s.borrow().pin.is_some()) {
        lock(ui);
    }
}

fn lock(ui: &MainWindow) {
    ui.set_confirm("".into());
    ui.set_confirm_arg("".into());
    ui.set_confirm_label("".into());
    ui.set_temp_heater("".into());
    ui.set_wifi_ssid("".into());
    ui.set_preview(false);
    ui.global::<crate::Kb>().invoke_clear();
    ui.global::<Lock>().set_locked(true);
    set_mode(ui, "unlock");
}

fn set_mode(ui: &MainWindow, mode: &str) {
    S.with(|s| {
        let mut s = s.borrow_mut();
        s.typed.clear();
        if mode != "repeat" {
            s.new_pin = None;
        }
    });
    let l = ui.global::<Lock>();
    l.set_mode(mode.into());
    l.set_error("".into());
    show_typed(ui);
}

fn show_typed(ui: &MainWindow) {
    let n = S.with(|s| s.borrow().typed.len());
    ui.global::<Lock>().set_entered(n as i32);
}

fn save(pin: Option<[u8; 4]>) {
    S.with(|s| s.borrow_mut().pin = pin);
    if let Some(d) = crate::bridge::display() {
        d.update_settings(|s| s.pin = pin);
    }
}

fn digit(ui: &MainWindow, d: i32) {
    let full = S.with(|s| {
        let mut s = s.borrow_mut();
        if s.typed.len() < 4 {
            s.typed.push(d.clamp(0, 9) as u8);
        }
        (s.typed.len() == 4).then(|| [s.typed[0], s.typed[1], s.typed[2], s.typed[3]])
    });
    show_typed(ui);
    let Some(entered) = full else { return };
    let l = ui.global::<Lock>();
    let pin = S.with(|s| s.borrow().pin);
    let wrong = |ui: &MainWindow, text: &str| {
        S.with(|s| s.borrow_mut().typed.clear());
        show_typed(ui);
        ui.global::<Lock>().set_error(text.into());
    };
    match l.get_mode().as_str() {
        "unlock" if Some(entered) == pin => {
            l.set_locked(false);
            set_mode(ui, "");
        }
        "unlock" => wrong(ui, "Неверный PIN"),
        "new" => {
            S.with(|s| s.borrow_mut().new_pin = Some(entered));
            set_mode(ui, "repeat");
        }
        "repeat" if S.with(|s| s.borrow().new_pin) == Some(entered) => {
            save(Some(entered));
            l.set_enabled(true);
            set_mode(ui, "");
            ui.global::<Printer>().set_toast("PIN задан: экран блокируется во сне и кнопкой в шапке".into());
        }
        "repeat" => {
            set_mode(ui, "new");
            ui.global::<Lock>().set_error("PIN не совпал, введите заново".into());
        }
        "disable" if Some(entered) == pin => {
            save(None);
            l.set_enabled(false);
            set_mode(ui, "");
            ui.global::<Printer>().set_toast("Блокировка отключена".into());
        }
        "disable" => wrong(ui, "Неверный PIN"),
        _ => {}
    }
}
