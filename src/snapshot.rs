//! `--snapshot out.png`: render one frame with the software renderer (as on the printer)
//! and save it, without any display. Works with live Moonraker data or `--mock`.

use anyhow::Context;
use std::rc::Rc;

use anyhow::anyhow;
use slint::ComponentHandle;
use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};

use crate::link::Update;
use crate::net::NetInfo;
use crate::{Options, Printer, Screen, bridge, mock};

const W: u32 = 480;
const H: u32 = 272;

struct SnapshotPlatform {
    window: Rc<MinimalSoftwareWindow>,
}

impl Platform for SnapshotPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
}

pub fn run(opts: &Options, path: &str) -> anyhow::Result<()> {
    let select = opts.select.as_deref();
    let updates = match &opts.mock {
        Some(scenario) => mock::initial(scenario, select),
        None => {
            let mut v = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(crate::moonraker::fetch_once(&opts.url, select))
                .unwrap_or_else(|e| {
                    log::warn!("snapshot without printer data: {e:#}");
                    vec![]
                });
            v.push(Update::Net(NetInfo {
                available: false,
                reason: opts.net_unavailable_text(),
                ..Default::default()
            }));
            v
        }
    };

    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(SnapshotPlatform { window: window.clone() }))
        .map_err(|e| anyhow!("set_platform: {e:?}"))?;

    let ui = crate::MainWindow::new()?;
    bridge::init(&ui, None);
    ui.global::<Printer>().set_control_enabled(opts.control_enabled());
    if let Some(s) = select {
        bridge::select(&ui, s);
        ui.set_files_detail(true);
    }
    for u in updates {
        bridge::apply(&ui, u);
    }
    if let Some(s) = &opts.settings {
        let settings = crate::settings::load(s);
        bridge::set_sort(&ui, settings.files_sort);
        crate::change::init(&ui, settings.loaded);
    }
    if let Some(step) = &opts.change {
        crate::change::preview(&ui, step);
    }
    if let Some(t) = &opts.toast {
        bridge::apply(&ui, Update::Toast(t.clone()));
    }
    ui.set_page(
        *[
            crate::Page::Status,
            crate::Page::Files,
            crate::Page::Filament,
            crate::Page::Motion,
            crate::Page::Fans,
            crate::Page::Network,
            crate::Page::System,
            crate::Page::Objects,
            crate::Page::Tune,
            crate::Page::Drying,
            crate::Page::Calibration,
            crate::Page::Stats,
            crate::Page::Hardware,
            crate::Page::Leveling,
        ]
        .get(opts.page as usize)
        .context("page must be 0..13")?,
    );
    // Put the lock in place first, then simulate opening a dialog on the locked screen.
    if opts.lock {
        crate::lock::init(&ui, Some([1, 2, 3, 4]));
        ui.global::<crate::Lock>().set_entered(2);
    }
    if let Some(c) = &opts.confirm {
        let (kind, arg) = c.split_once(':').unwrap_or((c, ""));
        ui.set_confirm_arg(arg.into());
        let label = if kind == "reprint" {
            arg.rsplit('/').next().unwrap_or(arg).trim_end_matches(".gcode").to_string()
        } else {
            crate::state::object_title(arg)
        };
        ui.set_confirm_label(label.into());
        ui.set_confirm(kind.into());
    }
    if let Some(ssid) = &opts.wifi {
        bridge::kb_type(&ui, "secret12");
        ui.set_wifi_ssid(ssid.into());
    }
    if let Some(h) = &opts.temp {
        let p = ui.global::<Printer>();
        let target = match h.as_str() {
            "nozzle" => p.get_nozzle_target(),
            "bed" => p.get_bed_target(),
            _ => p.get_chamber_target(),
        };
        ui.set_temp_value(target.round() as i32);
        ui.set_temp_heater(h.into());
    }
    ui.global::<Screen>().set_sleeping(opts.sleep);
    ui.set_preview(opts.preview);
    if opts.dry {
        crate::dryer::demo(&ui);
        // The demo printer doesn't heat: show the chamber and bed on their way to 65°
        let mut st = mock::state(opts.mock.as_deref().unwrap_or("idle"));
        st.chamber = (58.0, 65.0);
        st.bed = (64.0, 65.0);
        bridge::apply(&ui, Update::State(st));
    }

    match opts.demo.as_deref() {
        Some("corners") => crate::level::display(&ui, [0.02, 0.07, -0.01, -0.04]),
        Some("nozzle") => crate::nozzle::demo(&ui),
        Some("busy") => crate::task::start_busy(&ui, "Парковка по всем осям"),
        Some("prep") => {
            let mut st = mock::state("printing");
            st.layer = 0;
            st.progress = 0.0;
            st.print_duration = 0.0;
            st.bed = (72.0, 90.0);
            bridge::apply(&ui, Update::State(st));
        }
        Some(d) if d.starts_with("cal-") => crate::calib::demo(&ui, &d[4..]),
        Some(d) if d.starts_with("runout-") => crate::runout::demo(&ui, &d[7..]),
        _ => {}
    }

    window.set_size(slint::PhysicalSize::new(W, H));
    ui.show()?;
    let mut buf = vec![PremultipliedRgbaColor::default(); (W * H) as usize];
    window.draw_if_needed(|renderer| {
        renderer.render(&mut buf, W as usize);
    });

    let file = std::io::BufWriter::new(std::fs::File::create(path)?);
    let mut enc = png::Encoder::new(file, W, H);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header()?;
    let bytes: Vec<u8> = buf.iter().flat_map(|p| [p.red, p.green, p.blue, p.alpha]).collect();
    writer.write_image_data(&bytes)?;
    log::info!("saved {path}");
    Ok(())
}
