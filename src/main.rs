mod bridge;
mod calib;
mod change;
mod display;
mod dryer;
#[cfg(test)]
mod flow_tests;
mod hardware;
mod level;
mod link;
mod lock;
mod material;
mod mock;
mod moonraker;
mod net;
mod nozzle;
mod prep;
mod runout;
mod settings;
mod snapshot;
mod state;
mod stats;
mod task;
mod touch;

use std::path::PathBuf;
use std::sync::Arc;

use slint::ComponentHandle;

slint::include_modules!();

const DEFAULT_URL: &str = "ws://127.0.0.1:7125/websocket";

const USAGE: &str = "\
q2screen [options]
  --moonraker URL     Moonraker websocket (default ws://127.0.0.1:7125/websocket, env Q2SCREEN_MOONRAKER)
  --view-only         force read-only mode, including on the printer
  --version           show version and exit
  --allow-control     send commands even when Moonraker is not on this machine
  --mock SCENARIO     demo printer and network: printing | paused | runout | complete | idle | shutdown | offline
  --net MODE          network page: local (wpa_supplicant on this machine) | mock | none
  --settings FILE     screen settings (default ~/.config/q2screen/settings.json)
  --snapshot FILE     render one 480x272 frame to a PNG and exit
    --page N          0 status, 1 files, 2 filament, 3 motion, 4 fans, 5 network, 6 system, 7 objects, 8 tune, 9 dryer, 10 calibration, 11 stats, 12 hardware, 13 leveling
    --select PATH     open this file's card on the files page
    --confirm KIND    cancel | estop | fw | klipper | exclude:NAME | forget:SSID | reprint:FILE
    --wifi SSID       show the password keyboard for this network
    --temp HEATER     open the temperature dialog: nozzle | bed | chamber
    --change STEP     show the filament change: setup | unloading | remove | insert | loading | check | finishing | failed
    --toast TEXT      show a toast
    --sleep           show the screen asleep
    --preview         show the printing model full screen
    --lock            show the lock screen (PIN 1234)
    --dry             show a filament drying in progress
    --demo NAME       show a job screen: corners, nozzle, runout-unload/insert/load/check, cal-mesh, cal-shaper, busy, prep";

pub struct Options {
    pub url: String,
    pub view_only: bool,
    pub allow_control: bool,
    pub mock: Option<String>,
    pub net: Option<String>,
    pub settings: Option<PathBuf>,
    pub snapshot: Option<String>,
    pub page: i32,
    pub select: Option<String>,
    pub confirm: Option<String>,
    pub change: Option<String>,
    pub wifi: Option<String>,
    pub temp: Option<String>,
    pub toast: Option<String>,
    pub sleep: bool,
    pub preview: bool,
    pub lock: bool,
    pub dry: bool,
    /// Snapshot of a job screen: nozzle | runout-STEP | cal-mesh | cal-shaper | busy | prep
    pub demo: Option<String>,
}

impl Options {
    fn parse() -> anyhow::Result<Self> {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let mut o = Options {
            url: std::env::var("Q2SCREEN_MOONRAKER").unwrap_or_else(|_| DEFAULT_URL.into()),
            view_only: false,
            allow_control: false,
            mock: None,
            net: None,
            settings: None,
            snapshot: None,
            page: 0,
            select: None,
            confirm: None,
            change: None,
            wifi: None,
            temp: None,
            toast: None,
            sleep: false,
            preview: false,
            lock: false,
            dry: false,
            demo: None,
        };
        let mut it = args.into_iter();
        while let Some(a) = it.next() {
            let mut val = || it.next().ok_or_else(|| anyhow::anyhow!("{a} needs a value\n\n{USAGE}"));
            match a.as_str() {
                "--moonraker" => o.url = val()?,
                "--view-only" => o.view_only = true,
                "--allow-control" => o.allow_control = true,
                "--mock" => o.mock = Some(val()?),
                "--net" => o.net = Some(val()?),
                "--settings" => o.settings = Some(val()?.into()),
                "--snapshot" => o.snapshot = Some(val()?),
                "--page" => o.page = val()?.parse()?,
                "--select" => o.select = Some(val()?),
                "--confirm" => o.confirm = Some(val()?),
                "--change" => o.change = Some(val()?),
                "--wifi" => o.wifi = Some(val()?),
                "--temp" => o.temp = Some(val()?),
                "--toast" => o.toast = Some(val()?),
                "--sleep" => o.sleep = true,
                "--preview" => o.preview = true,
                "--lock" => o.lock = true,
                "--dry" => o.dry = true,
                "--demo" => o.demo = Some(val()?),
                "--version" => {
                    println!("q2screen {}", env!("CARGO_PKG_VERSION"));
                    std::process::exit(0);
                }
                "-h" | "--help" => {
                    println!("{USAGE}");
                    std::process::exit(0);
                }
                other => anyhow::bail!("unknown option {other}\n\n{USAGE}"),
            }
        }
        Ok(o)
    }

    fn local(&self) -> bool {
        self.url.parse::<tokio_tungstenite::tungstenite::http::Uri>().ok().is_some_and(|uri| {
            uri.scheme_str() == Some("ws") && matches!(uri.host(), Some("127.0.0.1" | "localhost" | "[::1]"))
        })
    }

    /// Commands go out only on the printer itself (Moonraker on localhost),
    /// with `--allow-control`, or to the demo printer.
    pub fn control_enabled(&self) -> bool {
        !self.view_only && (self.allow_control || self.local() || self.mock.is_some())
    }

    pub fn net_unavailable_text(&self) -> String {
        "Сеть настраивается на самом принтере. Здесь её можно посмотреть в демо-режиме (--mock).".into()
    }

    fn net_mode(&self) -> net::NetMode {
        if self.view_only {
            return net::NetMode::Unavailable("Только просмотр".into());
        }
        match self.net.as_deref() {
            Some("local") => net::NetMode::Local,
            Some("mock") => net::NetMode::Mock,
            Some(_) => net::NetMode::Unavailable(self.net_unavailable_text()),
            None if self.mock.is_some() => net::NetMode::Mock,
            None if cfg!(feature = "device") => net::NetMode::Local,
            None => net::NetMode::Unavailable(self.net_unavailable_text()),
        }
    }
}

fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let opts = Options::parse()?;

    if let Some(path) = &opts.snapshot {
        return snapshot::run(&opts, path);
    }

    let ui = MainWindow::new()?;
    // Real backlight and raw touch watching only on the printer build.
    let backlight = if cfg!(feature = "device") { display::Backlight::detect() } else { None };
    let disp = display::Display::new(
        &ui,
        backlight,
        opts.settings.clone().or_else(|| {
            (opts.mock.is_none() && !opts.view_only && opts.local()).then(settings::default_path).flatten()
        }),
    );
    let calibration = disp.touch_calibration();
    bridge::init(&ui, Some(disp));
    ui.global::<Printer>().set_control_enabled(opts.control_enabled());

    let weak = ui.as_weak();
    let on_update: link::OnUpdate = Arc::new(move |u| {
        let weak = weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                bridge::apply(&ui, u);
            }
        });
    });
    match &opts.mock {
        Some(scenario) => mock::spawn(scenario.clone(), on_update.clone()),
        None => moonraker::spawn(opts.url.clone(), opts.control_enabled(), on_update.clone()),
    };
    let net = net::spawn(opts.net_mode(), on_update);
    bridge::wire(&ui, net);

    // On the printer q2screen reads the touchscreen itself (see touch.rs).
    if cfg!(feature = "device") {
        match touch::find_device() {
            Some(dev) => {
                let weak = ui.as_weak();
                touch::spawn(
                    &dev,
                    calibration,
                    Arc::new(move |ev| {
                        let weak = weak.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = weak.upgrade() {
                                bridge::touch(&ui, ev);
                            }
                        });
                    }),
                );
            }
            None => anyhow::bail!("no touchscreen under /dev/input/by-path"),
        }
    }

    ui.run()?;
    Ok(())
}
