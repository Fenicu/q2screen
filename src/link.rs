//! Messages between the UI thread and the printer link (Moonraker or the demo).

use std::sync::Arc;

use crate::net::NetInfo;
use crate::state::PrinterState;

/// Completion is routed by operation, independently of display strings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScriptTag {
    Level(crate::level::Action),
    Calibration(String),
    Change(&'static str),
    Runout(&'static str),
    Nozzle,
    DryStart,
    DryStop,
    Busy(String),
}

/// What the UI asks the printer to do.
#[derive(Debug, Clone)]
pub enum Command {
    /// Arbitrary G-code. The UI only sends it when no print is running.
    Gcode(String),
    /// G-code whose end the UI waits for: answered with [`Update::ScriptDone`] with the same tag.
    Script {
        tag: ScriptTag,
        script: String,
    },
    /// Baby-stepping Z during a print (mm, relative).
    ZAdjust(f64),
    /// Stop printing one object of the running print (allowed during a print).
    ExcludeObject(String),
    /// Heater target, °C (allowed during a print): heater is nozzle | bed | chamber.
    SetTemp {
        heater: String,
        value: i32,
    },
    /// Chamber light (QIDI's `caselight` pin).
    SetLight(bool),
    /// fan: part | aux | chamber; speed 0..1.
    SetFan {
        fan: String,
        speed: f64,
    },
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
    /// Current PID, input shaper and bed mesh (answered with [`Update::Calibration`]).
    QueryCalibration,
    /// Moonraker's job totals (answered with [`Update::Totals`]) and the job history.
    Stats,
}

impl Command {
    /// Commands that change the printer (blocked in view-only mode).
    pub fn is_control(&self) -> bool {
        !matches!(self, Command::ListFiles | Command::FileMeta(_) | Command::QueryCalibration | Command::Stats)
    }

    pub fn rejected(self, reason: &str) -> Update {
        match self {
            Self::Script { tag, .. } => Update::ScriptDone { tag, error: Some(reason.into()) },
            Self::Resume => Update::ResumeFailed(reason.into()),
            _ => Update::Fault(format!("{}: {reason}", self.describe())),
        }
    }

    /// Check the latest subscribed state again immediately before dispatch.
    pub fn allowed(&self, st: &PrinterState) -> bool {
        use Command::*;
        if !self.is_control() {
            return true;
        }
        if matches!(self, EmergencyStop | FirmwareRestart | KlipperRestart) {
            return st.connected;
        }
        if !st.ready() || st.print_state.is_empty() {
            return false;
        }
        match self {
            Script { tag: ScriptTag::Level(action), .. } => action.allowed(st),
            _ if st.manual_level && !st.job_running() => matches!(self, SetLight(_)),
            Resume => st.print_state == "paused",
            Script { tag: ScriptTag::Runout(_), .. } => st.print_state == "paused",
            Pause => st.print_state == "printing",
            Cancel | ExcludeObject(_) | SpeedFactor(_) | FlowFactor(_) | ZAdjust(_) | ZReset => st.job_running(),
            Gcode(_) | Script { .. } | PrintStart(_) | ClearJob => !st.job_running(),
            _ => true,
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Command::Gcode(s) => s.replace('\n', "; "),
            Command::Script { tag, .. } => format!("{tag:?}"),
            Command::QueryCalibration => "данные калибровки".into(),
            Command::Stats => "статистика".into(),
            Command::ZAdjust(d) => format!("Z {d:+.2}"),
            Command::ExcludeObject(n) => format!("исключить {n}"),
            Command::SetTemp { heater, value } => format!("{} {value}°", heater_name(heater)),
            Command::SetLight(on) => {
                if *on {
                    "свет вкл".into()
                } else {
                    "свет выкл".into()
                }
            }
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
    /// Bilinear scale-up to fit `max_w`×`max_h` (keeps the aspect ratio); never shrinks.
    /// The device renderer scales images up blockily, so big previews are prepared here.
    pub fn grow(&self, max_w: u32, max_h: u32) -> Thumb {
        let scale = (max_w as f32 / self.width as f32).min(max_h as f32 / self.height as f32);
        if scale <= 1.0 || self.width == 0 || self.height == 0 {
            return self.clone();
        }
        let w = (self.width as f32 * scale).round() as u32;
        let h = (self.height as f32 * scale).round() as u32;
        let px = |x: u32, y: u32| {
            let i = ((y * self.width + x) * 4) as usize;
            &self.rgba[i..i + 4]
        };
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            let fy = ((y as f32 + 0.5) / scale - 0.5).clamp(0.0, (self.height - 1) as f32);
            let (y0, ty) = (fy.floor() as u32, fy.fract());
            let y1 = (y0 + 1).min(self.height - 1);
            for x in 0..w {
                let fx = ((x as f32 + 0.5) / scale - 0.5).clamp(0.0, (self.width - 1) as f32);
                let (x0, tx) = (fx.floor() as u32, fx.fract());
                let x1 = (x0 + 1).min(self.width - 1);
                let (a, b, c, d) = (px(x0, y0), px(x1, y0), px(x0, y1), px(x1, y1));
                // premultiplied mixing so transparent edges don't turn dark
                let wts = [(1.0 - tx) * (1.0 - ty), tx * (1.0 - ty), (1.0 - tx) * ty, tx * ty];
                let mut acc = [0f32; 4];
                for (p, wt) in [a, b, c, d].iter().zip(wts) {
                    let al = p[3] as f32 * wt;
                    acc[0] += p[0] as f32 * al;
                    acc[1] += p[1] as f32 * al;
                    acc[2] += p[2] as f32 * al;
                    acc[3] += al;
                }
                if acc[3] < 0.5 {
                    out.extend_from_slice(&[0, 0, 0, 0]);
                } else {
                    out.extend_from_slice(&[
                        (acc[0] / acc[3]).round() as u8,
                        (acc[1] / acc[3]).round() as u8,
                        (acc[2] / acc[3]).round() as u8,
                        acc[3].round().min(255.0) as u8,
                    ]);
                }
            }
        }
        Thumb { width: w, height: h, rgba: out }
    }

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
                let color = |channel: u32| channel.checked_div(a).unwrap_or_default() as u8;
                out.extend_from_slice(&[color(r), color(g), color(b), (a / n) as u8]);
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
    Hardware(crate::hardware::Sample),
    /// A fresh command route for each connection. Old senders cannot reach a new session.
    Link(Sender, Sender),
    Fault(String),
    ResumeFailed(String),
    State(PrinterState),
    Files(Vec<FileEntry>),
    /// Small thumbnail for a row of the file list.
    FileThumb {
        path: String,
        thumb: Thumb,
    },
    Meta(FileMeta),
    /// Thumbnail of the file being printed.
    JobThumb {
        file: String,
        preview: Thumb,
        thumb: Thumb,
    },
    Net(NetInfo),
    History(History),
    /// Thumbnail of the newest job in the history.
    LastThumb {
        path: String,
        thumb: Thumb,
    },
    /// A [`Command::Script`] ended; `error` is Klipper's message if it failed.
    ScriptDone {
        tag: ScriptTag,
        error: Option<String>,
    },
    /// A line Klipper printed to the console (`notify_gcode_response`).
    GcodeResponse(String),
    Calibration(CalInfo),
    Totals(Totals),
    Toast(String),
}

/// What the printer is calibrated with now (from `configfile.settings` and `bed_mesh`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CalInfo {
    pub corners: Option<crate::level::Layout>,
    pub qidi_auto: bool,
    pub qidi_sync: bool,
    /// Kp, Ki, Kd
    pub pid_nozzle: Option<[f64; 3]>,
    pub pid_bed: Option<[f64; 3]>,
    /// Shaper type and frequency, Hz
    pub shaper_x: Option<(String, f64)>,
    pub shaper_y: Option<(String, f64)>,
    /// Profile shown on the heat map (the active one, else "kamp", else any)
    pub mesh_name: String,
    /// Rows from the front of the bed (min Y) to the back; mm
    pub mesh: Vec<Vec<f64>>,
    /// Results wait for SAVE_CONFIG
    pub save_pending: bool,
}

/// `server.history.totals`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Totals {
    pub jobs: u64,
    /// Seconds
    pub print_time: f64,
    pub filament_mm: f64,
    pub longest_print: f64,
}

/// One job of the history, for the statistics page.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct JobStat {
    pub path: String,
    pub status: String,
    /// Unix seconds by the printer's clock at the time
    pub start: f64,
    pub print_duration: f64,
    pub filament_mm: f64,
    /// From the slicer's weight for the whole file, scaled by how much was used
    pub grams: Option<f64>,
    /// How much of the file got printed (filament used against the slicer's total), 0..1
    pub fraction: Option<f64>,
}

/// Moonraker's job history, newest job first.
#[derive(Debug, Clone, Default)]
pub struct History {
    /// When each file was last printed.
    pub printed: std::collections::HashMap<String, Printed>,
    /// The newest job that is not running now.
    pub last: Option<LastJob>,
    /// Every job in the answer, newest first.
    pub jobs: Vec<JobStat>,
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

impl Update {
    pub fn job_thumb(file: String, thumb: Thumb) -> Self {
        Self::JobThumb { file, preview: thumb.grow(464, 232), thumb: thumb.shrink(120) }
    }
}

pub type Sender = tokio::sync::mpsc::Sender<Command>;
pub type Receiver = tokio::sync::mpsc::Receiver<Command>;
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
