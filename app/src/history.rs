//! 连接记录：每次点「连接并同步」都记一条，落盘到 `connections.json`。
//!
//! 顺手记住最后一次选中的设备，下次启动直接选中它，不用重新扫一遍再点。

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// 一条连接记录。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectionRecord {
    /// RFC3339 本地时间
    pub at: String,
    pub name: String,
    /// 蓝牙设备标识（btleplug 的 Peripheral id）
    pub id: String,
    /// 这次同步是否成功
    pub ok: bool,
    pub files: usize,
    pub messages: usize,
    /// 成功时为空，失败时是错误摘要
    #[serde(default)]
    pub detail: String,
}

impl ConnectionRecord {
    /// 界面用：`2026-12-27 05:12`。
    pub fn time_label(&self) -> String {
        chrono::DateTime::parse_from_rfc3339(&self.at)
            .map(|dt| dt.with_timezone(&chrono::Local).format("%m-%d %H:%M").to_string())
            .unwrap_or_else(|_| self.at.clone())
    }
}

/// 最后一次选中的设备（下次启动时恢复选中）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SelectedDevice {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct HistoryFile {
    #[serde(default)]
    last: Option<SelectedDevice>,
    #[serde(default)]
    records: Vec<ConnectionRecord>,
}

/// 记录条数上限：只留最近 50 条，文件不会无限长。
const MAX_RECORDS: usize = 50;

pub struct History {
    last: Option<SelectedDevice>,
    records: Vec<ConnectionRecord>,
    path: PathBuf,
}

impl History {
    pub fn load() -> Self {
        let path = crate::config::project_dir().join("connections.json");
        let parsed: Option<HistoryFile> = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok());
        match parsed {
            Some(file) => Self {
                last: file.last,
                records: file.records,
                path,
            },
            None => Self {
                last: None,
                records: Vec::new(),
                path,
            },
        }
    }

    pub fn records(&self) -> &[ConnectionRecord] {
        &self.records
    }

    pub fn last(&self) -> Option<&SelectedDevice> {
        self.last.as_ref()
    }

    pub fn path(&self) -> &PathBuf {
        &self.path
    }

    /// 记住选中的设备（不写盘，跟着下一条记录一起落）。
    pub fn select(&mut self, id: &str, name: &str) {
        self.last = Some(SelectedDevice {
            id: id.to_string(),
            name: name.to_string(),
        });
        let _ = self.save();
    }

    pub fn push(&mut self, record: ConnectionRecord) {
        self.records.insert(0, record);
        self.records.truncate(MAX_RECORDS);
        let _ = self.save();
    }

    pub fn clear(&mut self) {
        self.records.clear();
        let _ = self.save();
    }

    fn save(&self) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建目录失败: {e}"))?;
        }
        let file = HistoryFile {
            last: self.last.clone(),
            records: self.records.clone(),
        };
        let text = serde_json::to_string_pretty(&file).map_err(|e| e.to_string())?;
        std::fs::write(&self.path, text).map_err(|e| format!("写入 {} 失败: {e}", self.path.display()))
    }
}
