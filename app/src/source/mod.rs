pub mod ble;
pub mod express_cache;
pub mod mass_storage;

use crate::model::FitFile;
use std::path::Path;
use std::time::SystemTime;

/// 递归收集目录下的 FIT 文件（限制深度，避免误扫整个磁盘）。
pub fn collect_fit_files(root: &Path, max_depth: usize) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    collect_inner(root, max_depth, &mut out);
    out.sort();
    out
}

fn collect_inner(dir: &Path, depth: usize, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            if depth > 0 {
                collect_inner(&path, depth - 1, out);
            }
        } else if ft.is_file() {
            let is_fit = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("fit"))
                .unwrap_or(false);
            if is_fit {
                out.push(path);
            }
        }
    }
}

pub fn modified_rfc3339(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    let modified: SystemTime = meta.modified().ok()?;
    let dt: chrono::DateTime<chrono::Local> = modified.into();
    Some(dt.to_rfc3339())
}

pub fn make_fit_file(
    device: crate::model::DeviceInfo,
    path: std::path::PathBuf,
    fit_type: String,
    data_type: String,
) -> FitFile {
    let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_string();
    let modified = modified_rfc3339(&path);
    FitFile {
        device,
        path,
        file_name,
        fit_type,
        data_type,
        size,
        modified,
    }
}
