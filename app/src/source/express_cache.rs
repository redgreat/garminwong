//! Garmin Express 本地缓存源。
//!
//! 目录形如：`<base>/<型号>-<序列号>/Upload/FIT_TYPE_4/*.fit`。
//! 不依赖设备在场，适合做 MVP 与历史补发。

use super::{collect_fit_files, make_fit_file};
use crate::garmin_xml;
use crate::model::{fit_type_data_type, DeviceInfo, FitFile};
use std::path::{Path, PathBuf};

pub fn default_base_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(base) = directories::BaseDirs::new() {
        let home = base.home_dir();
        dirs.push(home.join("Library/Application Support/Garmin/GarminConnect"));
        dirs.push(base.data_dir().join("Garmin/GarminConnect"));
        dirs.push(base.config_dir().join("Garmin/GarminConnect"));
    }
    dirs
}

fn express_data_dir() -> Option<PathBuf> {
    let base = directories::BaseDirs::new()?;
    let candidates = [
        base.data_dir().join("Garmin/Express"),
        base.home_dir()
            .join("Library/Application Support/Garmin/Express"),
    ];
    candidates.into_iter().find(|p| p.exists())
}

fn firmware_for(serial: &str) -> String {
    let Some(express) = express_data_dir() else {
        return String::new();
    };
    let xml_path = express
        .join("RegisteredDevices")
        .join(serial)
        .join("GarminDevice.xml");
    let Ok(xml) = std::fs::read_to_string(xml_path) else {
        return String::new();
    };
    garmin_xml::parse(&xml)
        .map(|d| d.firmware)
        .unwrap_or_default()
}

/// `Forerunner 910XT-3883393071` → ("Forerunner 910XT", "3883393071")
fn split_device_dir(name: &str) -> (String, String) {
    match name.rsplit_once('-') {
        Some((model, serial)) if serial.chars().all(|c| c.is_ascii_digit()) && !serial.is_empty() => {
            (model.to_string(), serial.to_string())
        }
        _ => (name.to_string(), name.to_string()),
    }
}

pub fn discover(base_override: Option<&Path>) -> Vec<FitFile> {
    let bases: Vec<PathBuf> = match base_override {
        Some(p) if !p.as_os_str().is_empty() => vec![p.to_path_buf()],
        _ => default_base_dirs(),
    };
    let mut files = Vec::new();
    for base in bases {
        if !base.exists() {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&base) else {
            continue;
        };
        for entry in entries.flatten() {
            if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            let dir_name = entry.file_name().to_string_lossy().to_string();
            let (model, serial) = split_device_dir(&dir_name);
            let upload = entry.path().join("Upload");
            if !upload.exists() {
                continue;
            }
            let Ok(type_dirs) = std::fs::read_dir(&upload) else {
                continue;
            };
            let device = DeviceInfo {
                serial: serial.clone(),
                model: model.clone(),
                firmware: firmware_for(&serial),
                source: "express_cache".to_string(),
            };
            for type_dir in type_dirs.flatten() {
                if !type_dir.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    continue;
                }
                let fit_type = type_dir.file_name().to_string_lossy().to_string();
                if !fit_type.starts_with("FIT_TYPE_") {
                    continue;
                }
                let data_type = fit_type_data_type(&fit_type);
                for path in collect_fit_files(&type_dir.path(), 2) {
                    files.push(make_fit_file(
                        device.clone(),
                        path,
                        fit_type.clone(),
                        data_type.clone(),
                    ));
                }
            }
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files.dedup_by(|a, b| a.path == b.path);
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_model_and_serial() {
        assert_eq!(
            split_device_dir("Forerunner 910XT-3883393071"),
            ("Forerunner 910XT".to_string(), "3883393071".to_string())
        );
        assert_eq!(
            split_device_dir("no-dash"),
            ("no-dash".to_string(), "no-dash".to_string())
        );
    }
}
