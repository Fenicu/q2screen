//! What QIDI's PRINT_START is busy with before the first layer: heating the bed, wiping the
//! nozzle, probing the bed, heating the chamber and the nozzle. Without this the main screen
//! says «Печать 0%» for several minutes. Read off the heaters and Klipper's console (each probe
//! point prints "probe at X,Y is z=…").

use std::cell::RefCell;

use slint::ComponentHandle;

use crate::state::PrinterState;
use crate::{MainWindow, Printer};

#[derive(Default)]
struct State {
    preparing: bool,
    probes: u32,
    meshed: bool,
}

thread_local! {
    static S: RefCell<State> = RefCell::new(State::default());
}

/// A console line from Klipper.
pub fn on_response(line: &str) {
    S.with(|s| {
        let mut s = s.borrow_mut();
        if !s.preparing {
            return;
        }
        if line.contains("probe at ") {
            s.probes += 1;
        } else if line.contains("Mesh Bed Leveling Complete") {
            s.meshed = true;
        }
    });
}

/// The print is on but its first layer has not started.
fn preparing(st: &PrinterState) -> bool {
    st.print_state == "printing" && st.layer < 1 && st.progress < 0.02
}

pub fn on_state(ui: &MainWindow, st: &PrinterState) {
    let text = S.with(|s| {
        let mut s = s.borrow_mut();
        let now = preparing(st);
        if now && !s.preparing {
            *s = State { preparing: true, ..State::default() };
        }
        s.preparing = now;
        now.then(|| stage(st, s.probes, s.meshed))
    });
    let p = ui.global::<Printer>();
    let text = text.unwrap_or_default();
    if p.get_prep() != text.as_str() {
        p.set_prep(text.into());
    }
}

fn below(heater: (f64, f64), margin: f64) -> bool {
    heater.1 > 0.0 && heater.0 < heater.1 - margin
}

/// "Нагрев стола 72° → 90°", "Замер стола · точка 14", …
fn stage(st: &PrinterState, probes: u32, meshed: bool) -> String {
    let t = |h: (f64, f64)| format!("{:.0}° → {:.0}°", h.0, h.1);
    let (nozzle, bed, chamber) = (
        (st.nozzle.0 as f64, st.nozzle.1 as f64),
        (st.bed.0 as f64, st.bed.1 as f64),
        (st.chamber.0 as f64, st.chamber.1 as f64),
    );
    if probes > 0 && !meshed {
        return format!("Замер стола · точка {probes}");
    }
    // CLEAR_NOZZLE heats the nozzle to the print temperature, then cools it to 140
    if (nozzle.1 - 140.0).abs() < 0.5 && nozzle.0 > 150.0 {
        return "Очистка сопла: остывание и протирка".into();
    }
    if nozzle.1 > 140.0 && probes == 0 && below(nozzle, 3.0) {
        return format!("Нагрев сопла для очистки {}", t(nozzle));
    }
    if below(bed, 2.0) {
        return format!("Нагрев стола {}", t(bed));
    }
    if below(chamber, 2.0) {
        return format!("Нагрев камеры {}", t(chamber));
    }
    if meshed && below(nozzle, 3.0) {
        return format!("Нагрев сопла {}", t(nozzle));
    }
    if meshed {
        return "Сетка снята, сейчас начнётся печать".into();
    }
    "Парковка и выравнивание".into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stages_of_print_start() {
        let mut st = PrinterState { print_state: "printing".into(), ..PrinterState::default() };
        assert!(preparing(&st));
        st.bed = (72.0, 90.0);
        assert_eq!(stage(&st, 0, false), "Нагрев стола 72° → 90°");
        st.bed = (90.0, 90.0);
        assert_eq!(stage(&st, 14, false), "Замер стола · точка 14");
        st.nozzle = (180.0, 260.0);
        assert_eq!(stage(&st, 36, true), "Нагрев сопла 180° → 260°");
        st.layer = 1;
        assert!(!preparing(&st));
    }
}
