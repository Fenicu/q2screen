//! Moonraker host metrics, from machine.proc_stats and notify_proc_stat_update.
use crate::{Hardware, MainWindow};
use serde_json::Value;
use slint::ComponentHandle;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sample {
    cpu: Option<f32>,
    cores: [Option<f32>; 4],
    temp: Option<f64>,
    ram: Option<(u64, u64)>,
}

impl Sample {
    pub fn parse(v: &Value) -> Self {
        let cpu = |key: &str| {
            v.get("system_cpu_usage")?.get(key)?.as_f64().filter(|n| (0.0..=100.0).contains(n)).map(|n| n as f32)
        };
        let ram = v.get("system_memory").and_then(|m| {
            let total = m.get("total")?.as_u64()?;
            let used =
                m.get("used").and_then(Value::as_u64).or_else(|| total.checked_sub(m.get("available")?.as_u64()?))?;
            (total > 0 && used <= total).then_some((used, total))
        });
        Self {
            cpu: cpu("cpu"),
            cores: ["cpu0", "cpu1", "cpu2", "cpu3"].map(cpu),
            temp: v.get("cpu_temp").and_then(Value::as_f64),
            ram,
        }
    }

    pub fn demo() -> Self {
        Self {
            cpu: Some(31.5),
            cores: [Some(58.0), Some(24.0), Some(13.0), Some(31.0)],
            temp: Some(54.2),
            ram: Some((158720, 498752)),
        }
    }

    pub fn apply(&self, ui: &MainWindow) {
        let h = ui.global::<Hardware>();
        h.set_cpu(self.cpu.unwrap_or(-1.0));
        h.set_cores(self.cores.map(|c| c.unwrap_or(-1.0)).into());
        h.set_temperature(self.temp.map(|n| format!("{n:.1} °C")).unwrap_or_else(|| "—".into()).into());
        h.set_memory(
            self.ram
                .map(|(used, total)| format!("{} из {} МиБ", used / 1024, total / 1024))
                .unwrap_or_else(|| "—".into())
                .into(),
        );
        h.set_usage(self.ram.map_or(-1.0, |(used, total)| 100.0 * used as f32 / total as f32));
        h.set_revision(h.get_revision().wrapping_add(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn missing_metrics_are_distinct_from_zero() {
        let s = Sample::parse(&json!({"system_cpu_usage":{"cpu":0,"cpu0":101,"cpu1":22.4},
            "system_memory":{"total":4096,"available":1024},"cpu_temp":null}));
        assert_eq!(s.cpu, Some(0.0));
        assert_eq!(s.cores, [None, Some(22.4), None, None]);
        assert_eq!(s.ram, Some((3072, 4096)));
        assert_eq!(s.temp, None);
        assert_eq!(Sample::parse(&json!({"system_memory":{"total":0,"used":0}})), Sample::default());
    }
}
