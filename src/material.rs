//! Filament types offered on the filament page and in the filament change.

/// Nozzle temperatures for loading and purging. PA at 270 °C as the PA prints on this printer
/// (QIDI's UltraPA profile says 280), PA-CF at 300 °C from QIDI's PAHT-CF Q2 profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Material {
    Pla,
    Tpu,
    Petg,
    #[default]
    Abs,
    Pa,
    PaCf,
}

impl Material {
    /// In the order the screen shows them (by temperature).
    pub const ALL: [Material; 6] =
        [Material::Pla, Material::Tpu, Material::Petg, Material::Abs, Material::Pa, Material::PaCf];

    /// Key in settings.json.
    pub fn key(self) -> &'static str {
        match self {
            Material::Pla => "pla",
            Material::Tpu => "tpu",
            Material::Petg => "petg",
            Material::Abs => "abs",
            Material::Pa => "pa",
            Material::PaCf => "pa-cf",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Material::Pla => "PLA",
            Material::Tpu => "TPU",
            Material::Petg => "PETG",
            Material::Abs => "ABS/ASA",
            Material::Pa => "PA",
            Material::PaCf => "PA-CF",
        }
    }

    /// Nozzle °C.
    pub fn nozzle(self) -> i32 {
        match self {
            Material::Pla => 220,
            Material::Tpu => 230,
            Material::Petg => 240,
            Material::Abs => 260,
            Material::Pa => 270,
            Material::PaCf => 300,
        }
    }

    /// Drying in the chamber: °C and hours. The Q2's chamber heater stops at 65 °C, so the
    /// hot-drying materials (PA, PA-CF) get more time instead of more heat.
    pub fn drying(self) -> (i32, i32) {
        match self {
            Material::Pla => (45, 6),
            Material::Tpu => (50, 6),
            Material::Petg => (60, 6),
            Material::Abs => (65, 4),
            Material::Pa => (65, 10),
            Material::PaCf => (65, 10),
        }
    }

    pub fn parse(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.key() == key)
    }

    /// Position in [`Material::ALL`] (what the UI passes around).
    pub fn index(self) -> i32 {
        Self::ALL.iter().position(|m| *m == self).unwrap_or(0) as i32
    }

    pub fn from_index(i: i32) -> Option<Self> {
        usize::try_from(i).ok().and_then(|i| Self::ALL.get(i).copied())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_and_indexes_round_trip() {
        for m in Material::ALL {
            assert_eq!(Material::parse(m.key()), Some(m));
            assert_eq!(Material::from_index(m.index()), Some(m));
        }
        assert_eq!(Material::from_index(-1), None);
        assert_eq!(Material::from_index(6), None);
    }
}
