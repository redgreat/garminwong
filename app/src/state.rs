use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// 已同步文件的本地索引：以内容 sha256 为 key，天然幂等。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SyncState {
    pub synced: BTreeSet<String>,
}

impl SyncState {
    pub fn path(state_dir: &Path) -> PathBuf {
        state_dir.join("state.json")
    }

    pub fn load(state_dir: &Path) -> Self {
        let path = Self::path(state_dir);
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        serde_json::from_str(&text).unwrap_or_default()
    }

    pub fn save(&self, state_dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(state_dir).map_err(|e| format!("创建状态目录失败: {e}"))?;
        let path = Self::path(state_dir);
        let tmp = path.with_extension("json.tmp");
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(&tmp, text).map_err(|e| format!("写状态文件失败: {e}"))?;
        std::fs::rename(&tmp, &path).map_err(|e| format!("替换状态文件失败: {e}"))
    }

    pub fn contains(&self, file_key: &str) -> bool {
        self.synced.contains(file_key)
    }

    pub fn mark(&mut self, file_key: &str) {
        self.synced.insert(file_key.to_string());
    }
}
