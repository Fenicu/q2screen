//! Exercise the real Slint callbacks without a display or a printer.
use crate::{
    Calib, Dryer, Kb, Lock, MainWindow, Printer, Runout, bridge,
    link::{Command, Update},
    mock,
};
use slint::{
    ComponentHandle,
    platform::{
        Platform, WindowAdapter,
        software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
    },
};
use std::rc::Rc;

struct Headless(Rc<MinimalSoftwareWindow>);
impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

pub fn setup() -> (MainWindow, crate::link::Receiver) {
    let _ = slint::platform::set_platform(Box::new(Headless(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))));
    let ui = MainWindow::new().unwrap();
    bridge::init(&ui, None);
    ui.global::<Printer>().set_control_enabled(true);
    let (tx, rx) = tokio::sync::mpsc::channel(16);
    bridge::wire(&ui, std::sync::mpsc::channel().0);
    bridge::apply(&ui, Update::Link(tx.clone(), tx));
    bridge::apply(&ui, Update::State(mock::state("idle")));
    (ui, rx)
}

#[test]
fn sleep_clears_dialogs_and_password() {
    let (ui, _) = setup();
    crate::lock::init(&ui, Some([1, 2, 3, 4]));
    for n in 1..=4 {
        ui.global::<Lock>().invoke_digit(n);
    }
    assert!(!ui.global::<Lock>().get_locked());
    ui.set_confirm("cancel".into());
    ui.set_wifi_ssid("Network".into());
    ui.set_temp_heater("bed".into());
    ui.global::<Kb>().invoke_key("password".into());
    crate::lock::on_sleep(&ui);
    assert!(ui.global::<Lock>().get_locked());
    assert!(ui.get_wifi_ssid().is_empty() && ui.get_temp_heater().is_empty() && ui.get_confirm().is_empty());
    assert!(ui.global::<Kb>().get_text().is_empty());
}

#[test]
fn read_only_and_busy_prevent_starts() {
    let (ui, mut rx) = setup();
    let p = ui.global::<Printer>();
    p.set_control_enabled(false);
    assert!(!p.get_can_control());
    ui.global::<Dryer>().invoke_start();
    assert!(!ui.global::<Dryer>().get_active());
    p.set_control_enabled(true);
    crate::task::start_busy(&ui, "test");
    assert!(!p.get_can_start());
    p.invoke_print_start("a.gcode".into());
    while let Ok(c) = rx.try_recv() {
        assert!(!c.is_control());
    }
    crate::task::end_busy(&ui);
    assert!(p.get_can_start());
}

#[test]
fn dryer_needs_reply_and_both_heaters_off() {
    let (ui, mut rx) = setup();
    let d = ui.global::<Dryer>();
    d.invoke_start();
    assert!(d.get_pending());
    let mut st = mock::state("idle");
    st.bed.1 = d.get_temp() as f32;
    st.chamber.1 = st.bed.1;
    bridge::apply(&ui, Update::State(st.clone()));
    assert!(d.get_pending());
    crate::dryer::completed(&ui, crate::link::ScriptTag::DryStart, None);
    assert!(d.get_active() && !d.get_pending());
    d.invoke_stop();
    crate::dryer::completed(&ui, crate::link::ScriptTag::DryStop, Some("refused".into()));
    assert!(d.get_active() && !d.get_pending());
    d.invoke_stop();
    crate::dryer::completed(&ui, crate::link::ScriptTag::DryStop, None);
    st.chamber.1 = 0.0;
    bridge::apply(&ui, Update::State(st.clone()));
    assert!(d.get_active());
    st.bed.1 = 0.0;
    bridge::apply(&ui, Update::State(st));
    assert!(!d.get_active());
    let mut count = 0;
    while let Ok(c) = rx.try_recv() {
        if matches!(c, Command::Script { .. }) {
            count += 1;
        }
    }
    assert_eq!(count, 3);
}

#[test]
fn failed_resume_allows_retry_and_disconnect_clears_busy() {
    let (ui, _rx) = setup();
    let mut st = mock::state("runout");
    bridge::apply(&ui, Update::State(st.clone()));
    st.filament_detected = true;
    bridge::apply(&ui, Update::State(st));
    let r = ui.global::<Runout>();
    r.invoke_load();
    crate::runout::on_script_done(&ui, "load", None);
    r.invoke_resume();
    assert_eq!(r.get_step(), "resume");
    bridge::apply(&ui, Update::ResumeFailed("refused".into()));
    assert_eq!(r.get_step(), "check");
    assert!(r.get_hint().contains("refused"));
    r.invoke_more();
    assert!(r.get_busy());
    bridge::apply(&ui, Update::State(mock::state("offline")));
    assert!(!r.get_busy() && !r.get_active());
}

#[test]
fn shutdown_does_not_confirm_mesh() {
    let (ui, _rx) = setup();
    ui.global::<Calib>().invoke_start("mesh".into());
    crate::calib::on_script_done(&ui, "mesh", Some("Klippy shutdown".into()));
    assert!(ui.global::<Calib>().get_status_error());
}
