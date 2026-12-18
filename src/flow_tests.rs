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

#[test]
fn survey_reports_only_a_complete_set_of_final_results() {
    use crate::{Level, level::Action, link::ScriptTag};
    let (ui, mut rx) = setup();
    bridge::apply(&ui, Update::Calibration(mock::calibration()));
    while rx.try_recv().is_ok() {}
    let l = ui.global::<Level>();
    assert!(l.get_can_probe() && l.get_can_auto());
    l.invoke_run("corners".into());
    l.invoke_run("corners".into());
    let Command::Script { tag: ScriptTag::Level(Action::Corners), script } = rx.try_recv().unwrap() else { panic!() };
    assert!(script.starts_with("G28\nZ_TILT_ADJUST PROBE_SPEED=2\nG28\nM400\nG90\nG1 Z10 F600\n"));
    assert_eq!(script.lines().filter(|l| *l == "PROBE PROBE_SPEED=2").count(), 4);
    assert!(
        !script.contains("M4031")
            && !script.contains("M4029")
            && !script.contains("SAVE_CONFIG")
            && !script.contains("M104")
    );
    assert!(rx.try_recv().is_err());
    assert!(!ui.global::<Printer>().get_can_start());
    for (i, z) in [-0.01, 0.02, -0.03, 0.00].iter().enumerate() {
        bridge::apply(&ui, Update::GcodeResponse(format!("echo: Q2SCREEN_CORNER_{}", i + 1)));
        bridge::apply(&ui, Update::GcodeResponse("// probe at 30.000,30.000 is z=0.1".into()));
        bridge::apply(&ui, Update::GcodeResponse(format!("// Result is z={z:.6}")));
    }
    bridge::apply(&ui, Update::GcodeResponse("echo: Q2SCREEN_CORNER_END".into()));
    assert!(!l.get_show_results());
    bridge::apply(&ui, Update::ScriptDone { tag: ScriptTag::Level(Action::Corners), error: None });
    assert!(l.get_show_results());
    assert_eq!(l.get_span(), "0.050 мм");
    l.invoke_run("corners".into());
    bridge::apply(&ui, Update::ScriptDone { tag: ScriptTag::Level(Action::Corners), error: None });
    assert!(!l.get_show_results());
}

#[test]
fn full_calibration_is_one_stock_command_and_never_replayed() {
    use crate::{Level, level::Action, link::ScriptTag};
    let (ui, mut rx) = setup();
    let l = ui.global::<Level>();
    assert!(!l.get_can_auto());
    bridge::apply(&ui, Update::Calibration(mock::calibration()));
    while rx.try_recv().is_ok() {}
    l.invoke_run("auto".into());
    assert!(matches!(rx.try_recv(),Ok(Command::Script{tag:ScriptTag::Level(Action::Auto),script}) if script=="M4029"));
    bridge::apply(&ui, Update::State(mock::state("offline")));
    assert!(!l.get_pending() && !l.get_can_auto());
    assert!(rx.try_recv().is_err());
}

#[test]
fn leveling_is_guarded_against_heating_motion_and_prints() {
    use crate::{Level, level::Action};
    let (ui, _rx) = setup();
    let l = ui.global::<Level>();
    assert!(!l.get_can_probe());
    bridge::apply(&ui, Update::Calibration(mock::calibration()));
    let mut st = mock::state("idle");
    st.nozzle.1 = 180.0;
    bridge::apply(&ui, Update::State(st.clone()));
    assert!(!Action::Corners.allowed(&st) && !l.get_can_probe());
    st.nozzle.1 = 0.0;
    st.nozzle.0 = 110.;
    bridge::apply(&ui, Update::State(st.clone()));
    assert!(!Action::Tilt.allowed(&st) && !l.get_can_probe() && !l.get_can_tilt());
    st.nozzle.0 = 30.;
    st.idle = false;
    for s in [st, mock::state("printing"), mock::state("paused"), mock::state("offline")] {
        bridge::apply(&ui, Update::State(s.clone()));
        assert!(!Action::Corners.allowed(&s) && !Action::Tilt.allowed(&s));
        assert!(!l.get_can_probe() && !l.get_can_tilt());
    }
}

#[test]
fn mechanical_sync_is_a_separate_service_action() {
    use crate::{Level, level::Action, link::ScriptTag};
    let (ui, mut rx) = setup();
    let l = ui.global::<Level>();
    while rx.try_recv().is_ok() {}
    l.invoke_run("service".into());
    assert!(rx.try_recv().is_err());
    bridge::apply(&ui, Update::Calibration(mock::calibration()));
    l.invoke_run("service".into());
    l.invoke_run("service".into());
    assert!(
        matches!(rx.try_recv(),Ok(Command::Script{tag:ScriptTag::Level(Action::Service),script}) if script=="M4031\nG28\nM400")
    );
    assert!(rx.try_recv().is_err() && !l.get_can_probe());
}

#[test]
fn tilt_needs_positive_confirmation() {
    use crate::{Level, level::Action, link::ScriptTag};
    let (ui, mut rx) = setup();
    let l = ui.global::<Level>();
    let mut unsupported = mock::calibration();
    unsupported.qidi_sync = false;
    bridge::apply(&ui, Update::Calibration(unsupported));
    assert!(l.get_can_probe() && l.get_can_tilt() && !l.get_can_service() && !l.get_can_auto());
    bridge::apply(&ui, Update::Calibration(mock::calibration()));
    while rx.try_recv().is_ok() {}
    l.invoke_run("tilt".into());
    assert!(
        matches!(rx.try_recv(),Ok(Command::Script{tag:ScriptTag::Level(Action::Tilt),script}) if script=="G28\nZ_TILT_ADJUST PROBE_SPEED=2\nG28\nM400")
    );
    assert!(l.get_pending());
    bridge::apply(&ui, Update::ScriptDone { tag: ScriptTag::Level(Action::Tilt), error: None });
    assert!(l.get_note().contains("не подтверждена"));
    l.invoke_run("tilt".into());
    let mut st = mock::state("idle");
    st.tilt = Some(true);
    bridge::apply(&ui, Update::State(st));
    bridge::apply(&ui, Update::ScriptDone { tag: ScriptTag::Level(Action::Tilt), error: None });
    assert!(l.get_note().contains("скорректирован"));
}

#[test]
fn missing_trigger_at_second_corner_shows_location_without_retry() {
    use crate::{Level, level::Action, link::ScriptTag};
    let (ui, mut rx) = setup();
    bridge::apply(&ui, Update::Calibration(mock::calibration()));
    while rx.try_recv().is_ok() {}
    let l = ui.global::<Level>();
    l.invoke_run("corners".into());
    assert!(matches!(rx.try_recv(), Ok(Command::Script { tag: ScriptTag::Level(Action::Corners), .. })));
    for line in [
        "echo: Q2SCREEN_CORNER_1",
        "// probe at 29.998,29.998 is z=2.208750",
        "// probe at 29.998,29.998 is z=2.206719",
        "// Result is z=2.207734",
        "echo: Q2SCREEN_CORNER_2",
    ] {
        bridge::apply(&ui, Update::GcodeResponse(line.into()));
    }
    bridge::apply(
        &ui,
        Update::ScriptDone {
            tag: ScriptTag::Level(Action::Corners),
            error: Some("No trigger on probe after full movement".into()),
        },
    );
    assert!(!l.get_show_results() && !l.get_pending());
    assert!(ui.global::<Printer>().get_fault().contains("спереди справа"));
    assert!(rx.try_recv().is_err());
}
