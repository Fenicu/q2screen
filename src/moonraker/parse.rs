//! Moonraker response decoders.
use super::*;

/// `server.history.list` (newest job first) → when each file was last printed, the newest
/// finished job, and that job's file metadata (it lists the thumbnails).
pub(super) fn parse_history(result: &Value) -> (History, Option<Value>) {
    let mut history = History::default();
    let mut last_meta = None;
    let jobs = result.get("jobs").and_then(Value::as_array).into_iter().flatten();
    for (rank, job) in jobs.enumerate() {
        let Some(file) = job.get("filename").and_then(Value::as_str) else { continue };
        let num = |k: &str| job.get(k).and_then(Value::as_f64).unwrap_or(0.0);
        history.printed.entry(file.to_string()).or_insert(Printed { rank, start: num("start_time") });
        let status = job.get("status").and_then(Value::as_str).unwrap_or("");
        let meta = job.get("metadata");
        let meta_num = |k: &str| meta.and_then(|m| m.get(k)).and_then(Value::as_f64).filter(|v| *v > 0.0);
        let fraction = meta_num("filament_total").map(|total| (num("filament_used") / total).clamp(0.0, 1.0));
        let grams = meta_num("filament_weight_total").zip(fraction).map(|(w, f)| w * f);
        history.jobs.push(JobStat {
            path: file.to_string(),
            status: status.to_string(),
            start: num("start_time"),
            print_duration: num("print_duration"),
            filament_mm: num("filament_used"),
            grams,
            fraction,
        });
        if history.last.is_none() && status != "in_progress" {
            history.last = Some(LastJob {
                path: file.to_string(),
                status: status.to_string(),
                end_time: num("end_time"),
                print_duration: num("print_duration"),
                filament_mm: num("filament_used"),
                exists: job.get("exists").and_then(Value::as_bool).unwrap_or(false),
            });
            last_meta = job.get("metadata").cloned();
        }
    }
    (history, last_meta)
}

/// `printer.objects.query` of configfile and bed_mesh → what the printer is calibrated with.
pub(super) fn parse_calibration(result: &Value) -> CalInfo {
    let status = result.get("status");
    let cf = status.and_then(|s| s.get("configfile"));
    let settings = cf.and_then(|c| c.get("settings"));
    let opt = |sec: &str, key: &str| settings.and_then(|s| s.get(sec)).and_then(|s| s.get(key));
    let num = |sec: &str, key: &str| opt(sec, key).and_then(Value::as_f64);
    let pid = |sec: &str| {
        (opt(sec, "control").and_then(Value::as_str) == Some("pid"))
            .then(|| Some([num(sec, "pid_kp")?, num(sec, "pid_ki")?, num(sec, "pid_kd")?]))
            .flatten()
    };
    let shaper = |axis: &str| {
        let t = opt("input_shaper", &format!("shaper_type_{axis}"))
            .or_else(|| opt("input_shaper", "shaper_type"))
            .and_then(Value::as_str)?;
        Some((t.to_string(), num("input_shaper", &format!("shaper_freq_{axis}"))?))
    };
    let bm = status.and_then(|s| s.get("bed_mesh"));
    let profiles = bm.and_then(|b| b.get("profiles")).and_then(Value::as_object);
    let active = bm.and_then(|b| b.get("profile_name")).and_then(Value::as_str).unwrap_or("");
    // QIDI's G29 calibrates the whole bed into "kamp"; "default" is the last print's adaptive mesh
    let name = ["kamp", active, "default"]
        .into_iter()
        .find(|n| !n.is_empty() && profiles.is_some_and(|p| p.contains_key(*n)))
        .map(str::to_string)
        .or_else(|| profiles.and_then(|p| p.keys().next().cloned()))
        .unwrap_or_default();
    let mesh = profiles
        .and_then(|p| p.get(&name))
        .and_then(|p| p.get("points"))
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|r| r.as_array().map(|r| r.iter().filter_map(Value::as_f64).collect::<Vec<_>>()))
                .filter(|r| !r.is_empty())
                .collect()
        })
        .unwrap_or_default();
    CalInfo {
        corners: settings.and_then(crate::level::Layout::from_settings),
        qidi_sync: opt("gcode_macro m4031", "gcode")
            .and_then(Value::as_str)
            .is_some_and(|body| body.lines().any(|line| line.split_whitespace().next() == Some("REVERSE_HOMING")))
            && num("stepper_z", "position_endstop_reverse").is_some_and(|z| z > 30.),
        qidi_auto: opt("gcode_macro m4029", "gcode")
            .and_then(Value::as_str)
            .is_some_and(|s| ["Z_TILT_ADJUST", "BED_MESH_CALIBRATE", "SAVE_CONFIG"].iter().all(|key| s.contains(key))),
        pid_nozzle: pid("extruder"),
        pid_bed: pid("heater_bed"),
        shaper_x: shaper("x"),
        shaper_y: shaper("y"),
        mesh_name: name,
        mesh,
        // Every print leaves its adaptive mesh unsaved; only PID and shaper results count here
        save_pending: cf.and_then(|c| c.get("save_config_pending_items")).and_then(Value::as_object).is_some_and(
            |items| items.keys().any(|k| ["extruder", "heater_bed", "input_shaper"].contains(&k.as_str())),
        ),
    }
}

pub(super) fn parse_totals(result: &Value) -> Totals {
    let t = result.get("job_totals");
    let num = |k: &str| t.and_then(|t| t.get(k)).and_then(Value::as_f64).unwrap_or(0.0);
    Totals {
        jobs: num("total_jobs") as u64,
        print_time: num("total_print_time"),
        filament_mm: num("total_filament_used"),
        longest_print: num("longest_print"),
    }
}

pub(super) fn parse_files(result: &Value) -> Vec<FileEntry> {
    let mut files: Vec<FileEntry> = result
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| {
            let path = f.get("path")?.as_str()?.to_string();
            let lower = path.to_lowercase();
            if !lower.ends_with(".gcode") || path.split('/').any(|seg| seg.starts_with('.')) {
                return None;
            }
            Some(FileEntry {
                path,
                modified: f.get("modified").and_then(Value::as_f64).unwrap_or(0.0),
                size: f.get("size").and_then(Value::as_u64).unwrap_or(0),
            })
        })
        .collect();
    files.sort_by(|a, b| b.modified.total_cmp(&a.modified));
    files
}

pub(super) fn parse_meta(path: &str, m: &Value) -> FileMeta {
    let num = |k: &str| m.get(k).and_then(Value::as_f64);
    FileMeta {
        path: path.to_string(),
        estimated_time: num("estimated_time"),
        filament_g: num("filament_weight_total"),
        layer_height: num("layer_height"),
        filament_type: m.get("filament_type").and_then(Value::as_str).map(str::to_string),
        thumb: None,
    }
}

/// Moonraker sends only changed fields; merge them per object.
pub(super) fn merge(status: &mut Map<String, Value>, diff: &Map<String, Value>) {
    for (name, fields) in diff {
        match (status.get_mut(name), fields.as_object()) {
            (Some(Value::Object(cur)), Some(new)) => {
                for (k, v) in new {
                    cur.insert(k.clone(), v.clone());
                }
            }
            _ => {
                status.insert(name.clone(), fields.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_keeps_job_order_and_skips_the_running_job() {
        let result = json!({"jobs": [
            {"filename": "now.gcode", "status": "in_progress", "start_time": 5.0},
            {"filename": "a.gcode", "status": "completed", "start_time": 1.0, "end_time": 2.0,
             "print_duration": 60.0, "filament_used": 1500.0, "exists": true,
             "metadata": {"thumbnails": [{"width": 32, "relative_path": ".thumbs/a-32x32.png"}]}},
            {"filename": "b.gcode", "status": "cancelled", "start_time": 9.0},
            {"filename": "a.gcode", "status": "completed", "start_time": 0.5},
        ]});
        let (h, meta) = parse_history(&result);
        let last = h.last.unwrap();
        assert_eq!((last.path.as_str(), last.status.as_str(), last.exists), ("a.gcode", "completed", true));
        assert!(meta.unwrap().get("thumbnails").is_some());
        assert_eq!(h.printed["now.gcode"].rank, 0);
        assert_eq!(h.printed["a.gcode"], Printed { rank: 1, start: 1.0 });
        assert_eq!(h.printed["b.gcode"].rank, 2);
        assert_eq!(h.jobs.len(), 4);
    }

    #[test]
    fn calibration_from_config_and_mesh() {
        let result = json!({"status": {
            "configfile": {"save_config_pending_items": {"bed_mesh default": {}, "input_shaper": {}}, "settings": {
                "extruder": {"control": "pid", "pid_kp": 33.555, "pid_ki": 4.76, "pid_kd": 59.141},
                "heater_bed": {"control": "pid", "pid_kp": 71.2, "pid_ki": 1.2, "pid_kd": 1041.7},
                "input_shaper": {"shaper_type_x": "2hump_ei", "shaper_freq_x": 80.0,
                                 "shaper_type_y": "mzv", "shaper_freq_y": 52.5}}},
            "bed_mesh": {"profile_name": "default", "profiles": {
                "default": {"points": [[0.0, 0.1], [0.2, 0.3]]},
                "kamp": {"points": [[-0.1, 0.0], [0.1, 0.2]]}}}}});
        let c = parse_calibration(&result);
        assert_eq!(c.pid_nozzle, Some([33.555, 4.76, 59.141]));
        assert_eq!(c.shaper_y, Some(("mzv".to_string(), 52.5)));
        assert_eq!(c.mesh_name, "kamp");
        assert_eq!(c.mesh, vec![vec![-0.1, 0.0], vec![0.1, 0.2]]);
        assert!(c.save_pending);
    }
}
