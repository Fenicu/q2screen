//! Screen settings kept in a small JSON file.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::material::Material;

/// Display size the touch coordinates are mapped onto.
pub const SCREEN_W: f32 = 480.0;
pub const SCREEN_H: f32 = 272.0;

/// Raw touch coordinates → screen pixels. The defaults treat raw values as pixels,
/// which is what QIDI's own screen program does on the Q2.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TouchCalibration {
    /// Raw values at the left and right edges (after swap_xy)
    pub min_x: i32,
    pub max_x: i32,
    /// Raw values at the top and bottom edges (after swap_xy)
    pub min_y: i32,
    pub max_y: i32,
    pub swap_xy: bool,
    pub invert_x: bool,
    pub invert_y: bool,
}

impl Default for TouchCalibration {
    fn default() -> Self {
        Self {
            min_x: 0,
            max_x: SCREEN_W as i32,
            min_y: 0,
            max_y: SCREEN_H as i32,
            swap_xy: false,
            invert_x: false,
            invert_y: false,
        }
    }
}

impl TouchCalibration {
    pub fn map(&self, raw_x: i32, raw_y: i32) -> (f32, f32) {
        let (rx, ry) = if self.swap_xy { (raw_y, raw_x) } else { (raw_x, raw_y) };
        let mut fx = (rx - self.min_x) as f32 / (self.max_x - self.min_x).max(1) as f32;
        let mut fy = (ry - self.min_y) as f32 / (self.max_y - self.min_y).max(1) as f32;
        if self.invert_x {
            fx = 1.0 - fx;
        }
        if self.invert_y {
            fy = 1.0 - fy;
        }
        ((fx * SCREEN_W).clamp(0.0, SCREEN_W - 1.0), (fy * SCREEN_H).clamp(0.0, SCREEN_H - 1.0))
    }

    fn from_json(v: &Value) -> Self {
        let d = Self::default();
        let i = |k: &str, def: i32| v.get(k).and_then(Value::as_i64).map(|n| n as i32).unwrap_or(def);
        let b = |k: &str| v.get(k).and_then(Value::as_bool).unwrap_or(false);
        Self {
            min_x: i("min_x", d.min_x),
            max_x: i("max_x", d.max_x),
            min_y: i("min_y", d.min_y),
            max_y: i("max_y", d.max_y),
            swap_xy: b("swap_xy"),
            invert_x: b("invert_x"),
            invert_y: b("invert_y"),
        }
    }

    fn to_json(self) -> Value {
        json!({
            "min_x": self.min_x, "max_x": self.max_x,
            "min_y": self.min_y, "max_y": self.max_y,
            "swap_xy": self.swap_xy, "invert_x": self.invert_x, "invert_y": self.invert_y,
        })
    }
}

/// Order of the file list.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum FileSort {
    /// Newest upload first
    #[default]
    Date,
    Name,
    /// Most recently printed first, then never-printed files by date
    Printed,
}

impl FileSort {
    pub fn as_str(self) -> &'static str {
        match self {
            FileSort::Date => "date",
            FileSort::Name => "name",
            FileSort::Printed => "printed",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "name" => FileSort::Name,
            "printed" => FileSort::Printed,
            _ => FileSort::Date,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Settings {
    /// Minutes without touches before the backlight goes off; 0 = never.
    pub sleep_minutes: u32,
    /// Backlight while awake, percent.
    pub brightness: u32,
    pub touch: TouchCalibration,
    pub files_sort: FileSort,
    /// Filament in the extruder, as of the last filament change; None = empty or unknown.
    pub loaded: Option<Material>,
    /// Screen lock PIN (4 digits); None = no lock.
    pub pin: Option<[u8; 4]>,
    /// Filament drying in progress (kept so a restart of q2screen picks it up).
    pub dry: Option<DryJob>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DryJob {
    pub material: Material,
    /// Chamber and bed, °C
    pub temp: u32,
    /// Unix seconds
    pub start: i64,
    pub minutes: u32,
    pub stopping: bool,
}

impl DryJob {
    pub fn end(&self) -> i64 {
        self.start + self.minutes as i64 * 60
    }

    fn to_json(self) -> Value {
        json!({"material": self.material.key(), "temp": self.temp, "start": self.start, "minutes": self.minutes, "stopping": self.stopping})
    }

    fn from_json(v: &Value) -> Option<Self> {
        Some(Self {
            material: Material::parse(v.get("material")?.as_str()?)?,
            temp: (v.get("temp")?.as_u64()? as u32).min(65),
            start: v.get("start")?.as_i64()?,
            stopping: v.get("stopping").and_then(Value::as_bool).unwrap_or(false),
            minutes: v.get("minutes")?.as_u64()? as u32,
        })
    }
}

pub fn pin_to_string(pin: [u8; 4]) -> String {
    pin.iter().map(|d| char::from(b'0' + d % 10)).collect()
}

pub fn pin_parse(s: &str) -> Option<[u8; 4]> {
    let d: Vec<u8> = s.bytes().map(|b| b.wrapping_sub(b'0')).collect();
    (d.len() == 4 && d.iter().all(|x| *x < 10)).then(|| [d[0], d[1], d[2], d[3]])
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            sleep_minutes: 5,
            brightness: 80,
            touch: TouchCalibration::default(),
            files_sort: FileSort::Date,
            loaded: None,
            pin: None,
            dry: None,
        }
    }
}

pub fn default_path() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config/q2screen/settings.json"))
}

pub fn load(path: &Path) -> Settings {
    let mut s = Settings::default();
    let Ok(text) = std::fs::read_to_string(path) else { return s };
    let Ok(v) = serde_json::from_str::<Value>(&text) else {
        log::warn!("{}: not valid JSON, using defaults", path.display());
        return s;
    };
    if let Some(m) = v.get("sleep_minutes").and_then(Value::as_u64) {
        s.sleep_minutes = m.min(24 * 60) as u32;
    }
    if let Some(b) = v.get("brightness").and_then(Value::as_u64) {
        s.brightness = (b as u32).clamp(10, 100);
    }
    if let Some(t) = v.get("touch") {
        s.touch = TouchCalibration::from_json(t);
    }
    if let Some(f) = v.get("files_sort").and_then(Value::as_str) {
        s.files_sort = FileSort::parse(f);
    }
    s.loaded = v.get("loaded_material").and_then(Value::as_str).and_then(Material::parse);
    s.pin = v.get("lock_pin").and_then(Value::as_str).and_then(pin_parse);
    s.dry = v.get("drying").and_then(DryJob::from_json);
    s
}

pub fn save(path: &Path, s: &Settings) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = serde_json::to_string_pretty(&json!({
        "sleep_minutes": s.sleep_minutes,
        "brightness": s.brightness,
        "touch": s.touch.to_json(),
        "files_sort": s.files_sort.as_str(),
        "loaded_material": s.loaded.map(Material::key),
        "lock_pin": s.pin.map(pin_to_string),
        "drying": s.dry.map(DryJob::to_json),
    }))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text + "\n")?;
    std::fs::rename(tmp, path)
}
