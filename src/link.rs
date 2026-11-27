//! Messages between the UI thread and the printer link (Moonraker or the demo).

use std::sync::Arc;

use crate::net::NetInfo;
use crate::state::PrinterState;

/// What the UI asks the printer to do.
#[derive(Debug, Clone)]
pub enum Command {
    /// Arbitrary G-code. The UI only sends it when no print is running.
    Gcode(String),
    /// G-code whose end the UI waits for: answered with [`Update::ScriptDone`] with the same tag.
    Script { tag: String, script: String },
    /// Baby-stepping Z during a print (mm, relative).
    ZAdjust(f64),
    /// Stop printing one object of the running print (allowed during a print).
    ExcludeObject(String),
    /// Heater target, °C (allowed during a print): heater is nozzle | bed | chamber.
    SetTemp { heater: String, value: i32 },
    /// Chamber light (QIDI's `caselight` pin).
    SetLight(bool),
    /// fan: part | aux | chamber; speed 0..1.
    SetFan { fan: String, speed: f64 },
    /// Print speed factor, percent (M220).
    SpeedFactor(i32),
    /// Extrusion (flow) factor, percent (M221).
    FlowFactor(i32),
    /// Z-offset back to 0.
    ZReset,
    /// Forget the finished job (back to standby).
    ClearJob,
    PrintStart(String),
    Pause,
    Resume,
    Cancel,
    EmergencyStop,
    FirmwareRestart,
    KlipperRestart,
    ListFiles,
    FileMeta(String),
}

impl Command {
    /// Commands that change the printer (blocked in view-only mode).
    pub fn is_control(&self) -> bool {
        !matches!(self, Command::ListFiles | Command::FileMeta(_))
    }

    pub fn describe(&self) -> String {
        match self {
            Command::Gcode(s) => s.replace('\n', "; "),
            Command::Script { tag, .. } => format!("замена пластика ({tag})"),
            Command::ZAdjust(d) => format!("Z {d:+.2}"),
            Command::ExcludeObject(n) => format!("исключить {n}"),
            Command::SetTemp { heater, value } => format!("{} {value}°", heater_name(heater)),
            Command::SetLight(on) => if *on { "свет вкл".into() } else { "свет выкл".into() },
            Command::SetFan { fan, speed } => format!("вентилятор {} {:.0}%", fan_name(fan), speed * 100.0),
            Command::SpeedFactor(p) => format!("скорость {p}%"),
            Command::FlowFactor(p) => format!("поток {p}%"),
            Command::ZReset => "Z-offset 0".into(),
            Command::ClearJob => "убрать печать".into(),
            Command::PrintStart(p) => format!("печать {p}"),
            Command::Pause => "пауза".into(),
            Command::Resume => "продолжить".into(),
            Command::Cancel => "отмена".into(),
            Command::EmergencyStop => "аварийный стоп".into(),
            Command::FirmwareRestart => "перезапуск прошивки".into(),
            Command::KlipperRestart => "перезапуск Klipper".into(),
            Command::ListFiles => "список файлов".into(),
            Command::FileMeta(p) => format!("данные {p}"),
        }
    }
}

pub fn heater_name(heater: &str) -> &'static str {
    match heater {
        "nozzle" => "сопло",
        "bed" => "стол",
        "chamber" => "камера",
        _ => "нагреватель",
    }
}

/// Klipper `fan_generic` names on the Q2.
pub fn fan_object(fan: &str) -> Option<&'static str> {
    match fan {
        "part" => Some("cooling_fan"),
        "aux" => Some("auxiliary_cooling_fan"),
        "chamber" => Some("chamber_circulation_fan"),
        _ => None,
    }
}

pub fn fan_name(fan: &str) -> &'static str {
    match fan {
        "part" => "обдува",
        "aux" => "боковой",
        "chamber" => "камеры",
        _ => "",
    }
}

/// G-code for a heater target, clamped to what the Q2 allows. None for an unknown heater.
pub fn set_temp_gcode(heater: &str, value: i32) -> Option<String> {
    let (cmd, max) = match heater {
        "nozzle" => ("M104", 350),
        "bed" => ("M140", 120),
        "chamber" => ("M141", 65),
        _ => return None,
    };
    Some(format!("{cmd} S{}", value.clamp(0, max)))
}

#[derive(Debug, Clone)]
pub struct FileEntry {
    pub path: String,
    /// Unix time by the printer's clock, seconds.
    pub modified: f64,
    pub size: u64,
}

#[derive(Debug, Clone)]
pub struct Thumb {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Thumb {
    /// Box-filter down to at most `max` pixels on the long side (alpha-weighted).
    pub fn shrink(&self, max: u32) -> Thumb {
        let long = self.width.max(self.height);
        if long <= max || max == 0 {
            return self.clone();
        }
        let scale = long as f32 / max as f32;
        let w = ((self.width as f32 / scale).round() as u32).max(1);
        let h = ((self.height as f32 / scale).round() as u32).max(1);
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            let y0 = (y as f32 * scale) as u32;
            let y1 = (((y + 1) as f32 * scale) as u32).clamp(y0 + 1, self.height);
            for x in 0..w {
                let x0 = (x as f32 * scale) as u32;
                let x1 = (((x + 1) as f32 * scale) as u32).clamp(x0 + 1, self.width);
                let (mut r, mut g, mut b, mut a, mut n) = (0u32, 0u32, 0u32, 0u32, 0u32);
                for sy in y0..y1 {
                    for sx in x0..x1 {
                        let i = ((sy * self.width + sx) * 4) as usize;
                        let pa = self.rgba[i + 3] as u32;
                        r += self.rgba[i] as u32 * pa;
                        g += self.rgba[i + 1] as u32 * pa;
                        b += self.rgba[i + 2] as u32 * pa;
                        a += pa;
                        n += 1;
                    }
                }
                if a == 0 {
                    out.extend_from_slice(&[0, 0, 0, 0]);
                } else {
                    out.extend_from_slice(&[(r / a) as u8, (g / a) as u8, (b / a) as u8, (a / n) as u8]);
                }
            }
        }
        Thumb { width: w, height: h, rgba: out }
    }
}

#[derive(Debug, Clone, Default)]
pub struct FileMeta {
    pub path: String,
    pub estimated_time: Option<f64>,
    pub filament_g: Option<f64>,
    pub layer_height: Option<f64>,
    pub filament_type: Option<String>,
    pub thumb: Option<Thumb>,
}

/// What the printer and network links report back to the UI.
#[derive(Debug, Clone)]
pub enum Update {
    State(PrinterState),
    Files(Vec<FileEntry>),
    /// Small thumbnail for a row of the file list.
    FileThumb { path: String, thumb: Thumb },
    Meta(FileMeta),
    /// Thumbnail of the file being printed.
    JobThumb { file: String, thumb: Thumb },
    Net(NetInfo),
    History(History),
    /// Thumbnail of the newest job in the history.
    LastThumb { path: String, thumb: Thumb },
    /// A [`Command::Script`] ended; `error` is Klipper's message if it failed.
    ScriptDone { tag: String, error: Option<String> },
    Toast(String),
}

/// Moonraker's job history, newest job first.
#[derive(Debug, Clone, Default)]
pub struct History {
    /// When each file was last printed.
    pub printed: std::collections::HashMap<String, Printed>,
    /// The newest job that is not running now.
    pub last: Option<LastJob>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Printed {
    /// 0 = the newest job. Job ids keep their order even when the printer's clock was
    /// wrong at the time, so sorting uses this rather than `start`.
    pub rank: usize,
    /// Unix seconds by the printer's clock at the time.
    pub start: f64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct LastJob {
    pub path: String,
    /// completed | cancelled | error | klippy_shutdown | klippy_disconnect | interrupted
    pub status: String,
    pub end_time: f64,
    pub print_duration: f64,
    /// Millimetres of filament.
    pub filament_mm: f64,
    /// The G-code file is still on the printer.
    pub exists: bool,
}

/// Long side of the list thumbnails, pixels.
pub const LIST_THUMB: u32 = 48;
/// Long side of the "last print" thumbnail on the main screen, pixels.
pub const LAST_THUMB: u32 = 120;

pub type Sender = tokio::sync::mpsc::UnboundedSender<Command>;
pub type Receiver = tokio::sync::mpsc::UnboundedReceiver<Command>;
pub type OnUpdate = Arc<dyn Fn(Update) + Send + Sync>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heater_targets_are_clamped_to_q2_limits() {
        assert_eq!(set_temp_gcode("nozzle", 260).as_deref(), Some("M104 S260"));
        assert_eq!(set_temp_gcode("nozzle", 400).as_deref(), Some("M104 S350"));
        assert_eq!(set_temp_gcode("bed", 150).as_deref(), Some("M140 S120"));
        assert_eq!(set_temp_gcode("chamber", 70).as_deref(), Some("M141 S65"));
        assert_eq!(set_temp_gcode("chamber", -5).as_deref(), Some("M141 S0"));
        assert_eq!(set_temp_gcode("fan", 10), None);
    }
}
