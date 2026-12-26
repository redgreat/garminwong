use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeviceInfo {
    pub serial: String,
    pub model: String,
    pub firmware: String,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FitFile {
    pub device: DeviceInfo,
    pub path: PathBuf,
    pub file_name: String,
    pub fit_type: String,
    pub data_type: String,
    pub size: u64,
    pub modified: Option<String>,
}

/// FIT_TYPE_x 对应的归一化数据类型名（对应 Garmin 表/消费端约定）。
pub fn fit_type_data_type(fit_type: &str) -> String {
    let num = fit_type
        .strip_prefix("FIT_TYPE_")
        .and_then(|s| s.parse::<u32>().ok());
    match num {
        Some(4) => "activity".to_string(),
        Some(9) => "weight".to_string(),
        Some(32) => "monitoring".to_string(),
        Some(49) => "sleep".to_string(),
        Some(68) => "hrv".to_string(),
        Some(73) => "skin_temp".to_string(),
        Some(41) => "changelog".to_string(),
        Some(2) => "settings".to_string(),
        Some(3) => "sports".to_string(),
        Some(6) => "course".to_string(),
        Some(8) => "location".to_string(),
        _ => "fit".to_string(),
    }
}

#[allow(dead_code)]
pub fn data_type_from_fit_number(num: u8) -> &'static str {
    match num {
        4 => "activity",
        9 => "weight",
        32 => "monitoring",
        49 => "sleep",
        68 => "hrv",
        73 => "skin_temp",
        41 => "changelog",
        2 => "settings",
        3 => "sports",
        6 => "course",
        8 => "location",
        _ => "fit",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_fit_types() {
        assert_eq!(fit_type_data_type("FIT_TYPE_4"), "activity");
        assert_eq!(fit_type_data_type("FIT_TYPE_49"), "sleep");
        assert_eq!(fit_type_data_type("FIT_TYPE_999"), "fit");
        assert_eq!(fit_type_data_type("FITBinary"), "fit");
    }
}
