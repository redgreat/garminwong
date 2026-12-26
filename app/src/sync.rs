use crate::config::{Config, PUBLISH_NORMALIZED, PUBLISH_RAW};
use crate::model::{fit_type_data_type, DeviceInfo, FitFile};
use crate::mqtt::MqttSink;
use crate::publish::{
    data_topic, plan_fit_messages, plan_normalized_messages, status_topic,
};
use crate::source::{ble, express_cache, mass_storage};
use crate::spool::Spool;
use crate::state::SyncState;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

#[derive(Debug, Default)]
pub struct SyncReport {
    pub devices: usize,
    pub files_found: usize,
    pub files_published: usize,
    pub files_skipped: usize,
    pub messages_published: usize,
    pub errors: Vec<String>,
}

pub fn discover_files(cfg: &Config) -> Vec<FitFile> {
    let mut files = Vec::new();
    if cfg.source.usb {
        files.extend(mass_storage::discover());
    }
    if cfg.source.express_cache {
        let override_dir = if cfg.source.express_cache_dir.trim().is_empty() {
            None
        } else {
            Some(std::path::Path::new(&cfg.source.express_cache_dir))
        };
        files.extend(express_cache::discover(override_dir));
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files.dedup_by(|a, b| a.path == b.path);
    files
}

/// 发布设备在线/离线状态（retained）。
async fn publish_status(sink: &MqttSink, cfg: &Config, device: &DeviceInfo, status: &str) -> Result<(), String> {
    let payload = json!({
        "schema": crate::publish::SCHEMA,
        "device": {
            "serial": device.serial,
            "model": device.model,
            "firmware": device.firmware,
            "source": device.source,
        },
        "status": status,
        "time": chrono::Local::now().to_rfc3339(),
    });
    let bytes = serde_json::to_vec(&payload).map_err(|e| e.to_string())?;
    sink.publish_retained(&status_topic(&cfg.mqtt.topic_prefix, &device.serial), bytes)
        .await
}

/// 发布器：封装 spool、状态去重、消息规划（原始 FIT / 归一化 JSON / 两者）。
struct Publisher<'a> {
    cfg: &'a Config,
    sink: &'a MqttSink,
    spool: &'a Spool,
    state: &'a mut SyncState,
    state_dir: &'a PathBuf,
    online: BTreeMap<String, DeviceInfo>,
    pub report: SyncReport,
}

impl<'a> Publisher<'a> {
    fn new(cfg: &'a Config, sink: &'a MqttSink, spool: &'a Spool, state: &'a mut SyncState, state_dir: &'a PathBuf) -> Self {
        Self {
            cfg,
            sink,
            spool,
            state,
            state_dir,
            online: BTreeMap::new(),
            report: SyncReport::default(),
        }
    }

    async fn publish_bytes(
        &mut self,
        device: &DeviceInfo,
        file_name: &str,
        fit_type: &str,
        data_type: &str,
        data: &[u8],
    ) -> Result<(), String> {
        let sha = crate::fit::sha256_hex(data);
        if self.state.contains(&sha) {
            self.report.files_skipped += 1;
            return Ok(());
        }
        let mode = self.cfg.sync.publish_mode();
        let chunk_bytes = self.cfg.sync.chunk_bytes_or_default();
        let max_packet = self.cfg.sync.max_packet_bytes_or_default();

        let mut messages = Vec::new();
        if mode != PUBLISH_NORMALIZED {
            let (_, raw) = plan_fit_messages(
                device,
                file_name,
                fit_type,
                data_type,
                data,
                chunk_bytes,
                max_packet,
            )?;
            messages.extend(raw);
        }
        if mode != PUBLISH_RAW {
            let (_, norm) = plan_normalized_messages(
                device,
                file_name,
                fit_type,
                data_type,
                data,
                max_packet,
            )?;
            messages.extend(norm);
        }
        if messages.is_empty() {
            return Err("没有可发布的消息".to_string());
        }
        let key = messages[0]["file_key"].as_str().unwrap_or(&sha).to_string();

        if !self.online.contains_key(&device.serial) {
            self.online.insert(device.serial.clone(), device.clone());
            if let Err(e) = publish_status(self.sink, self.cfg, device, "online").await {
                log::warn!("发布在线状态失败: {e}");
            }
        }

        let topic = data_topic(&self.cfg.mqtt.topic_prefix, &device.serial);
        for (i, msg) in messages.iter().enumerate() {
            let payload = serde_json::to_vec(msg).map_err(|e| e.to_string())?;
            if let Err(e) = self.sink.publish(&topic, payload).await {
                for rest in &messages[i..] {
                    let bytes = serde_json::to_vec(rest).map_err(|e| e.to_string())?;
                    self.spool.push(&topic, &bytes)?;
                }
                self.report.errors.push(format!("发布 {file_name} 失败: {e}"));
                return Err(e);
            }
            self.report.messages_published += 1;
        }
        self.state.mark(&key);
        self.state.save(self.state_dir)?;
        self.report.files_published += 1;
        Ok(())
    }

    async fn finish(self) -> Result<SyncReport, String> {
        for device in self.online.values() {
            if let Err(e) = publish_status(self.sink, self.cfg, device, "offline").await {
                log::warn!("发布离线状态失败: {e}");
            }
        }
        self.sink.disconnect().await;
        Ok(self.report)
    }
}

/// 重放上次失败的消息（spool）。
async fn replay_spool(sink: &MqttSink, spool: &Spool) -> Result<usize, String> {
    let mut n = 0;
    for (path, msg) in spool.pending() {
        let payload = STANDARD
            .decode(&msg.payload)
            .map_err(|e| format!("spool 消息解码失败: {e}"))?;
        sink.publish(&msg.topic, payload).await?;
        spool.remove(&path);
        n += 1;
    }
    Ok(n)
}

/// 缓存/U 盘数据源同步（原路径，保持兼容）。
pub async fn run(cfg: &Config, dry_run: bool) -> Result<SyncReport, String> {
    let files = discover_files(cfg);
    let devices: BTreeSet<String> = files.iter().map(|f| f.device.serial.clone()).collect();
    let mut report = SyncReport {
        devices: devices.len(),
        files_found: files.len(),
        ..Default::default()
    };
    if dry_run {
        return Ok(report);
    }

    let sink = MqttSink::connect(cfg.mqtt.clone()).await?;
    let state_dir = cfg.sync.state_dir_path();
    let spool = Spool::new(&state_dir);
    let mut state = SyncState::load(&state_dir);
    let mut publisher = Publisher::new(cfg, &sink, &spool, &mut state, &state_dir);
    publisher.report.devices = devices.len();
    publisher.report.files_found = files.len();
    let _ = replay_spool(&sink, &spool).await;

    for file in &files {
        let data = match std::fs::read(&file.path) {
            Ok(d) => d,
            Err(e) => {
                publisher.report.errors.push(format!("读取 {} 失败: {e}", file.path.display()));
                continue;
            }
        };
        if let Err(e) = publisher
            .publish_bytes(&file.device, &file.file_name, &file.fit_type, &file.data_type, &data)
            .await
        {
            publisher.report.errors.push(e);
        }
    }
    publisher.finish().await
}

/// BLE 直连同步：可连接真实佳明手表，也可用 `--mock` 用内嵌模拟设备演示完整链路。
pub async fn ble_sync(
    cfg: &Config,
    filter: Option<&str>,
    mock: bool,
    dry_run: bool,
) -> Result<SyncReport, String> {
    let transport: std::sync::Arc<dyn ble::BleTransport> = if mock {
        std::sync::Arc::new(ble::MockTransport::new(ble::mock_device()))
    } else {
        let want = filter.or_else(|| {
            if !cfg.source.ble_name.is_empty() {
                Some(cfg.source.ble_name.as_str())
            } else if !cfg.source.ble_mac.is_empty() {
                Some(cfg.source.ble_mac.as_str())
            } else {
                None
            }
        });
        std::sync::Arc::new(ble::connect(want).await?)
    };

    let opts = ble::BleSyncOptions {
        fit_types: cfg.sync.fit_types.clone(),
        archive_after: cfg.source.ble_archive,
        ..Default::default()
    };
    let mut session = ble::BleSession::new(ble::BleLink::new(transport).await, opts);
    let downloaded = session.sync_all(std::time::Duration::from_secs(120)).await?;
    let mut report = SyncReport {
        devices: 1,
        files_found: downloaded.len(),
        ..Default::default()
    };
    if dry_run {
        return Ok(report);
    }

    let sink = MqttSink::connect(cfg.mqtt.clone()).await?;
    let state_dir = cfg.sync.state_dir_path();
    let spool = Spool::new(&state_dir);
    let mut state = SyncState::load(&state_dir);
    let mut publisher = Publisher::new(cfg, &sink, &spool, &mut state, &state_dir);
    publisher.report.devices = 1;
    publisher.report.files_found = downloaded.len();
    let _ = replay_spool(&sink, &spool).await;

    for item in &downloaded {
        let data_type = if item.data_type.is_empty() {
            fit_type_data_type(&item.fit_type).to_string()
        } else {
            item.data_type.clone()
        };
        if let Err(e) = publisher
            .publish_bytes(&item.device, &item.file_name, &item.fit_type, &data_type, &item.data)
            .await
        {
            publisher.report.errors.push(format!("{}: {e}", item.file_name));
        }
    }
    publisher.finish().await
}
