//! USB 大容量存储源：扫描挂载卷上的 `GARMIN/GarminDevice.xml`，按设备声明读取 FIT 目录。

use super::{collect_fit_files, make_fit_file};
use crate::garmin_xml;
use crate::model::{fit_type_data_type, DeviceInfo, FitFile};
use std::path::{Path, PathBuf};

fn volume_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(extra) = std::env::var("GARMINWONG_USB_ROOTS") {
        for part in extra.split(':') {
            if !part.trim().is_empty() {
                roots.push(PathBuf::from(part));
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(entries) = std::fs::read_dir("/Volumes") {
            for e in entries.flatten() {
                if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    roots.push(e.path());
                }
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        for base in ["/media", "/run/media", "/mnt"] {
            collect_mounts(Path::new(base), 2, &mut roots);
        }
    }
    roots
}

#[cfg(target_os = "linux")]
fn collect_mounts(dir: &Path, depth: usize, roots: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            if depth == 0 {
                roots.push(e.path());
            } else {
                collect_mounts(&e.path(), depth - 1, roots);
            }
        }
    }
}

/// 在卷根目录下找 `GARMIN`/`Garmin` 目录（大小写不敏感），返回 GarminDevice.xml 路径。
fn device_xml_in_volume(volume: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(volume).ok()?;
    for e in entries.flatten() {
        if e.file_type().map(|t| t.is_dir()).unwrap_or(false)
            && e.file_name().to_string_lossy().eq_ignore_ascii_case("garmin")
        {
            let xml = e.path().join("GarminDevice.xml");
            if xml.exists() {
                return Some(xml);
            }
        }
    }
    None
}

fn discover_volume(volume: &Path, out: &mut Vec<FitFile>) {
    let Some(xml_path) = device_xml_in_volume(volume) else {
        return;
    };
    let Ok(xml) = std::fs::read_to_string(&xml_path) else {
        return;
    };
    let Ok(dev) = garmin_xml::parse(&xml) else {
        return;
    };
    let device = DeviceInfo {
        serial: dev.id.clone(),
        model: dev.model.clone(),
        firmware: dev.firmware.clone(),
        source: "usb".to_string(),
    };
    for (fit_type, rel_path) in garmin_xml::fit_paths(&dev) {
        let dir = volume.join(&rel_path);
        if !dir.exists() {
            continue;
        }
        let data_type = fit_type_data_type(&fit_type);
        for path in collect_fit_files(&dir, 2) {
            out.push(make_fit_file(
                device.clone(),
                path,
                fit_type.clone(),
                data_type.clone(),
            ));
        }
    }
}

pub fn discover() -> Vec<FitFile> {
    let mut out = Vec::new();
    for root in volume_roots() {
        discover_volume(&root, &mut out);
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out.dedup_by(|a, b| a.path == b.path);
    out
}
