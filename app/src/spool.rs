use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpoolMessage {
    pub topic: String,
    pub payload: String,
}

/// 发布失败消息的磁盘缓存：按写入顺序重放，成功一条删一条。
pub struct Spool {
    dir: PathBuf,
}

impl Spool {
    pub fn new(state_dir: &Path) -> Self {
        Self {
            dir: state_dir.join("spool"),
        }
    }

    pub fn push(&self, topic: &str, payload: &[u8]) -> Result<(), String> {
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("创建 spool 目录失败: {e}"))?;
        let name = format!(
            "{}-{}.json",
            chrono::Utc::now().timestamp_millis(),
            uuid::Uuid::new_v4().simple()
        );
        let msg = SpoolMessage {
            topic: topic.to_string(),
            payload: base64_encode(payload),
        };
        let text = serde_json::to_string(&msg).map_err(|e| e.to_string())?;
        std::fs::write(self.dir.join(name), text).map_err(|e| format!("写 spool 失败: {e}"))
    }

    pub fn pending(&self) -> Vec<(PathBuf, SpoolMessage)> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
            .collect();
        files.sort();
        let mut out = Vec::new();
        for path in files {
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            if let Ok(msg) = serde_json::from_str::<SpoolMessage>(&text) {
                out.push((path, msg));
            }
        }
        out
    }

    pub fn remove(&self, path: &Path) {
        let _ = std::fs::remove_file(path);
    }
}

fn base64_encode(data: &[u8]) -> String {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    STANDARD.encode(data)
}
