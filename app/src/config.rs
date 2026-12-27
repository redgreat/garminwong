//! 配置：MQTT 发布目标、BLE 直连参数、界面（主题 / 窗口）。
//!
//! 只有 BLE → MQTT 一条链路，所以配置里不再有 Garmin Express 缓存目录、
//! USB 挂载点、PostgreSQL 连接串这类东西。

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Config {
    pub mqtt: MqttConfig,
    pub source: SourceConfig,
    pub sync: SyncConfig,
    pub gui: GuiConfig,
    pub behavior: BehaviorConfig,
}

/// 界面主题。写入配置文件时是小写字符串（`dark` / `light`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    Dark,
    Light,
}

impl Theme {
    pub fn label(self) -> &'static str {
        match self {
            Theme::Dark => "深色",
            Theme::Light => "浅色",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MqttConfig {
    pub broker: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub client_id: String,
    pub topic_prefix: String,
    pub keepalive_secs: u16,
}

impl Default for MqttConfig {
    fn default() -> Self {
        Self {
            broker: String::new(),
            port: 1883,
            user: String::new(),
            password: String::new(),
            client_id: "garminwong".to_string(),
            topic_prefix: "garmin".to_string(),
            keepalive_secs: 60,
        }
    }
}

impl MqttConfig {
    pub fn ready(&self) -> bool {
        !self.broker.trim().is_empty()
    }

    pub fn port_or_default(&self) -> u16 {
        if self.port == 0 {
            1883
        } else {
            self.port
        }
    }

    pub fn client_id_or_default(&self) -> String {
        if self.client_id.trim().is_empty() {
            "garminwong".to_string()
        } else {
            self.client_id.clone()
        }
    }

    /// 界面里显示的一行摘要：`broker:port`，没填就提示未配置。
    pub fn summary(&self) -> String {
        if self.ready() {
            format!("{}:{}", self.broker.trim(), self.port_or_default())
        } else {
            "未配置 broker".to_string()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SourceConfig {
    /// 是否启用 BLE 直连（ML/MLR + GFDI）。数据源只有这一路。
    pub ble: bool,
    /// 设备名筛选（子串匹配，留空则自动挑选第一台佳明手表）
    pub ble_name: String,
    /// 设备标识筛选（btleplug 的 Peripheral id，留空不筛选）
    pub ble_mac: String,
    /// 同步完成后是否给已下载文件打 ARCHIVE 标志
    pub ble_archive: bool,
    /// 扫描时长（秒）
    pub ble_scan_secs: u64,
}

impl Default for SourceConfig {
    fn default() -> Self {
        Self {
            ble: true,
            ble_name: String::new(),
            ble_mac: String::new(),
            ble_archive: true,
            ble_scan_secs: 15,
        }
    }
}

/// 发布模式：`raw` 仅发 fit.* 原始字节；`normalized` 仅发归一化 JSON；`both` 两者都发。
pub const PUBLISH_RAW: &str = "raw";
pub const PUBLISH_NORMALIZED: &str = "normalized";
pub const PUBLISH_BOTH: &str = "both";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncConfig {
    pub chunk_bytes: usize,
    pub max_packet_bytes: usize,
    pub state_dir: String,
    pub publish_mode: String,
    /// 仅同步指定 FIT 类型（如 FIT_TYPE_4）；为空则使用默认集合
    pub fit_types: Vec<String>,
}

impl Default for SyncConfig {
    fn default() -> Self {
        Self {
            chunk_bytes: 5120,
            max_packet_bytes: 10240,
            state_dir: String::new(),
            publish_mode: PUBLISH_BOTH.to_string(),
            fit_types: Vec::new(),
        }
    }
}

impl SyncConfig {
    pub fn publish_mode(&self) -> &str {
        match self.publish_mode.to_ascii_lowercase().as_str() {
            PUBLISH_RAW => PUBLISH_RAW,
            PUBLISH_NORMALIZED => PUBLISH_NORMALIZED,
            _ => PUBLISH_BOTH,
        }
    }

    pub fn publish_mode_label(&self) -> &'static str {
        match self.publish_mode() {
            PUBLISH_RAW => "仅原始 FIT",
            PUBLISH_NORMALIZED => "仅归一化 JSON",
            _ => "两者都发",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GuiConfig {
    pub width: f32,
    pub height: f32,
    pub close_to_tray: bool,
    /// 界面主题（深色 / 浅色）
    pub theme: Theme,
}

impl Default for GuiConfig {
    fn default() -> Self {
        Self {
            // 跟 racewong 的默认窗口对齐（980×784）：
            // 主卡（圆钮）+ 运行结果要能一屏放得下，不然结果总被顶到屏幕外。
            width: 980.0,
            height: 784.0,
            close_to_tray: true,
            theme: Theme::Dark,
        }
    }
}

/// 启动与计划：开机自启、定时同步、启动后自动同步、自动检查更新、日志上限。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BehaviorConfig {
    /// 开机启动（保存时真正写入系统的自启项）
    pub autostart: bool,
    /// 定时同步开关
    pub schedule_enabled: bool,
    /// 定时同步间隔（分钟）
    pub schedule_mins: u32,
    /// 启动后立刻同步一次
    pub sync_on_start: bool,
    /// 启动时静默检查一次更新
    pub auto_check_update: bool,
    /// 日志抽屉最多保留多少行
    pub log_lines: usize,
}

impl Default for BehaviorConfig {
    fn default() -> Self {
        Self {
            autostart: false,
            schedule_enabled: false,
            schedule_mins: 30,
            sync_on_start: false,
            auto_check_update: true,
            log_lines: 400,
        }
    }
}

impl BehaviorConfig {
    pub fn schedule_mins(&self) -> u32 {
        self.schedule_mins.clamp(5, 24 * 60)
    }

    pub fn log_lines(&self) -> usize {
        self.log_lines.clamp(50, 5000)
    }
}

impl SyncConfig {
    pub fn chunk_bytes_or_default(&self) -> usize {
        self.chunk_bytes.clamp(512, 6000)
    }

    pub fn max_packet_bytes_or_default(&self) -> usize {
        if self.max_packet_bytes < 2048 {
            10240
        } else {
            self.max_packet_bytes
        }
    }

    pub fn state_dir_path(&self) -> PathBuf {
        if !self.state_dir.trim().is_empty() {
            return PathBuf::from(&self.state_dir);
        }
        project_dir().join("state")
    }
}

/// 配置/状态默认目录：
/// - macOS: ~/Library/Application Support/GarminWong
/// - Windows: %APPDATA%/GarminWong
/// - Linux: ~/.config/GarminWong
pub fn project_dir() -> PathBuf {
    if let Some(dirs) = directories::ProjectDirs::from("", "", "GarminWong") {
        return dirs.config_dir().to_path_buf();
    }
    PathBuf::from(".")
}

pub fn default_config_path() -> PathBuf {
    project_dir().join("config.json")
}

impl Config {
    /// 读取配置；文件不存在时返回默认配置（首次运行不需要手工建文件）。
    pub fn load(path: &PathBuf) -> Result<Self, String> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("读取配置失败 {}: {e}", path.display()))?;
        serde_json::from_str(&text).map_err(|e| format!("解析配置失败 {}: {e}", path.display()))
    }

    pub fn save_example(&self, path: &PathBuf) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建目录失败: {e}"))?;
        }
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(path, text).map_err(|e| format!("写入配置失败: {e}"))
    }
}
