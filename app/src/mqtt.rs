use crate::config::MqttConfig;
use rumqttc::{AsyncClient, Event, MqttOptions, Packet, QoS};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const ACK_TIMEOUT: Duration = Duration::from_secs(60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

pub struct MqttSink {
    cfg: MqttConfig,
    client: AsyncClient,
    acks: Arc<tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<u16>>>,
    connected: Arc<AtomicBool>,
    stopping: Arc<AtomicBool>,
    /// 串行发布锁：等待 PUBACK 的通道是共享的，同一时刻只允许一个发布者在等。
    publish_lock: tokio::sync::Mutex<()>,
}

impl MqttSink {
    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    pub async fn disconnect(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        let _ = self.client.disconnect().await;
    }

    pub async fn connect(cfg: MqttConfig) -> Result<Self, String> {
        if !cfg.ready() {
            return Err("MQTT 配置不完整：缺少 broker".to_string());
        }
        // 每次连接加随机后缀，避免同机多个连接互相踢下线。
        let suffix = &uuid::Uuid::new_v4().simple().to_string()[..8];
        let client_id = format!("{}-{suffix}", cfg.client_id_or_default());
        let mut options = MqttOptions::new(client_id, cfg.broker.clone(), cfg.port_or_default());
        if !cfg.user.trim().is_empty() {
            options.set_credentials(cfg.user.clone(), cfg.password.clone());
        }
        let keepalive = cfg.keepalive_secs.clamp(5, 600);
        options.set_keep_alive(Duration::from_secs(keepalive as u64));
        let (client, mut eventloop) = AsyncClient::new(options, 64);
        let connected = Arc::new(AtomicBool::new(false));
        let stopping = Arc::new(AtomicBool::new(false));
        let last_error = Arc::new(std::sync::Mutex::new(String::new()));
        let (ack_tx, ack_rx) = tokio::sync::mpsc::unbounded_channel::<u16>();

        let connected_task = connected.clone();
        let stopping_task = stopping.clone();
        let last_error_task = last_error.clone();
        tokio::spawn(async move {
            // eventloop 只要持续 poll 就会自动重连，除主动停止外不退出。
            let mut announced = false;
            loop {
                match eventloop.poll().await {
                    Ok(Event::Incoming(Packet::ConnAck(_))) => {
                        connected_task.store(true, Ordering::SeqCst);
                        announced = false;
                    }
                    Ok(Event::Incoming(Packet::PubAck(ack))) => {
                        let _ = ack_tx.send(ack.pkid);
                    }
                    Ok(Event::Incoming(Packet::Disconnect)) => {
                        connected_task.store(false, Ordering::SeqCst);
                    }
                    Ok(_) => {}
                    Err(e) => {
                        let was_connected = connected_task.swap(false, Ordering::SeqCst);
                        if stopping_task.load(Ordering::SeqCst) {
                            break;
                        }
                        if was_connected || !announced {
                            log::warn!("MQTT 连接中断: {e}，将自动重连");
                            announced = true;
                        }
                        if let Ok(mut slot) = last_error_task.lock() {
                            *slot = e.to_string();
                        }
                    }
                }
            }
        });

        let sink = Self {
            cfg,
            client,
            acks: Arc::new(tokio::sync::Mutex::new(ack_rx)),
            connected,
            stopping,
            publish_lock: tokio::sync::Mutex::new(()),
        };
        let deadline = Instant::now() + CONNECT_TIMEOUT;
        while Instant::now() < deadline {
            if sink.is_connected() {
                return Ok(sink);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let detail = last_error.lock().map(|e| e.clone()).unwrap_or_default();
        if detail.is_empty() {
            Err(format!(
                "连接 broker {}:{} 超时",
                sink.cfg.broker,
                sink.cfg.port_or_default()
            ))
        } else {
            Err(format!(
                "连接 broker {}:{} 失败: {detail}",
                sink.cfg.broker,
                sink.cfg.port_or_default()
            ))
        }
    }

    /// 发布一条 QoS 1 消息，并等待对应 PUBACK 才算成功。
    pub async fn publish(&self, topic: &str, payload: Vec<u8>) -> Result<(), String> {
        let _guard = self.publish_lock.lock().await;
        if !self.is_connected() {
            return Err("MQTT 未连接".to_string());
        }
        // 清掉上一轮遗留的 ACK，避免误判。
        {
            let mut rx = self.acks.lock().await;
            while rx.try_recv().is_ok() {}
        }
        self.client
            .publish(topic, QoS::AtLeastOnce, false, payload)
            .await
            .map_err(|e| format!("发送 MQTT 消息失败: {e}"))?;

        let deadline = Instant::now() + ACK_TIMEOUT;
        let mut rx = self.acks.lock().await;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err("等待 PUBACK 超时".to_string());
            }
            match tokio::time::timeout(remaining.min(Duration::from_millis(500)), rx.recv()).await
            {
                Ok(Some(_pkid)) => return Ok(()),
                Ok(None) => return Err("MQTT 事件循环已退出".to_string()),
                Err(_) => {
                    if !self.is_connected() {
                        return Err("MQTT 连接已断开".to_string());
                    }
                }
            }
        }
    }

    /// 发布 retained 消息（用于设备在线状态）。
    pub async fn publish_retained(&self, topic: &str, payload: Vec<u8>) -> Result<(), String> {
        let _guard = self.publish_lock.lock().await;
        if !self.is_connected() {
            return Err("MQTT 未连接".to_string());
        }
        {
            let mut rx = self.acks.lock().await;
            while rx.try_recv().is_ok() {}
        }
        self.client
            .publish(topic, QoS::AtLeastOnce, true, payload)
            .await
            .map_err(|e| format!("发送 MQTT retained 消息失败: {e}"))?;
        let deadline = Instant::now() + ACK_TIMEOUT;
        let mut rx = self.acks.lock().await;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err("等待 PUBACK 超时".to_string());
            }
            match tokio::time::timeout(remaining.min(Duration::from_millis(500)), rx.recv()).await
            {
                Ok(Some(_)) => return Ok(()),
                Ok(None) => return Err("MQTT 事件循环已退出".to_string()),
                Err(_) => {
                    if !self.is_connected() {
                        return Err("MQTT 连接已断开".to_string());
                    }
                }
            }
        }
    }
}
