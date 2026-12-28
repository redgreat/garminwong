//! 同步链路：BLE 直连取 FIT → 发布到 MQTT。
//!
//! 只有这一条链路。以前还有「扫 Garmin Express 缓存」「扫 U 盘挂载点」
//! 「直传 PostgreSQL」三条路，现在全部去掉：数据来源就是手表本身，
//! 出口就是 MQTT（消费端自己写）。

use crate::config::{Config, PUBLISH_NORMALIZED, PUBLISH_RAW};
use crate::model::{fit_type_data_type, DeviceInfo};
use crate::mqtt::MqttSink;
use crate::publish::{
    data_topic, plan_fit_messages, plan_normalized_messages, status_topic,
};
use crate::source::ble::{self, BleEvent, BleSyncOptions, EventSink};
use crate::spool::Spool;
use crate::state::SyncState;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::json;
use std::collections::BTreeMap;

#[derive(Debug, Default, Clone)]
pub struct SyncReport {
    pub devices: usize,
    pub files_found: usize,
    pub files_published: usize,
    pub files_skipped: usize,
    pub messages_published: usize,
    pub errors: Vec<String>,
    /// 「一个文件都没发」时的说明。
    ///
    /// 光说「没有新文件需要同步」是不够的：设备目录本来就是空的（协议没走通）
    /// 和「目录里有文件但都发过了」是两回事，后者才是真的没问题。
    pub note: String,
}

impl SyncReport {
    /// 界面里的一句话总结。
    pub fn summary(&self) -> String {
        if self.errors.is_empty() {
            format!(
                "同步完成：{} 个文件，{} 条消息",
                self.files_published, self.messages_published
            )
        } else {
            format!(
                "同步完成，但 {} 个文件失败（成功 {} 个 / {} 条消息）",
                self.errors.len(),
                self.files_published,
                self.messages_published
            )
        }
    }
}

/// 发布设备在线/离线状态（retained）。
async fn publish_status(
    sink: &MqttSink,
    cfg: &Config,
    device: &DeviceInfo,
    status: &str,
) -> Result<(), String> {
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
    state_dir: &'a std::path::PathBuf,
    online: BTreeMap<String, DeviceInfo>,
    pub report: SyncReport,
}

impl<'a> Publisher<'a> {
    fn new(
        cfg: &'a Config,
        sink: &'a MqttSink,
        spool: &'a Spool,
        state: &'a mut SyncState,
        state_dir: &'a std::path::PathBuf,
    ) -> Self {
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

/// spool 里待重传的消息条数（界面状态栏显示）。
pub fn spool_pending(cfg: &Config) -> usize {
    Spool::new(&cfg.sync.state_dir_path()).pending().len()
}

/// 把上次失败的消息重新发一遍（状态栏「待重传」点击 / 结果卡「立即重传」）。
pub async fn replay(cfg: &Config) -> Result<usize, String> {
    if !cfg.mqtt.ready() {
        return Err("还没填 MQTT broker".to_string());
    }
    let sink = MqttSink::connect(cfg.mqtt.clone()).await?;
    let spool = Spool::new(&cfg.sync.state_dir_path());
    let n = replay_spool(&sink, &spool).await?;
    sink.disconnect().await;
    Ok(n)
}

/// 只测 MQTT 连接（设置页「测试连接」）。
pub async fn test_mqtt(cfg: &Config) -> Result<String, String> {
    if !cfg.mqtt.ready() {
        return Err("还没填 MQTT broker".to_string());
    }
    let sink = MqttSink::connect(cfg.mqtt.clone()).await?;
    let info = format!(
        "已连接 {} · 主题前缀 {}",
        cfg.mqtt.summary(),
        cfg.mqtt.topic_prefix
    );
    sink.disconnect().await;
    Ok(info)
}

/// BLE 直连同步：握手 → 目录 → 逐文件下载 → 发布到 MQTT。
///
/// `filter` 可以是蓝牙设备 id（扫描结果里选中的那台）或设备名；`None` 时
/// 按配置里的 `ble_name` / `ble_mac` 挑，都没有就选第一台像佳明手表的。
/// `mock` 用内嵌模拟设备跑完整链路（不发蓝牙）。
/// `events` 用来把过程事件推给界面。
///
/// 整条链路外面再套一层**总超时**：里面每一环（连接、订阅、写、握手、下载）
/// 都有自己的超时，但那些超时是「单次操作」的；万一是我们没想到的地方挂住，
/// 这一层保证任务一定会返回，界面上的「同步中」不会永远转下去。
pub async fn ble_sync(
    cfg: &Config,
    filter: Option<&str>,
    mock: bool,
    dry_run: bool,
    events: Option<EventSink>,
    cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
) -> Result<SyncReport, String> {
    const TOTAL_BUDGET_SECS: u64 = 900;
    match tokio::time::timeout(
        std::time::Duration::from_secs(TOTAL_BUDGET_SECS),
        ble_sync_inner(cfg, filter, mock, dry_run, events, cancel),
    )
    .await
    {
        Ok(res) => res,
        Err(_) => Err(format!(
            "同步超时（{} 分钟）：设备在这段时间里一直没有响应。\
             请确认手表已开蓝牙、屏幕常亮，并且手机上的 Garmin Connect 已退出\
             （手表同一时间只能连一个主机）",
            TOTAL_BUDGET_SECS / 60
        )),
    }
}

async fn ble_sync_inner(
    cfg: &Config,
    filter: Option<&str>,
    mock: bool,
    dry_run: bool,
    events: Option<EventSink>,
    cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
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
        std::sync::Arc::new(ble::connect(want, events.as_ref()).await?)
    };

    let opts = BleSyncOptions {
        fit_types: cfg.sync.fit_types.clone(),
        archive_after: cfg.source.ble_archive,
        ..Default::default()
    };
    let mut session = ble::BleSession::new(ble::BleLink::new(transport).await, opts);
    session.on_event = events.clone();
    session.cancel_flag = cancel;
    let downloaded = session
        .sync_all(std::time::Duration::from_secs(120))
        .await?;
    // 目录条数要在 session 上取：sync_all 之后 directory 还在
    let dir_len = session.directory.len();
    let mut report = SyncReport {
        devices: 1,
        files_found: downloaded.len(),
        ..Default::default()
    };
    if downloaded.is_empty() {
        // 「一个都没发」有两种截然不同的原因，别混成一句「没有新文件」
        report.note = if dir_len == 0 {
            "设备返回的目录是 0 项 —— 如果这台设备确实有运动记录，那是协议没走通，\
             不是「没有新文件」。详细看日志里「目录下载响应 / 目录原始数据」那几行"
                .to_string()
        } else {
            format!("设备目录有 {dir_len} 项，但没有一项落在 FIT 类型白名单里（明细见日志）")
        };
    }
    // 下完就断开：手表蓝牙马上能被 Garmin Connect 重新连上
    let _ = session.link.transport().disconnect().await;
    if dry_run {
        return Ok(report);
    }
    if downloaded.is_empty() {
        return Ok(report);
    }

    let sink = MqttSink::connect(cfg.mqtt.clone()).await?;
    let state_dir = cfg.sync.state_dir_path();
    let spool = Spool::new(&state_dir);
    let mut state = SyncState::load(&state_dir);
    let mut publisher = Publisher::new(cfg, &sink, &spool, &mut state, &state_dir);
    publisher.report.devices = 1;
    publisher.report.files_found = downloaded.len();
    let replayed = replay_spool(&sink, &spool).await.unwrap_or(0);
    if replayed > 0 {
        log::info!("补传了 {replayed} 条上次失败的消息");
    }

    let total = downloaded.len();
    if let Some(events) = &events {
        ble::emit_event(events, BleEvent::PublishStart { total });
    }
    for (i, item) in downloaded.iter().enumerate() {
        let data_type = if item.data_type.is_empty() {
            fit_type_data_type(&item.fit_type).to_string()
        } else {
            item.data_type.clone()
        };
        let before = publisher.report.messages_published;
        if let Err(e) = publisher
            .publish_bytes(&item.device, &item.file_name, &item.fit_type, &data_type, &item.data)
            .await
        {
            publisher.report.errors.push(format!("{}: {e}", item.file_name));
        }
        if let Some(events) = &events {
            ble::emit_event(
                events,
                BleEvent::Published {
                    index: i + 1,
                    total,
                    file: item.file_name.clone(),
                    messages: publisher.report.messages_published - before,
                },
            );
        }
    }
    publisher.finish().await
}
