//! Backlight and screen sleep: off after inactivity, back on at the next touch.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::ComponentHandle;

use crate::settings::{self, Settings, TouchCalibration};
use crate::{MainWindow, Screen};

/// `/sys/class/backlight/<dev>/brightness`.
pub struct Backlight {
    path: PathBuf,
    max: u32,
}

impl Backlight {
    pub fn detect() -> Option<Self> {
        let dir = std::fs::read_dir("/sys/class/backlight").ok()?.flatten().next()?.path();
        let max = std::fs::read_to_string(dir.join("max_brightness")).ok()?.trim().parse().ok()?;
        log::info!("backlight {} (max {max})", dir.display());
        Some(Self { path: dir.join("brightness"), max })
    }

    fn set_percent(&self, pct: u32) {
        let v = if pct == 0 { 0 } else { (self.max * pct.min(100) / 100).max(1) };
        if let Err(e) = std::fs::write(&self.path, v.to_string()) {
            log::warn!("backlight {}: {e}", self.path.display());
        }
    }
}

/// Lives on the UI thread.
pub struct Display {
    ui: slint::Weak<MainWindow>,
    backlight: Option<Backlight>,
    settings: Cell<Settings>,
    settings_path: Option<PathBuf>,
    last_activity: Cell<Instant>,
    sleeping: Cell<bool>,
    timer: slint::Timer,
}

impl Display {
    pub fn new(ui: &MainWindow, backlight: Option<Backlight>, settings_path: Option<PathBuf>) -> Rc<Self> {
        let s = settings_path.as_deref().map(settings::load).unwrap_or_default();
        let d = Rc::new(Self {
            ui: ui.as_weak(),
            backlight,
            settings: Cell::new(s),
            settings_path,
            last_activity: Cell::new(Instant::now()),
            sleeping: Cell::new(false),
            timer: slint::Timer::default(),
        });
        d.show_settings();
        if let Some(b) = &d.backlight {
            b.set_percent(s.brightness);
        }
        let weak = Rc::downgrade(&d);
        d.timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
            if let Some(d) = weak.upgrade() {
                d.tick();
            }
        });
        d
    }

    fn show_settings(&self) {
        let s = self.settings.get();
        if let Some(ui) = self.ui.upgrade() {
            let sc = ui.global::<Screen>();
            sc.set_sleep_minutes(s.sleep_minutes as i32);
            sc.set_brightness(s.brightness as i32);
        }
    }

    fn tick(&self) {
        let s = self.settings.get();
        if s.sleep_minutes > 0
            && !self.sleeping.get()
            && self.last_activity.get().elapsed() >= Duration::from_secs(s.sleep_minutes as u64 * 60)
        {
            self.sleep();
        }
    }

    fn sleep(&self) {
        log::info!("screen off");
        self.sleeping.set(true);
        if let Some(b) = &self.backlight {
            b.set_percent(0);
        }
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<Screen>().set_sleeping(true);
            crate::lock::on_sleep(&ui);
        }
    }

    /// A touch or an event worth showing: keep awake, or wake up.
    pub fn activity(&self) {
        self.last_activity.set(Instant::now());
        if self.sleeping.replace(false) {
            log::info!("screen on");
            if let Some(b) = &self.backlight {
                b.set_percent(self.settings.get().brightness);
            }
            // Keep the black overlay a moment so the waking tap can't press a button.
            let ui = self.ui.clone();
            slint::Timer::single_shot(Duration::from_millis(450), move || {
                if let Some(ui) = ui.upgrade() {
                    ui.global::<Screen>().set_sleeping(false);
                }
            });
        }
    }

    pub fn settings(&self) -> Settings {
        self.settings.get()
    }

    pub fn touch_calibration(&self) -> TouchCalibration {
        self.settings.get().touch
    }

    pub fn update_settings(&self, change: impl FnOnce(&mut Settings)) {
        let mut s = self.settings.get();
        change(&mut s);
        self.settings.set(s);
        self.last_activity.set(Instant::now());
        if !self.sleeping.get() {
            if let Some(b) = &self.backlight {
                b.set_percent(s.brightness);
            }
        }
        if let Some(p) = &self.settings_path {
            if let Err(e) = settings::save(p, &s) {
                log::warn!("saving {}: {e}", p.display());
            }
        }
        self.show_settings();
    }
}
