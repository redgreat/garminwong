//! BLE 直连数据源：Multi-Link（ML/MLR）传输 + GFDI 文件下载状态机。
//!
//! 结构：
//! - [`BleTransport`]：最小传输抽象（写一包、收通知、MTU），真机用 [`RealBleTransport`]
//!   （btleplug），测试/演示用内存里的 [`MockDevice`]。
//! - [`BleLink`]：在任意传输上跑 ML 握手、COBS 解帧、GFDI 消息分发：
//!   `5024` 设备信息、`5052` 时间、`5030` 系统事件、`5004`/`5054` 文件块、
//!   `5000` 响应、`5002` 下载请求、`5007/5008/5031` 目录/归档、`5022` 取消。
//! - [`BleSession`]：更高层流程：握手 → 设备信息 → 目录 → 下载 FIT → 归档。
//!
//! 协议细节见 `doc/garmin-ble-protocol.md`。

use crate::gfdi::{
    self, CobsStream, CompressedReceiver, ControlMessage, DeviceInformation, DirectoryEntry,
    FileReceiver, MlrPacket,
};
use crate::model::{fit_type_data_type, DeviceInfo};
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, Mutex};

/// 盒子化的异步 Future（避免引入 async-trait 依赖）。
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

// ---------------------------------------------------------------------------
// 传输抽象
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportError {
    Disconnected(String),
    Write(String),
    Other(String),
}

impl std::fmt::Display for TransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TransportError::Disconnected(s) => write!(f, "连接已断开: {s}"),
            TransportError::Write(s) => write!(f, "写入失败: {s}"),
            TransportError::Other(s) => write!(f, "{s}"),
        }
    }
}

impl std::error::Error for TransportError {}

/// 扫描/选中的设备描述。
#[derive(Debug, Clone, serde::Serialize)]
pub struct ScannedDevice {
    pub id: String,
    pub name: String,
    pub rssi: Option<i16>,
    pub is_garmin: bool,
    /// 广播内容摘要：服务 UUID 数量、厂商数据等。
    ///
    /// 排查「佳明设备扫不到」时靠它判断设备到底有没有在广播 ——
    /// 一台设备出现在列表里但 detail 是「无广播内容」，说明它只在发空包。
    pub detail: String,
}

/// 判定广播名是否像佳明设备（参考 garmin-ble 的名字提示表）。
pub fn looks_like_garmin(name: &str) -> bool {
    const HINTS: &[&str] = &[
        "garmin", "fenix", "forerunner", "venu", "vivo", "instinct", "epix", "enduro",
        "tactix", "quatix", "marq", "descent", "approach", "lily", "etrex", "e-trex",
        "gpsmap", "inreach", "montana", "oregon", "colorado", "edge", "smart",
    ];
    let lower = name.to_lowercase();
    HINTS.iter().any(|h| lower.contains(h))
}

/// 佳明在蓝牙 SIG 注册的 company id（manufacturer data 的前两个字节，小端）。
///
/// **是 `0x0087`（十进制 135），不是 `0x000d`。**
/// `0x000d` 是 Texas Instruments，抄错过一次，导致厂商 ID 这一条判定永远命中不了 ——
/// 表现为「明明扫到了佳明设备，却全被标成『非佳明 · 读不到』」。
pub const GARMIN_COMPANY_ID: u16 = 0x0087;

/// manufacturer data 里的 company id → 厂商名（只列扫描时常见的几家）。
///
/// 纯粹是为了让扫描结果能直接看懂「这是谁家的设备」，不是判定逻辑的一部分。
pub fn company_name(id: u16) -> Option<&'static str> {
    Some(match id {
        0x000d => "Texas Instruments",
        0x004c => "Apple",
        0x0059 => "Nordic Semiconductor",
        0x0087 => "Garmin",
        0x00e0 => "Google",
        0x0157 => "Huami（小米/华米）",
        0x02e5 => "Huami（小米/华米）",
        0x038a => "Xiaomi",
        _ => return None,
    })
}

/// 广播里的服务 UUID 是否落在佳明私有段 `6A4E{xxxx}-667B-11E3-949A-0800200C9A66`。
fn uuid_is_garmin(uuid: &uuid::Uuid) -> bool {
    let s = uuid.to_string().to_lowercase();
    s.starts_with("6a4e") && s.ends_with("-667b-11e3-949a-0800200c9a66")
}

/// 从广播属性判断是不是佳明设备：名字、服务 UUID、manufacturer data 任一命中即可。
///
/// 有些佳明设备（尤其 eTrex 这类手持机）广播里不带 local name，只带私有服务 UUID，
/// 只看名字会整个漏掉，所以三处都要看。
pub fn is_garmin_adv(
    name: &str,
    services: &[uuid::Uuid],
    manufacturer: &std::collections::HashMap<u16, Vec<u8>>,
) -> bool {
    looks_like_garmin(name)
        || services.iter().any(uuid_is_garmin)
        || manufacturer.contains_key(&GARMIN_COMPANY_ID)
}

/// 一份广播快照里能读到的信号（`properties()` 为 None 时全是空的）。
#[derive(Default)]
struct AdvSignals {
    name: String,
    rssi: Option<i16>,
    services: Vec<uuid::Uuid>,
    manufacturer: std::collections::HashMap<u16, Vec<u8>>,
}

impl AdvSignals {
    fn is_garmin(&self) -> bool {
        is_garmin_adv(&self.name, &self.services, &self.manufacturer)
    }

    /// 广播内容摘要，写给用户看：到底广播了什么，才好判断「为什么认不出佳明」。
    fn detail(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if !self.services.is_empty() {
            parts.push(format!("服务 {} 个", self.services.len()));
        }
        if let Some((id, data)) = self.manufacturer.iter().next() {
            let who = company_name(*id).map(|n| format!(" {n}")).unwrap_or_default();
            parts.push(format!("厂商 0x{id:04x}{who}（{} 字节）", data.len()));
        }
        if self.services.len() + self.manufacturer.len() > 1 {
            parts.push(format!("共 {} 项", self.services.len() + self.manufacturer.len()));
        }
        if parts.is_empty() {
            t_detail_empty()
        } else {
            parts.join(" · ")
        }
    }

    fn label(&self) -> String {
        if self.name.is_empty() {
            "(未广播名称)".to_string()
        } else {
            self.name.clone()
        }
    }
}

/// 没有任何广播内容时的提示文案（单独一个函数，方便和别处保持一致）。
fn t_detail_empty() -> String {
    "无广播内容（只发空包，读不到 FIT）".to_string()
}

/// Garmin 私有 GATT 服务基址：`6A4E{xxxx}-667B-11E3-949A-0800200C9A66`。
pub fn garmin_uuid(short: u16) -> uuid::Uuid {
    uuid::Uuid::parse_str(&format!("6a4e{short:04x}-667b-11e3-949a-0800200c9a66")).unwrap()
}

/// 蓝牙卡住/没权限时给用户看的排查提示（扫描与连接共用）。
pub const BLUETOOTH_HELP: &str =
    "蓝牙没有响应。请在「系统设置 → 隐私与安全性 → 蓝牙」里允许 GarminWong 使用蓝牙，然后重试";

/// RX 特征候选 `0x2810..=0x2814`，TX = RX + 0x10（写特征）。
pub const RX_SHORT_RANGE: std::ops::RangeInclusive<u16> = 0x2810..=0x2814;
pub const TX_OFFSET: u16 = 0x10;

/// 已建立 GATT 连接的佳明设备。
pub trait BleTransport: Send + Sync {
    fn write<'a>(&'a self, data: &'a [u8]) -> BoxFuture<'a, Result<(), TransportError>>;
    fn take_notifications(&self) -> mpsc::UnboundedReceiver<Vec<u8>>;
    fn mtu(&self) -> usize;
    fn name(&self) -> String;
    fn disconnect(&self) -> BoxFuture<'_, Result<(), TransportError>>;
}

// ---------------------------------------------------------------------------
// 真机传输（btleplug）
// ---------------------------------------------------------------------------

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
pub mod real {
    use super::*;
    use btleplug::api::{Central, Manager as _, Peripheral as _, ScanFilter, WriteType};
    use btleplug::platform::{Adapter, Manager, Peripheral};
    use futures_util::StreamExt;

    /// 蓝牙栈初始化（Manager → Adapter）。
    ///
    /// macOS 上如果蓝牙权限还没决定（首次启动的授权弹窗没点），CoreBluetooth 的
    /// 状态回调永远不会来，`Adapter::new()` 会一直挂着 —— 界面就卡在“扫描中”不动。
    /// 所以这里加超时，把“没权限”变成一句能看懂的错误。
    pub async fn manager_adapter() -> Result<Adapter, String> {
        let fut = async {
            let manager = Manager::new().await.map_err(|e| format!("蓝牙不可用: {e}"))?;
            let adapters = manager
                .adapters()
                .await
                .map_err(|e| format!("获取蓝牙适配器失败: {e}"))?;
            adapters
                .into_iter()
                .next()
                .ok_or_else(|| "没有找到蓝牙适配器".to_string())
        };
        match tokio::time::timeout(Duration::from_secs(10), fut).await {
            Ok(res) => res,
            Err(_) => Err(BLUETOOTH_HELP.to_string()),
        }
    }

    /// 给一段 BLE 调用套超时。
    ///
    /// CoreBluetooth 的回调**可能永远不来**：设备被手机占着、半死不活、
    /// 或者权限刚被撤销。btleplug 的 `connect` / `subscribe` / `write`
    /// 都是「发一条消息给 CB 线程，然后等回调」——回调不来就一直挂着，
    /// 界面上的「同步中」永远转下去，也永远不报错。
    /// 所以每一环都要有自己的超时，把「挂着」变成一句能看懂的错误。
    async fn within<T, F>(secs: u64, what: &str, fut: F) -> Result<T, String>
    where
        F: std::future::Future<Output = Result<T, String>>,
    {
        match tokio::time::timeout(Duration::from_secs(secs), fut).await {
            Ok(res) => res,
            Err(_) => Err(format!("{what}超时（{} 秒）", secs)),
        }
    }

    /// `adapter.peripherals()` 也套超时：它同样要等 CB 线程回话。
    async fn peripherals_of(adapter: &Adapter) -> Vec<Peripheral> {
        match tokio::time::timeout(Duration::from_secs(4), adapter.peripherals()).await {
            Ok(Ok(ps)) => ps,
            _ => Vec::new(),
        }
    }

    /// 把「这次到底看到了哪些设备」写成一句人话，附在「没找到佳明」的错误后面。
    ///
    /// 用户最常问的就是「附近有佳明，为什么扫不到」。只回一句「没找到」等于让人猜：
    /// 是设备没广播、被手机占着，还是我们没认出来。把当时的设备名单一起写出来，
    /// 这三种情况一眼就能分开。
    async fn describe_seen(adapter: &Adapter) -> String {
        let ps = peripherals_of(adapter).await;
        if ps.is_empty() {
            return "\n\n本次扫描一台设备都没看到 —— 先确认「系统设置 → 隐私与安全性 → 蓝牙」里允许了 GarminWong。"
                .to_string();
        }
        let mut items: Vec<String> = Vec::new();
        for p in ps {
            let sig = match p.properties().await.ok().flatten() {
                Some(pr) => AdvSignals {
                    name: pr.local_name.clone().unwrap_or_default(),
                    rssi: pr.rssi,
                    services: pr.services.clone(),
                    manufacturer: pr.manufacturer_data.clone(),
                },
                None => AdvSignals::default(),
            };
            let mut text = sig.label();
            if sig.is_garmin() {
                text.push_str("（识别为佳明）");
            } else {
                // 名字 + 广播内容 + 信号强度：光有名字根本分不清那几台「未广播名称」是谁
                let rssi = sig.rssi.map(|r| format!("{r} dBm")).unwrap_or_default();
                text.push_str(&format!("（{}，{}）", sig.detail(), rssi));
            }
            items.push(text);
        }
        items.sort();
        items.dedup();
        format!("\n\n本次扫描看到 {} 台：{}", items.len(), items.join("、"))
    }

    /// 读一次 `adapter.peripherals()` 的快照（不排序，交给调用方合并）。
    async fn snapshot(adapter: &Adapter) -> Vec<ScannedDevice> {
        let mut out = Vec::new();
        let peripherals = peripherals_of(adapter).await;
        for p in peripherals {
            let props = p.properties().await.ok().flatten();
            let sig = match props.as_ref() {
                Some(pr) => AdvSignals {
                    name: pr.local_name.clone().unwrap_or_default(),
                    rssi: pr.rssi,
                    services: pr.services.clone(),
                    manufacturer: pr.manufacturer_data.clone(),
                },
                None => AdvSignals::default(),
            };
            // 不再丢「什么都没广播」的设备：排查「佳明扫不到」时，
            // 一台只发空包的设备比彻底看不见更有用 —— 至少知道它在这儿。
            out.push(ScannedDevice {
                id: p.id().to_string(),
                is_garmin: sig.is_garmin(),
                name: sig.label(),
                rssi: sig.rssi,
                detail: sig.detail(),
            });
        }
        out
    }

    fn sort_devices(devices: &mut [ScannedDevice]) {
        devices.sort_by(|a, b| {
            b.is_garmin
                .cmp(&a.is_garmin)
                .then(b.rssi.unwrap_or(i16::MIN).cmp(&a.rssi.unwrap_or(i16::MIN)))
        });
    }

    /// 把 `src` 合并进 `dst`（按 id），保留更强的 rssi；`src` 里识别成佳明的会覆盖旧结论。
    fn merge(dst: &mut Vec<ScannedDevice>, src: Vec<ScannedDevice>) {
        for d in src {
            match dst.iter_mut().find(|e| e.id == d.id) {
                Some(e) => {
                    // 后到的广播可能才带出「这台是佳明」的证据（厂商 ID 常常比名字晚到），
                    // 这时候光改 is_garmin 不够，detail 也要跟着换成新证据，否则界面上
                    // 会显示「佳明」徽标却还挂着旧的「厂商 0x004c」摘要。
                    if d.is_garmin && !e.is_garmin {
                        e.detail = d.detail.clone();
                    }
                    e.is_garmin |= d.is_garmin;
                    if d.rssi.unwrap_or(i16::MIN) > e.rssi.unwrap_or(i16::MIN) {
                        e.rssi = d.rssi;
                    }
                    if e.name.starts_with('(') && !d.name.starts_with('(') {
                        e.name = d.name;
                    }
                }
                None => dst.push(d),
            }
        }
    }

    /// 扫描 BLE 设备，`duration` 后返回（佳明设备优先）。
    ///
    /// 扫描期间每 400ms 取一次快照并累积：macOS 上广播是分几次回调到达的
    /// （名字、服务 UUID、manufacturer data 各来一次），只在最后取一次快照会漏。
    ///
    /// 外层再套一个兜底超时：蓝牙栈初始化 / 启动扫描万一卡住，也不能让界面一直转圈。
    pub async fn scan(duration: Duration) -> Result<Vec<ScannedDevice>, String> {
        let budget = duration + Duration::from_secs(15);
        match tokio::time::timeout(budget, scan_inner(duration)).await {
            Ok(res) => res,
            Err(_) => Err(BLUETOOTH_HELP.to_string()),
        }
    }

    async fn scan_inner(duration: Duration) -> Result<Vec<ScannedDevice>, String> {
        let adapter = manager_adapter().await?;
        adapter
            .start_scan(ScanFilter::default())
            .await
            .map_err(|e| format!("启动扫描失败: {e}"))?;
        let mut all: Vec<ScannedDevice> = Vec::new();
        let deadline = tokio::time::Instant::now() + duration;
        loop {
            merge(&mut all, snapshot(&adapter).await);
            let now = tokio::time::Instant::now();
            if now >= deadline {
                break;
            }
            let rest = deadline - now;
            tokio::time::sleep(rest.min(Duration::from_millis(400))).await;
        }
        merge(&mut all, snapshot(&adapter).await);
        let _ = adapter.stop_scan().await;
        sort_devices(&mut all);
        Ok(all)
    }

    fn name_matches(name: &str, want: Option<&str>) -> bool {
        if name.is_empty() {
            return false;
        }
        match want {
            Some(w) if !w.is_empty() => {
                let l = name.to_lowercase();
                let w = w.to_lowercase();
                l == w || l.contains(&w)
            }
            _ => looks_like_garmin(name),
        }
    }

    /// 按 id / 名字（或默认“像佳明”）找到设备并连接，订阅 RX 通知。
    ///
    /// 两轮挑选：第一轮严格按 `filter`（id 或名字）找；找不到就第二轮退化成
    /// “任意一台像佳明的设备”。这样 `connections.json` 里存的旧 id 失效时
    /// 不会直接报“未找到设备”，而是自动换一台佳明。
    pub async fn connect(
        filter: Option<&str>,
        events: Option<&EventSink>,
    ) -> Result<RealBleTransport, String> {
        let adapter = manager_adapter().await?;
        let want = filter.map(|s| s.trim()).filter(|s| !s.is_empty());
        let say = |text: &str| {
            if let Some(sink) = events {
                emit_event(sink, BleEvent::Notice { text: text.to_string() });
            }
        };

        let pick = |peripherals: Vec<Peripheral>, strict: Option<String>| async move {
            let mut garmin_fallback: Option<(Peripheral, String)> = None;
            for p in peripherals {
                let id = p.id().to_string();
                let props = p.properties().await.ok().flatten();
                let sig = match props.as_ref() {
                    Some(pr) => AdvSignals {
                        name: pr.local_name.clone().unwrap_or_default(),
                        rssi: pr.rssi,
                        services: pr.services.clone(),
                        manufacturer: pr.manufacturer_data.clone(),
                    },
                    None => AdvSignals::default(),
                };
                match strict.as_deref() {
                    // 指定了 id 就一定是用户从列表里点中的那台，直接连（不要求像佳明）
                    Some(w) if w.eq_ignore_ascii_case(&id) => return Some((p, sig.name)),
                    Some(w) if name_matches(&sig.name, Some(w)) => return Some((p, sig.name)),
                    Some(_) => {}
                    // 没指定过滤条件：只自动挑像佳明的
                    None => {
                        if sig.is_garmin() {
                            return Some((p, sig.name));
                        }
                    }
                }
                if sig.is_garmin() && garmin_fallback.is_none() {
                    garmin_fallback = Some((p, sig.name));
                }
            }
            // 严格轮没命中时，把“像佳明”的那台留作兜底
            if strict.is_some() {
                garmin_fallback
            } else {
                None
            }
        };

        let mut chosen: Option<(Peripheral, String)> = None;
        let ps = peripherals_of(&adapter).await;
        chosen = pick(ps, want.map(str::to_string)).await;
        if chosen.is_none() {
            adapter
                .start_scan(ScanFilter::default())
                .await
                .map_err(|e| format!("启动扫描失败: {e}"))?;
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            while tokio::time::Instant::now() < deadline && chosen.is_none() {
                tokio::time::sleep(Duration::from_millis(300)).await;
                let ps = peripherals_of(&adapter).await;
                chosen = pick(ps, want.map(str::to_string)).await;
            }
            let _ = adapter.stop_scan().await;
        }
        let Some((peripheral, name)) = chosen else {
            // 把当时的设备名单一起带上：否则「没找到佳明」和「蓝牙根本没权限」
            // 在界面上长得一模一样，用户只能干猜。
            let mut msg = String::from(
                "扫描期间没有找到可用的佳明设备。\n\
                 【最可能的原因】佳明设备平时不对外广播，必须在设备上进入「配对手机」界面才会发广播：\n\
                 · eTrex / GPSMAP 手持机：菜单 → 设置 → 蓝牙 → 配对智能手机（屏幕停在这个界面别退出）\n\
                 · vivosmart / 手表：长按 → 设置 → 手机 → 配对\n\
                 停在配对界面后，再回来点「扫描设备」。\n\
                 另外确认：手机上的 Garmin Connect 已退出（手表同时只能连一个主机，被手机占着就不广播）。",
            );
            msg.push_str(&describe_seen(&adapter).await);
            return Err(msg);
        };

        // 下面每一步都单独套超时。CoreBluetooth 的回调可能永远不来
        // （设备被手机占着、半死不活、权限刚被撤销），少一个超时就会
        // 出现「同步中」永远转下去、界面上一句错都不报的情况。
        if let Err(e) = within(15, &format!("连接 {name} "), async {
            peripheral
                .connect()
                .await
                .map_err(|e| format!("连接 {name} 失败: {e}"))
        })
        .await
        {
            let _ = peripheral.disconnect().await;
            return Err(e);
        }
        if let Err(e) = within(20, &format!("读取 {name} 的 GATT 服务 "), async {
            peripheral
                .discover_services()
                .await
                .map_err(|e| format!("发现 GATT 服务失败: {e}"))
        })
        .await
        {
            let _ = peripheral.disconnect().await;
            return Err(e);
        }

        let chars = peripheral.characteristics();

        let mut rx_char = None;
        let mut rx_short = 0u16;
        for short in RX_SHORT_RANGE {
            let want_uuid = garmin_uuid(short);
            if let Some(c) = chars.iter().find(|c| c.uuid == want_uuid) {
                rx_char = Some(c.clone());
                rx_short = short;
                break;
            }
        }
        let Some(rx_char) = rx_char else {
            let _ = peripheral.disconnect().await;
            return Err(format!(
                "{name} 没有 Garmin 私有特征（6a4e2810..2814），它不是佳明设备，\
                 所以读不出 FIT 文件。请在「扫描结果」里选带「佳明」徽标的那台"
            ));
        };
        let tx_uuid = garmin_uuid(rx_short + TX_OFFSET);
        let tx_char = chars.iter().find(|c| c.uuid == tx_uuid).cloned();
        // 订阅 RX 通知是**唯一**会触发 LE 配对的动作：这个特征要求加密，
        // CoreBluetooth 收到 setNotifyValue 才会去配对，macOS 这时才弹配对窗口。
        // 所以「订阅超时」几乎总等于「配对没完成」，而不是「设备不响应」。
        //
        // 超时给到 60 秒：用户得看一眼手表上的 6 位配对码、在 Mac 的弹窗里确认，
        // 原来那个 10 秒根本不够 —— 表现为「设备显示配对码，app 一直转圈然后报超时」。
        say(&format!(
            "{name}：请在 Mac 弹出的配对窗口里输入手表上显示的 6 位配对码并确认\
             （第一次连接必须配对一次，之后就不用了）"
        ));
        let subscribed = within(60, &format!("订阅 {name} 的通知 "), async {
            peripheral
                .subscribe(&rx_char)
                .await
                .map_err(|e| format!("订阅 RX 通知失败: {e}"))
        })
        .await;
        if let Err(e) = subscribed {
            let _ = peripheral.disconnect().await;
            return Err(format!(
                "{e}\n\
                 【这几乎一定是配对没完成】佳明这个特征要求加密，必须先在系统弹出的\
                 配对窗口里确认手表上的配对码。\n\
                 · 如果没看到弹窗：把手表退回到「设置 → 手机 → 配对」界面，再点一次同步\n\
                 · 如果手表提示配对失败：在「系统设置 → 蓝牙」里删掉这台设备，重新配一次"
            ));
        }
        say("已订阅通知，正在握手…");

        let (tx, rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let stream = match within(5, &format!("读取 {name} 的通知流 "), async {
            peripheral
                .notifications()
                .await
                .map_err(|e| format!("读取通知流失败: {e}"))
        })
        .await
        {
            Ok(s) => s,
            Err(e) => {
                let _ = peripheral.disconnect().await;
                return Err(e);
            }
        };
        tokio::spawn(async move {
            let mut stream = stream;
            while let Some(n) = stream.next().await {
                if tx.send(n.value).is_err() {
                    break;
                }
            }
        });

        Ok(RealBleTransport {
            peripheral,
            tx_char: tx_char.map(|c| c.uuid),
            rx: std::sync::Mutex::new(Some(rx)),
            mtu: 23, // btleplug 不暴露协商 MTU；保守用默认值，GFDI 走分片
            name,
            write_with_response: false,
        })
    }

    pub struct RealBleTransport {
        peripheral: Peripheral,
        tx_char: Option<uuid::Uuid>,
        rx: std::sync::Mutex<Option<mpsc::UnboundedReceiver<Vec<u8>>>>,
        mtu: usize,
        name: String,
        write_with_response: bool,
    }

    impl BleTransport for RealBleTransport {
        fn write<'a>(&'a self, data: &'a [u8]) -> BoxFuture<'a, Result<(), TransportError>> {
            Box::pin(async move {
                let Some(tx_uuid) = self.tx_char else {
                    return Err(TransportError::Other("缺少 TX 特征（RX+0x10）".to_string()));
                };
                let chars = self
                    .peripheral
                    .characteristics();
                let Some(tx) = chars.iter().find(|c| c.uuid == tx_uuid) else {
                    return Err(TransportError::Other("TX 特征不存在".to_string()));
                };
                let wt = if self.write_with_response {
                    WriteType::WithResponse
                } else {
                    WriteType::WithoutResponse
                };
                // 写也要超时：btleplug 是「发给 CB 线程 → 等 didWriteValueFor 回调」，
                // 设备不回应时这个 future 永远不完成，整个同步就那么挂着。
                match tokio::time::timeout(
                    Duration::from_secs(10),
                    self.peripheral.write(tx, data, wt),
                )
                .await
                {
                    Ok(Ok(())) => Ok(()),
                    Ok(Err(e)) => Err(TransportError::Write(e.to_string())),
                    Err(_) => Err(TransportError::Write(
                        "写入超时（10 秒）：设备没有响应，可能已断开或被手机抢回去".to_string(),
                    )),
                }
            })
        }

        fn take_notifications(&self) -> mpsc::UnboundedReceiver<Vec<u8>> {
            self.rx
                .lock()
                .ok()
                .and_then(|mut g| g.take())
                .unwrap_or_else(|| mpsc::unbounded_channel().1)
        }

        fn mtu(&self) -> usize {
            self.mtu
        }

        fn name(&self) -> String {
            self.name.clone()
        }

        fn disconnect(&self) -> BoxFuture<'_, Result<(), TransportError>> {
            Box::pin(async move {
                self.peripheral
                    .disconnect()
                    .await
                    .map_err(|e| TransportError::Other(e.to_string()))
            })
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
#[allow(unused_imports)]
pub use real::{connect, scan, RealBleTransport};

// ---------------------------------------------------------------------------
// 内存模拟链路（MockDevice 驱动的 BleTransport）
// ---------------------------------------------------------------------------

/// 内嵌模拟设备的传输：把一次“写”变成 MockDevice 的一轮处理，
/// 并把其产出的通知异步送进接收通道（由后台任务转存，避免在写调用里递归）。
pub struct MockTransport {
    device: Arc<Mutex<gfdi::MockDevice>>,
    rx: std::sync::Mutex<Option<mpsc::UnboundedReceiver<Vec<u8>>>>,
    out_tx: mpsc::UnboundedSender<Vec<u8>>,
    mtu: usize,
    name: String,
}

impl MockTransport {
    pub fn new(device: gfdi::MockDevice) -> Self {
        let (out_tx, out_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (rx_tx, rx_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        // 转存：out_rx -> rx_tx（实际上直接共用，这里保留结构以便将来加延迟）
        tokio::spawn(async move {
            let mut out_rx = out_rx;
            while let Some(v) = out_rx.recv().await {
                if rx_tx.send(v).is_err() {
                    break;
                }
            }
        });
        let mtu = device.mtu;
        let name = device.info.bluetooth_name.clone();
        Self {
            device: Arc::new(Mutex::new(device)),
            rx: std::sync::Mutex::new(Some(rx_rx)),
            out_tx,
            mtu,
            name,
        }
    }

    pub fn device(&self) -> Arc<Mutex<gfdi::MockDevice>> {
        self.device.clone()
    }
}

impl BleTransport for MockTransport {
    fn write<'a>(&'a self, data: &'a [u8]) -> BoxFuture<'a, Result<(), TransportError>> {
        Box::pin(async move {
            let mut dev = self.device.lock().await;
            dev.on_write(data);
            for n in dev.drain_notifications() {
                let _ = self.out_tx.send(n);
            }
            Ok(())
        })
    }

    fn take_notifications(&self) -> mpsc::UnboundedReceiver<Vec<u8>> {
        self.rx
            .lock()
            .ok()
            .and_then(|mut g| g.take())
            .unwrap_or_else(|| mpsc::unbounded_channel().1)
    }

    fn mtu(&self) -> usize {
        self.mtu
    }

    fn name(&self) -> String {
        self.name.clone()
    }

    fn disconnect(&self) -> BoxFuture<'_, Result<(), TransportError>> {
        Box::pin(async { Ok(()) })
    }
}

// ---------------------------------------------------------------------------
// GFDI 会话（BleLink）
// ---------------------------------------------------------------------------

/// 收到的 GFDI 响应（5000）——按被引用的消息类型分类后的结果。
#[derive(Debug, Clone)]
pub enum Response {
    Status {
        ref_type: u16,
        status: u8,
        data: Vec<u8>,
    },
    Download(Result<gfdi::DownloadResponse, String>),
    Filter(bool),
    FileTransfer { status: u8, offset: u32 },
    Compressed { seq: u8, status: u8 },
    SupportedFileTypes(Result<Vec<gfdi::SupportedFileType>, String>),
    Other { ref_type: u16, status: u8 },
}

/// 主机侧 GFDI 设备链路：负责握手、分片写、COBS 组帧、消息分发与通用应答。
pub struct BleLink {
    transport: Arc<dyn BleTransport>,
    gfdi_handle: Option<u8>,
    notify_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    cobs: CobsStream,
    max_write: usize,
    max_packet_size: usize,
    /// 设备信息（5024 上报后填充）
    pub device_info: Option<DeviceInformation>,
    /// 收到的 5000 响应队列
    responses: VecDeque<Response>,
    /// 设备发来的 5030 系统事件
    events: Vec<(u8, u8)>,
    /// 设备要求取消的传输（5022）
    cancels: Vec<gfdi::CancelTransfer>,
    /// 正在进行的文件传输（当前接收器）
    file_rx: Option<FileReceiver>,
    compressed_rx: Option<CompressedReceiver>,
    /// 当前传输的元数据（索引等）
    current_file: Option<CurrentTransfer>,
    /// 设备发来的控制消息队列
    control: VecDeque<ControlMessage>,
    /// 原始未识别/调试消息计数
    pub raw_frames: usize,
    /// 已发送给设备的消息类型记录（测试用）
    pub sent: Vec<u16>,
    /// 请求 ID 计数器（5043 protobuf）
    pub next_request_id: u16,
}

pub(crate) struct CurrentTransfer {
    file_index: u16,
    pub(crate) expected_size: usize,
    #[allow(dead_code)]
    started: std::time::Instant,
}

impl BleLink {
    /// 建立链路（不做握手）。`transport` 必须已订阅 RX 通知。
    pub async fn new(transport: Arc<dyn BleTransport>) -> Self {
        let notify_rx = transport.take_notifications();
        let max_write = transport.mtu().saturating_sub(3).max(20);
        Self {
            transport,
            gfdi_handle: None,
            notify_rx,
            cobs: CobsStream::new(),
            max_write,
            max_packet_size: 0,
            device_info: None,
            responses: VecDeque::new(),
            events: Vec::new(),
            cancels: Vec::new(),
            file_rx: None,
            compressed_rx: None,
            current_file: None,
            control: VecDeque::new(),
            raw_frames: 0,
            sent: Vec::new(),
            next_request_id: 1,
        }
    }

    pub fn transport(&self) -> &Arc<dyn BleTransport> {
        &self.transport
    }

    pub fn gfdi_handle(&self) -> Option<u8> {
        self.gfdi_handle
    }

    /// 单次 BLE 写上限（MTU-3，至少 20）。
    pub fn max_write(&self) -> usize {
        self.max_write
    }

    /// 底层写一包（不切分）。
    async fn write_raw(&self, data: &[u8]) -> Result<(), TransportError> {
        self.transport.write(data).await
    }

    /// 把一条 MLR 负载按 BLE 写上限分片写到设备（host→watch：`[handle] + payload`）。
    async fn send_mlr(&self, handle: u8, payload: &[u8]) -> Result<(), TransportError> {
        let body = self.max_write.saturating_sub(1).max(1);
        for chunk in payload.chunks(body) {
            let mut pkt = Vec::with_capacity(chunk.len() + 1);
            pkt.push(handle);
            pkt.extend_from_slice(chunk);
            self.write_raw(&pkt).await?;
        }
        Ok(())
    }

    /// 发一条控制帧（首字节 0 的 13 字节帧）。
    async fn send_control(&self, frame: &[u8]) -> Result<(), TransportError> {
        self.write_raw(frame).await
    }

    /// 把一条 GFDI 消息发到数据通道（COBS 编码 + MLR 分片）。
    pub async fn send_gfdi(&mut self, msg_type: u16, payload: &[u8]) -> Result<(), String> {
        let Some(handle) = self.gfdi_handle else {
            return Err("尚未注册 GFDI 服务（请先 handshake）".to_string());
        };
        let frame = gfdi::encode_frame(msg_type, payload);
        let wire = gfdi::cobs_frame_encode(&frame);
        self.sent.push(msg_type);
        self.send_mlr(handle, &wire).await.map_err(|e| e.to_string())
    }

    /// 等待通知并处理一帧（超时）。处理过程中会自动回复 ACK 等。
    pub async fn poll_once(&mut self, timeout: Duration) -> Result<Option<Received>, String> {
        match tokio::time::timeout(timeout, self.notify_rx.recv()).await {
            Ok(Some(data)) => {
                self.on_notification(&data).await?;
                Ok(Some(Received::Data))
            }
            Ok(None) => Err("BLE 通知通道已关闭".to_string()),
            Err(_) => Ok(None),
        }
    }

    /// 处理一包通知：按 MLR 路由 → 控制帧或 GFDI 数据（COBS 解帧 → GFDI 分发）。
    pub async fn on_notification(&mut self, data: &[u8]) -> Result<(), String> {
        let Some(pkt) = gfdi::parse_mlr_packet(data) else {
            return Ok(());
        };
        match pkt {
            MlrPacket::Control(raw) => {
                if let Some(msg) = gfdi::parse_control_message(raw) {
                    self.control.push_back(msg);
                }
            }
            MlrPacket::Flagged { handle: _, raw } | MlrPacket::Bare { handle: _, raw } => {
                // 设备→主机的带标志帧与裸 handle 帧都带路由字节；GFDI 负载从 raw[1..]
                let payload = gfdi::mlr_service_payload(raw);
                for decoded in self.cobs.feed(payload) {
                    self.raw_frames += 1;
                    let Ok((msg_type, body)) = gfdi::decode_frame(&decoded) else {
                        continue;
                    };
                    self.on_gfdi_message(msg_type, body).await?;
                }
            }
        }
        Ok(())
    }

    /// 分发一条 GFDI 消息，并按协议写回复。
    async fn on_gfdi_message(&mut self, msg_type: u16, body: Vec<u8>) -> Result<(), String> {
        match msg_type {
            gfdi::MSG_RESPONSE => {
                self.on_response(&body);
            }
            gfdi::MSG_DEVICE_INFORMATION => {
                if let Ok(info) = gfdi::parse_device_information(&body) {
                    self.max_packet_size = info.max_packet_size as usize;
                    self.device_info = Some(info.clone());
                    let resp = build_device_info_reply(&info);
                    self.reply_response(gfdi::MSG_DEVICE_INFORMATION, gfdi::STATUS_ACK, &resp).await?;
                } else {
                    self.reply_status(gfdi::MSG_DEVICE_INFORMATION, gfdi::STATUS_ERROR).await?;
                }
            }
            gfdi::MSG_CURRENT_TIME_REQUEST => {
                let reference = body
                    .first_chunk::<4>()
                    .map(|b| u32::from_le_bytes(*b))
                    .unwrap_or(0);
                let frame = gfdi::build_time_response_frame(reference, local_utc_offset_secs());
                let (_, payload) = gfdi::decode_frame(&frame)?;
                self.send_gfdi(gfdi::MSG_RESPONSE, &payload).await?;
            }
            gfdi::MSG_SYSTEM_EVENT => {
                if let Some(ev) = gfdi::parse_system_event(&body) {
                    self.events.push(ev);
                }
                self.reply_status(gfdi::MSG_SYSTEM_EVENT, gfdi::STATUS_ACK).await?;
            }
            gfdi::MSG_CANCEL_TRANSFER => {
                if let Ok(c) = gfdi::parse_cancel_transfer(&body) {
                    self.cancels.push(c);
                }
                self.reply_status(gfdi::MSG_CANCEL_TRANSFER, gfdi::STATUS_ACK).await?;
            }
            gfdi::MSG_FILE_TRANSFER_DATA => {
                self.on_file_block(&body).await?;
            }
            gfdi::MSG_COMPRESSED_DATA => {
                self.on_compressed_block(&body).await?;
            }
            gfdi::MSG_PROTOBUF_REQUEST | gfdi::MSG_PROTOBUF_RESPONSE => {
                let frame = gfdi::parse_protobuf_frame(msg_type, &body)?;
                let mut ack = Vec::with_capacity(9);
                ack.extend_from_slice(&frame.request_id.to_le_bytes());
                ack.extend_from_slice(&frame.data_offset.to_le_bytes());
                ack.push(0); // chunkStatus OK
                ack.push(0); // statusCode OK
                self.reply_response(msg_type, gfdi::STATUS_ACK, &ack).await?;
            }
            other => {
                // 其余一律回 5000 ACK
                self.reply_status(other, gfdi::STATUS_ACK).await?;
            }
        }
        Ok(())
    }

    async fn reply_status(&mut self, ref_ty: u16, status: u8) -> Result<(), String> {
        let frame = gfdi::response_frame(ref_ty, status, &[]);
        let (_, payload) = gfdi::decode_frame(&frame)?;
        self.send_gfdi(gfdi::MSG_RESPONSE, &payload).await
    }

    /// 发一个 5000 响应：`data` 是 5000 的 data 部分（不含 ref/status）。
    async fn reply_response(&mut self, ref_ty: u16, status: u8, extra: &[u8]) -> Result<(), String> {
        let payload = gfdi::build_status_response(ref_ty, status, extra);
        self.send_gfdi(gfdi::MSG_RESPONSE, &payload).await
    }

    fn on_response(&mut self, body: &[u8]) {
        let Ok((ref_ty, status, data)) = gfdi::parse_status_response(body) else {
            return;
        };
        let resp = match ref_ty {
            gfdi::MSG_DOWNLOAD_REQUEST => Response::Download(gfdi::parse_download_response(data)),
            gfdi::MSG_FILTER => Response::Filter(gfdi::parse_filter_response(data).unwrap_or(false)),
            gfdi::MSG_FILE_TRANSFER_DATA => {
                if data.len() >= 4 {
                    let offset = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
                    Response::FileTransfer { status, offset }
                } else {
                    Response::Status { ref_type: ref_ty, status, data: data.to_vec() }
                }
            }
            gfdi::MSG_COMPRESSED_DATA => {
                let seq = data.first().copied().unwrap_or(0);
                let st = data.get(1).copied().unwrap_or(status);
                Response::Compressed { seq, status: st }
            }
            gfdi::MSG_SUPPORTED_FILE_TYPES_REQ => {
                Response::SupportedFileTypes(gfdi::parse_supported_file_types(data))
            }
            gfdi::MSG_SET_FILE_FLAG | gfdi::MSG_SYSTEM_EVENT | gfdi::MSG_DEVICE_INFORMATION => {
                Response::Status { ref_type: ref_ty, status, data: data.to_vec() }
            }
            _ => Response::Other { ref_type: ref_ty, status },
        };
        self.responses.push_back(resp);
    }

    async fn on_file_block(&mut self, body: &[u8]) -> Result<(), String> {
        // 设备→主机还是主机→设备？主机在下载时只收设备发来的 5004。
        let Some(rx) = self.file_rx.as_mut() else {
            self.reply_status(gfdi::MSG_FILE_TRANSFER_DATA, gfdi::STATUS_ERROR).await?;
            return Ok(());
        };
        let data = rx.feed_standard(body);
        let status = data[0];
        let extra = &data[1..];
        // 完成后不在此清除 file_rx：留给 wait_download 取走完整数据并复位状态。
        self.reply_response(gfdi::MSG_FILE_TRANSFER_DATA, status, extra).await?;
        Ok(())
    }

    async fn on_compressed_block(&mut self, body: &[u8]) -> Result<(), String> {
        let Some(rx) = self.compressed_rx.as_mut() else {
            self.reply_response(gfdi::MSG_COMPRESSED_DATA, gfdi::STATUS_ERROR, &[0, 1])
                .await?;
            return Ok(());
        };
        let ack = rx.feed(body);
        // 同上：完成状态由 wait_download 消费，避免 ACK 写完就把数据清掉
        self.reply_response(gfdi::MSG_COMPRESSED_DATA, gfdi::STATUS_ACK, &ack)
            .await?;
        Ok(())
    }

    /// 从响应队列里找第一个满足 `pred` 的响应（顺带丢弃前面的）。
    pub fn take_response(&mut self, pred: impl Fn(&Response) -> bool) -> Option<Response> {
        let idx = self.responses.iter().position(|r| pred(r))?;
        let r = self.responses.remove(idx);
        r
    }

    pub fn responses_mut(&mut self) -> &mut VecDeque<Response> {
        &mut self.responses
    }

    pub fn events(&self) -> &[(u8, u8)] {
        &self.events
    }

    pub fn cancels(&self) -> &[gfdi::CancelTransfer] {
        &self.cancels
    }

    pub fn pending_file(&self) -> Option<&FileReceiver> {
        self.file_rx.as_ref()
    }

    pub fn pending_compressed(&self) -> Option<&CompressedReceiver> {
        self.compressed_rx.as_ref()
    }

    pub fn current_file_index(&self) -> Option<u16> {
        self.current_file.as_ref().map(|c| c.file_index)
    }

    // ---- 握手 ---------------------------------------------------------

    /// 完整握手：`CLOSE_ALL_REQ` → 等 `CLOSE_ALL_RESP` → `REGISTER_ML(GFDI)` → 等 handle。
    pub async fn handshake(&mut self, timeout: Duration) -> Result<(), String> {
        self.send_control(&gfdi::close_all_request())
            .await
            .map_err(|e| format!("发送 CLOSE_ALL 失败: {e}"))?;
        let deadline = tokio::time::Instant::now() + timeout;
        let mut got_close_all = false;
        while tokio::time::Instant::now() < deadline && !got_close_all {
            let _ = self.poll_once(Duration::from_millis(200)).await;
            while let Some(c) = self.control.pop_front() {
                if matches!(c, ControlMessage::CloseAllResponse) {
                    got_close_all = true;
                }
            }
        }
        if !got_close_all {
            return Err(format!(
                "等待 CLOSE_ALL 响应超时（{} 秒）：设备可能仍被手机或其他客户端占用",
                timeout.as_secs()
            ));
        }
        self.register_service(gfdi::SERVICE_GFDI, false, timeout).await?;
        Ok(())
    }

    /// 注册一个服务并等待 handle；成功后若是 GFDI 记录 `gfdi_handle`。
    pub async fn register_service(
        &mut self,
        service: u16,
        reliable: bool,
        timeout: Duration,
    ) -> Result<u8, String> {
        self.send_control(&gfdi::register_ml_request(service, reliable))
            .await
            .map_err(|e| format!("发送 REGISTER_ML 失败: {e}"))?;
        let deadline = tokio::time::Instant::now() + timeout;
        let mut handle = None;
        while tokio::time::Instant::now() < deadline && handle.is_none() {
            let _ = self.poll_once(Duration::from_millis(200)).await;
            while let Some(c) = self.control.pop_front() {
                if let ControlMessage::RegisterResponse { service: s, status, handle: h } = c {
                    if s == service as i16 {
                        if status == 0 {
                            handle = Some(h);
                        } else {
                            return Err(format!("服务 {service} 注册被拒绝（status={status}）"));
                        }
                    }
                }
            }
        }
        let handle = handle.ok_or_else(|| format!("注册服务 {service} 超时"))?;
        if service == gfdi::SERVICE_GFDI {
            self.gfdi_handle = Some(handle);
        }
        Ok(handle)
    }

    // ---- 常用请求 -----------------------------------------------------

    /// 5002 DOWNLOAD_REQUEST：请求下载 `file_index`（从 0 开始，NEW）。
    pub async fn request_download(&mut self, file_index: u16, expected_size: usize) -> Result<(), String> {
        let req = gfdi::build_download_request(file_index, 0, gfdi::REQ_NEW, 0, 0, false);
        self.file_rx = Some(FileReceiver::new(expected_size));
        self.compressed_rx = None;
        self.current_file = Some(CurrentTransfer {
            file_index,
            expected_size,
            started: std::time::Instant::now(),
        });
        // 清掉旧的下载响应，避免误判
        self.responses.retain(|r| !matches!(r, Response::Download(_)));
        self.send_gfdi(gfdi::MSG_DOWNLOAD_REQUEST, &req).await
    }

    /// 请求下载目录（索引 0）；目录大小未知时用 64KB 上限接收。
    pub async fn request_directory(&mut self) -> Result<(), String> {
        self.request_download(gfdi::FILE_INDEX_DIRECTORY, 0).await
    }

    /// 继续下载（CONTINUE）——用于断点续传；暂支持从 0 重试。
    pub async fn request_download_continue(&mut self, file_index: u16, offset: u32, expected_size: usize) -> Result<(), String> {
        let req = gfdi::build_download_request(file_index, offset, gfdi::REQ_CONTINUE, 0, 0, false);
        self.file_rx = Some(FileReceiver::new(expected_size));
        self.compressed_rx = None;
        self.current_file = Some(CurrentTransfer {
            file_index,
            expected_size,
            started: std::time::Instant::now(),
        });
        self.send_gfdi(gfdi::MSG_DOWNLOAD_REQUEST, &req).await
    }

    /// 5007 FILTER。
    pub async fn set_filter(&mut self, filter: u8) -> Result<(), String> {
        self.send_gfdi(gfdi::MSG_FILTER, &gfdi::build_filter_request(filter)).await
    }

    /// 5031 SUPPORTED_FILE_TYPES_REQ。
    pub async fn request_supported_file_types(&mut self) -> Result<(), String> {
        self.send_gfdi(gfdi::MSG_SUPPORTED_FILE_TYPES_REQ, &gfdi::build_supported_file_types_request())
            .await
    }

    /// 5008 SET_FILE_FLAG（归档）。
    pub async fn set_file_flag(&mut self, file_index: u16, flag: u8) -> Result<(), String> {
        self.send_gfdi(
            gfdi::MSG_SET_FILE_FLAG,
            &gfdi::build_set_file_flag_request(file_index, flag),
        )
        .await
    }

    /// 5030 SYSTEM_EVENT（如 SYNC_COMPLETE）。
    pub async fn send_system_event(&mut self, event_type: u8, value: u8) -> Result<(), String> {
        self.send_gfdi(gfdi::MSG_SYSTEM_EVENT, &gfdi::build_system_event(event_type, value)).await
    }

    /// 5022 CANCEL 当前传输。
    pub async fn cancel_current(&mut self) -> Result<(), String> {
        let Some(cur) = self.current_file.take() else {
            return Ok(());
        };
        let completed = self.file_rx.as_ref().map(|r| r.data.len() as u32).unwrap_or(0);
        let _ = cur;
        self.file_rx = None;
        self.compressed_rx = None;
        let mut payload = Vec::with_capacity(7);
        payload.extend_from_slice(&0u16.to_le_bytes());
        payload.push(1);
        payload.extend_from_slice(&completed.to_le_bytes());
        self.send_gfdi(gfdi::MSG_CANCEL_TRANSFER, &payload).await
    }

    /// 发 5043 PROTOBUF_REQUEST（单帧；大消息暂不分片到 64KB 内）。
    pub async fn send_protobuf_request(&mut self, proto: &[u8]) -> Result<u16, String> {
        let id = self.next_request_id;
        self.next_request_id = self.next_request_id.wrapping_add(1).max(1);
        let payload = gfdi::build_protobuf_payload(id, 0, proto.len() as u32, proto);
        self.send_gfdi(gfdi::MSG_PROTOBUF_REQUEST, &payload).await?;
        Ok(id)
    }

    /// 在总超时内等待某个响应/状态；期间持续 poll。
    pub async fn wait_for<T>(
        &mut self,
        timeout: Duration,
        mut f: impl FnMut(&mut Self) -> Option<T>,
    ) -> Option<T> {
        if let Some(v) = f(self) {
            return Some(v);
        }
        let deadline = tokio::time::Instant::now() + timeout;
        while tokio::time::Instant::now() < deadline {
            let _ = self.poll_once(Duration::from_millis(50)).await;
            if let Some(v) = f(self) {
                return Some(v);
            }
        }
        f(self)
    }

    /// 等某个 GFDI 响应（5000），返回后从队列移除。
    pub async fn wait_response(
        &mut self,
        timeout: Duration,
        pred: impl Fn(&Response) -> bool,
    ) -> Option<Response> {
        self.wait_for(timeout, |link| link.take_response(|r| pred(r))).await
    }

    /// 等当前文件/压缩接收器完成，返回完整字节。
    pub async fn wait_download(&mut self, timeout: Duration) -> Result<Vec<u8>, String> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if let Some(rx) = &self.file_rx {
                let expected = self
                    .current_file
                    .as_ref()
                    .map(|c| c.expected_size)
                    .filter(|e| *e > 0)
                    .unwrap_or(rx.file_size);
                if expected > 0 && rx.data.len() >= expected {
                    let data = rx.data.clone();
                    self.file_rx = None;
                    self.current_file = None;
                    return Ok(data);
                }
            }
            if let Some(rx) = &self.compressed_rx {
                if rx.complete() {
                    let data = rx.data.clone();
                    self.compressed_rx = None;
                    self.current_file = None;
                    return Ok(data);
                }
            }
            if self.file_rx.is_none() && self.compressed_rx.is_none() {
                return match self.current_file.take() {
                    Some(cur) => Err(format!(
                        "文件 {} 传输未完成（收到 0 字节）",
                        cur.file_index
                    )),
                    None => Err("没有进行中的下载".to_string()),
                };
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(format!("等待文件下载超时（{} 秒）", timeout.as_secs()));
            }
            self.poll_once(Duration::from_millis(100)).await?;
        }
    }

    /// 等目录下载完成并返回目录数据（未知大小，用目录项计数/超时结束）。
    pub async fn wait_directory(&mut self, timeout: Duration) -> Result<Vec<u8>, String> {
        // 目录下载：收到 5002 响应里有 maxFileSize，但我们先拿到 FileReceiver 的 data_len 增长；
        // 由调用方（BleSession）用 DownloadResponse.max_file_size 设定期望值。
        self.wait_download(timeout).await
    }
}

/// 设备→主机 5000 响应里的 `data` 打包：设备信息应答要求整段（见 gfdi 文档）。
fn build_device_info_reply(info: &DeviceInformation) -> Vec<u8> {
    let full = gfdi::build_device_information_response(info, "GarminWong", "garminwong", "desktop");
    // build_device_information_response 已含 ref(5024)+status(0)；这里去掉前 3 字节（ref/status）
    if full.len() > 3 {
        full[3..].to_vec()
    } else {
        full
    }
}

fn local_utc_offset_secs() -> i32 {
    use chrono::Offset;
    chrono::Local::now().offset().fix().local_minus_utc()
}

/// poll_once 的占位返回类型（保留扩展）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Received {
    Data,
}

// ---------------------------------------------------------------------------
// 高层会话：握手 → 信息 → 目录 → 下载 → 归档
// ---------------------------------------------------------------------------

/// 一次 BLE 同步的选项。
#[derive(Debug, Clone)]
pub struct BleSyncOptions {
    /// 只下载这些 FIT_TYPE（如 `FIT_TYPE_4`）；空 = 默认（activity/monitor/sleep/hrv/...）
    pub fit_types: Vec<String>,
    /// 单文件最大字节（防止异常设备）
    pub max_file_bytes: usize,
    /// 单个文件下载超时
    pub download_timeout: Duration,
    /// 下载完是否发 5008 ARCHIVE 让设备释放空间（Gadgetbridge 默认行为）
    pub archive_after: bool,
}

impl Default for BleSyncOptions {
    fn default() -> Self {
        Self {
            fit_types: Vec::new(),
            max_file_bytes: 64 * 1024 * 1024,
            download_timeout: Duration::from_secs(120),
            archive_after: true,
        }
    }
}

/// BLE 同步产出：设备信息 + 下载到的 FIT 文件（内存）。
#[derive(Debug, Clone)]
pub struct BleDownloaded {
    pub device: DeviceInfo,
    pub file_name: String,
    pub fit_type: String,
    pub data_type: String,
    pub data: Vec<u8>,
}

/// 同步过程中的事件（界面用它画进度环、阶段条和日志）。
#[derive(Debug, Clone)]
pub enum BleEvent {
    /// 一句需要用户看见的提示（配对指引、诊断信息等）。
    ///
    /// 原来 `BleSession::progress()` 那套回调从来没接到界面上，
    /// 「目录共 N 项」「跳过某个文件」这类关键信息全被丢掉，
    /// 出问题时只能看到一句「0 个待下载文件」，没法判断是设备没文件还是我们没解析出来。
    Notice { text: String },
    /// 已连上设备（蓝牙名）
    Connected { name: String },
    /// 目录拉取完成
    Directory { total: usize },
    /// 准备下载第 index / total 个文件
    DownloadStart {
        name: String,
        index: usize,
        total: usize,
        size: u64,
    },
    DownloadDone {
        name: String,
        index: usize,
        total: usize,
        size: usize,
    },
    DownloadFailed {
        name: String,
        index: usize,
        total: usize,
        error: String,
    },
    /// 类型不匹配 / 文件过大等原因跳过
    Skipped { name: String, reason: String },
    /// 开始往 MQTT 发布（共 total 个文件）
    PublishStart { total: usize },
    /// 第 index / total 个文件发布完成
    Published {
        index: usize,
        total: usize,
        file: String,
        messages: usize,
    },
    /// 用户点了取消（当前文件下载完之后停止）
    Cancelled,
    Finished,
}

/// 事件回调：界面把事件塞进通道，主线程每帧取一次。
pub type EventSink = Arc<std::sync::Mutex<Box<dyn FnMut(BleEvent) + Send>>>;

/// 往事件回调里投一条；回调没装或已中毒都当没发生（界面掉了不该影响同步）。
pub fn emit_event(sink: &EventSink, event: BleEvent) {
    if let Ok(mut cb) = sink.lock() {
        cb(event);
    }
}

/// 默认同步的 FIT 类型（与 Gadgetbridge FILE_TYPES_TO_PROCESS 对齐）。
pub const DEFAULT_FIT_SUBTYPES: &[u8] = &[4, 32, 44, 49, 68, 73];

impl BleSyncOptions {
    fn wants(&self, entry: &DirectoryEntry) -> bool {
        if entry.data_type != 128 {
            return false;
        }
        if self.fit_types.is_empty() {
            return DEFAULT_FIT_SUBTYPES.contains(&entry.sub_type);
        }
        let label = format!("FIT_TYPE_{}", entry.sub_type);
        self.fit_types.iter().any(|t| t.eq_ignore_ascii_case(&label) || t.eq_ignore_ascii_case(&entry.file_type_label()))
    }
}

impl DirectoryEntry {
    /// `FIT_TYPE_x` 形式的类型名（用于过滤与发布 payload）。
    pub fn file_type_label(&self) -> String {
        format!("FIT_TYPE_{}", self.sub_type)
    }
}

/// BLE 会话：把「连接后的握手→设备信息→目录→逐文件下载」串起来。
pub struct BleSession {
    pub link: BleLink,
    pub options: BleSyncOptions,
    /// 设备信息（握手后从 5024 或兜底默认得到）
    pub info: DeviceInformation,
    pub directory: Vec<DirectoryEntry>,
    pub supported_types: Vec<gfdi::SupportedFileType>,
    /// 进度回调（下载了哪个文件）
    pub on_progress: Option<Box<dyn FnMut(&str) + Send>>,
    /// 结构化事件回调（界面进度）
    pub on_event: Option<EventSink>,
    /// 取消标志：置 true 后，当前文件下载完就停止（BLE 的等待无法中途打断）。
    pub cancel_flag: Option<Arc<std::sync::atomic::AtomicBool>>,
}

impl BleSession {
    pub fn new(link: BleLink, options: BleSyncOptions) -> Self {
        Self {
            link,
            options,
            info: DeviceInformation {
                protocol_version: 0,
                product_number: 0,
                unit_number: 0,
                software_version: 0,
                max_packet_size: 0,
                bluetooth_name: String::new(),
                device_name: String::new(),
                device_model: String::new(),
            },
            directory: Vec::new(),
            supported_types: Vec::new(),
            on_progress: None,
            on_event: None,
            cancel_flag: None,
        }
    }

    fn progress(&mut self, msg: &str) {
        if let Some(cb) = self.on_progress.as_mut() {
            cb(msg);
        }
        // 同时走结构化事件：界面上 `on_progress` 一直没接线，
        // 「目录共 N 项」这类信息以前是直接丢掉的，排查时等于瞎子。
        self.emit(BleEvent::Notice {
            text: msg.to_string(),
        });
    }

    fn emit(&self, event: BleEvent) {
        if let Some(sink) = &self.on_event {
            emit_event(sink, event);
        }
    }

    /// 用户是否已经点了取消。
    pub fn cancelled(&self) -> bool {
        self.cancel_flag
            .as_ref()
            .is_some_and(|f| f.load(std::sync::atomic::Ordering::SeqCst))
    }

    /// 握手 + 拉取 5031 支持类型（不阻塞）。
    pub async fn start(&mut self, timeout: Duration) -> Result<(), String> {
        self.link.handshake(timeout).await?;
        // 发 5031，并在等待期间收集 5024/5052 等
        let _ = self.link.request_supported_file_types().await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline {
            let _ = self.link.poll_once(Duration::from_millis(100)).await;
            if let Some(Response::SupportedFileTypes(_)) = self
                .link
                .responses_mut()
                .iter()
                .find(|r| matches!(r, Response::SupportedFileTypes(_)))
            {
                break;
            }
            if self.link.device_info.is_some() {
                // 设备信息通常紧接着来；不强求，继续等满一些短时间
            }
        }
        if let Some(Response::SupportedFileTypes(res)) = self
            .link
            .take_response(|r| matches!(r, Response::SupportedFileTypes(_)))
        {
            self.supported_types = res.unwrap_or_else(|_| gfdi::fallback_file_types());
        } else {
            self.supported_types = gfdi::fallback_file_types();
        }
        if let Some(info) = self.link.device_info.clone() {
            self.info = info;
        }
        Ok(())
    }

    /// 设备信息（用于生成 DeviceInfo）。若设备未推送 5024，用蓝牙名/默认值。
    pub fn device_info(&self) -> DeviceInfo {
        let serial = {
            let s = self.info.serial();
            if s.is_empty() || s == "0" {
                // 兜底：用蓝牙名（不含空格）
                let n: String = self
                    .link
                    .transport()
                    .name()
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .collect();
                if n.is_empty() { "ble-device".to_string() } else { n }
            } else {
                s
            }
        };
        let model = if !self.info.device_model.is_empty() {
            self.info.device_model.clone()
        } else if !self.info.device_name.is_empty() {
            self.info.device_name.clone()
        } else {
            self.link.transport().name()
        };
        let firmware = if self.info.software_version != 0 {
            self.info.firmware()
        } else {
            String::new()
        };
        DeviceInfo {
            serial,
            model,
            firmware,
            source: "ble".to_string(),
        }
    }

    /// 拉取并解析目录（索引 0）。
    pub async fn fetch_directory(&mut self, timeout: Duration) -> Result<Vec<DirectoryEntry>, String> {
        let _ = self.link.set_filter(gfdi::FILTER_DEFAULT).await;
        let _ = self.link.poll_once(Duration::from_millis(150)).await;
        self.link.request_directory().await?;
        // 等 5002 响应拿到 max_file_size
        let resp = self
            .link
            .wait_response(timeout, |r| matches!(r, Response::Download(_)))
            .await
            .ok_or_else(|| "等待目录下载响应超时".to_string())?;
        let (max_file_size, status) = match resp {
            Response::Download(Ok(d)) => {
                if let Some(cur) = self.link.current_file_mut() {
                    cur.expected_size = d.max_file_size as usize;
                }
                if let Some(rx) = self.link.file_rx.as_mut() {
                    rx.file_size = d.max_file_size as usize;
                }
                (d.max_file_size as usize, d.status)
            }
            Response::Download(Err(e)) => return Err(e),
            _ => (0, 0),
        };
        self.progress(&format!(
            "目录下载响应：status={status} · 设备报告的目录大小 = {max_file_size} 字节"
        ));
        if max_file_size == 0 {
            // 不能直接当成「没有文件」。Forerunner 955 这类设备在 5002 里
            // 不填 max_file_size，但目录数据照样发过来 ——
            // 原来这里 return Ok(vec![])，界面就报「没有新文件需要同步」，
            // 是个**假成功**：用户以为同步完了，其实一个文件都没读到。
            self.progress(
                "设备没报告目录大小（Forerunner 系列常见），仍尝试读取目录；\
                 如果最终是 0 项，说明目录解析没成功，不是设备上没文件",
            );
            return self.read_directory_without_size(timeout).await;
        }
        let data = self.link.wait_download(timeout).await?;
        let entries = gfdi::parse_directory(&data);
        self.progress(&format!(
            "目录原始数据 {} 字节，解析出 {} 项",
            data.len(),
            entries.len()
        ));
        self.directory = entries.clone();
        Ok(entries)
    }

    /// `max_file_size` 未知时的兜底：靠「一段时间没有新数据」判断目录传完了。
    ///
    /// `FileReceiver` / `CompressedReceiver` 的 `complete()` 都要求 `file_size > 0`，
    /// 大小未知时永远不会满足 —— 只能自己盯着「不再有新块到达」。
    /// 空闲 1.5 秒就收工，把已经收到的部分当结果（解析出几项就是几项）。
    async fn read_directory_without_size(&mut self, timeout: Duration) -> Result<Vec<DirectoryEntry>, String> {
        let idle = Duration::from_millis(1500);
        let deadline = tokio::time::Instant::now() + timeout;
        let mut last_len = 0usize;
        let mut last_change = tokio::time::Instant::now();
        loop {
            self.link.poll_once(Duration::from_millis(100)).await?;
            let len = self.received_len();
            if len != last_len {
                last_len = len;
                last_change = tokio::time::Instant::now();
            } else if last_len > 0 && last_change.elapsed() >= idle {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                if last_len == 0 {
                    return Err("设备没有报告目录大小，而且一直没收到目录数据".to_string());
                }
                break;
            }
        }
        let data = self.take_received();
        let entries = gfdi::parse_directory(&data);
        self.progress(&format!(
            "目录原始数据 {} 字节（大小未知，靠空闲判断收口），解析出 {} 项",
            data.len(),
            entries.len()
        ));
        self.directory = entries.clone();
        Ok(entries)
    }

    /// 已收到的目录字节数（标准块 / 压缩块两条路都算）。
    fn received_len(&self) -> usize {
        let a = self.link.file_rx.as_ref().map(|r| r.data.len()).unwrap_or(0);
        let b = self.link.compressed_rx.as_ref().map(|r| r.data.len()).unwrap_or(0);
        a.max(b)
    }

    /// 取走已收到的目录数据并清掉接收器。
    fn take_received(&mut self) -> Vec<u8> {
        if let Some(rx) = self.link.compressed_rx.take() {
            if !rx.data.is_empty() {
                self.link.file_rx = None;
                self.link.current_file = None;
                return rx.data;
            }
        }
        if let Some(rx) = self.link.file_rx.take() {
            self.link.current_file = None;
            return rx.data;
        }
        Vec::new()
    }

    /// 完整同步：返回所有下载的 FIT 文件。
    ///
    /// `timeout` 传 `Duration::ZERO` 时用 [`BleSyncOptions::download_timeout`]。
    pub async fn sync_all(&mut self, timeout: Duration) -> Result<Vec<BleDownloaded>, String> {
        let timeout = if timeout.is_zero() {
            self.options.download_timeout
        } else {
            timeout
        };
        let name = self.link.transport().name();
        self.emit(BleEvent::Connected { name });
        self.start(timeout).await?;
        let dir = self.fetch_directory(timeout).await?;
        self.progress(&format!("目录共 {} 项", dir.len()));
        // 先数一遍要下载几个：进度环需要总数
        let total = dir
            .iter()
            .filter(|e| e.is_fit() && self.options.wants(e))
            .count();
        if total == 0 {
            // 目录有内容但一个都不匹配，跟目录本来就是空的，是两件完全不同的事。
            // 前者是我们的类型白名单不认这台设备的子类型，后者多半是协议没走通 ——
            // 两种情况都不能让用户以为「设备上没文件」。
            if dir.is_empty() {
                self.progress(
                    "目录 0 项：设备没有返回任何文件条目。\
                     如果这台设备确实有运动记录，那是协议没走通（不是「没有新文件」）",
                );
            } else {
                let kinds: Vec<String> = dir
                    .iter()
                    .map(|e| format!("{}#{}({}B)", e.file_name(), e.sub_type, e.file_size))
                    .take(8)
                    .collect();
                self.progress(&format!(
                    "目录有 {} 项但一个都不在白名单里（已跳过）：{}",
                    dir.len(),
                    kinds.join("、")
                ));
            }
        }
        self.emit(BleEvent::Directory { total });
        let device = self.device_info();
        let mut out = Vec::new();
        let mut index = 0usize;
        for entry in dir {
            if !entry.is_fit() || !self.options.wants(&entry) {
                continue;
            }
            if entry.file_size as usize > self.options.max_file_bytes {
                self.progress(&format!(
                    "跳过 {}（{} 字节超过上限）",
                    entry.file_name(),
                    entry.file_size
                ));
                self.emit(BleEvent::Skipped {
                    name: entry.file_name(),
                    reason: format!("{} 字节超过上限", entry.file_size),
                });
                continue;
            }
            if self.cancelled() {
                self.progress("已取消：停止继续下载");
                self.emit(BleEvent::Cancelled);
                break;
            }
            index += 1;
            let name = entry.file_name();
            self.progress(&format!("下载 {name}（{} 字节）", entry.file_size));
            self.emit(BleEvent::DownloadStart {
                name: name.clone(),
                index,
                total,
                size: entry.file_size as u64,
            });
            match self.download_entry(&entry, timeout).await {
                Ok(data) => {
                    let fit_type = entry.file_type_label();
                    let size = data.len();
                    out.push(BleDownloaded {
                        device: device.clone(),
                        file_name: name.clone(),
                        fit_type: fit_type.clone(),
                        data_type: fit_type_data_type(&fit_type),
                        data,
                    });
                    self.emit(BleEvent::DownloadDone {
                        name: name.clone(),
                        index,
                        total,
                        size,
                    });
                    if self.options.archive_after {
                        let _ = self.link.set_file_flag(entry.file_index, gfdi::FILE_FLAG_ARCHIVE).await;
                        let _ = self.link.poll_once(Duration::from_millis(100)).await;
                    }
                }
                Err(e) => {
                    self.progress(&format!("下载 {name} 失败: {e}"));
                    self.emit(BleEvent::DownloadFailed {
                        name: name.clone(),
                        index,
                        total,
                        error: e.clone(),
                    });
                    let _ = self.link.cancel_current().await;
                }
            }
        }
        let _ = self
            .link
            .send_system_event(gfdi::EVENT_SYNC_COMPLETE, 0)
            .await;
        self.emit(BleEvent::Finished);
        Ok(out)
    }

    /// 下载单个目录项：发 5002 → 等响应 → 收 5004/5054 块 → 返回字节。
    pub async fn download_entry(&mut self, entry: &DirectoryEntry, timeout: Duration) -> Result<Vec<u8>, String> {
        self.link.request_download(entry.file_index, entry.file_size as usize).await?;
        let resp = self
            .link
            .wait_response(timeout, |r| matches!(r, Response::Download(_)))
            .await
            .ok_or_else(|| "等待下载请求响应超时".to_string())?;
        let expected = match resp {
            Response::Download(Ok(d)) => d.max_file_size as usize,
            Response::Download(Err(e)) => return Err(e),
            _ => 0,
        };
        let expected = if expected == 0 { entry.file_size as usize } else { expected };
        if let Some(cur) = self.link.current_file_mut() {
            cur.expected_size = expected;
        }
        if let Some(rx) = self.link.file_rx.as_mut() {
            rx.file_size = expected;
        }
        if expected == 0 {
            return Ok(Vec::new());
        }
        let data = self.link.wait_download(timeout).await?;
        if data.len() != expected {
            return Err(format!("文件大小不符: 期望 {expected}，收到 {}", data.len()));
        }
        Ok(data)
    }

}

impl BleLink {
    fn current_file_mut(&mut self) -> Option<&mut CurrentTransfer> {
        self.current_file.as_mut()
    }
}

/// A tiny helper to build a MockDevice suitable for tests / `--mock` demo.
pub fn mock_device() -> gfdi::MockDevice {
    let info = DeviceInformation {
        protocol_version: 150,
        product_number: 3277,
        unit_number: 3883393071,
        software_version: 1920,
        max_packet_size: 4096,
        bluetooth_name: "Garmin fenix 7".to_string(),
        device_name: "fenix7".to_string(),
        device_model: "fenix 7".to_string(),
    };
    let mut files = Vec::new();
    for (i, (sub, name)) in [(4u8, "ACTIVITY"), (49, "SLEEP"), (68, "HRV_STATUS")]
        .iter()
        .enumerate()
    {
        let entry = DirectoryEntry {
            file_index: (i + 1) as u16,
            data_type: 128,
            sub_type: *sub,
            file_number: (i + 1) as u16,
            specific_flags: 0,
            file_flags: 0,
            file_size: 0,
            file_date: 1_100_000_000 + i as u32 * 86400,
        };
        let _ = name;
        let mut data = vec![0u8; 300];
        data[0] = 14;
        data[8..12].copy_from_slice(b".FIT");
        data[12..14].copy_from_slice(b"\0\0");
        let _ = sub;
        files.push(gfdi::MockFile {
            entry: DirectoryEntry { file_size: data.len() as u32, ..entry },
            data,
        });
    }
    gfdi::MockDevice::new(info, files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn garmin_names_are_recognised() {
        for name in [
            "fenix 7",
            "Forerunner 265",
            "Vívosmart 5",
            "Smart5",
            "eTrex SOLAR",
            "Edge 540",
            "inReach Mini 2",
            "GARMIN-ABC123",
        ] {
            assert!(looks_like_garmin(name), "{name} 应该被判成佳明");
        }
        for name in ["RaceBox Mini S 2254300997", "JBL T280TWS X2", "方糖(D5:79)"] {
            assert!(!looks_like_garmin(name), "{name} 不该被判成佳明");
        }
    }

    #[test]
    fn garmin_service_uuid_is_recognised() {
        let uuid = garmin_uuid(0x2810);
        assert!(uuid_is_garmin(&uuid));
        assert!(!uuid_is_garmin(&uuid::Uuid::parse_str("0000180d-0000-1000-8000-00805f9b34fb").unwrap()));
    }

    #[test]
    fn garmin_detected_without_a_name() {
        // eTrex 这类手持机广播里常常不带 local name，只带私有服务 UUID
        let services = vec![garmin_uuid(0x2810)];
        assert!(is_garmin_adv("", &services, &std::collections::HashMap::new()));

        // 只有 manufacturer data（company id 0x0087）也算
        let mut mfr = std::collections::HashMap::new();
        mfr.insert(GARMIN_COMPANY_ID, vec![0x01, 0x02, 0x03]);
        assert!(is_garmin_adv("", &[], &mfr));

        // 三者都没有 → 不是佳明
        assert!(!is_garmin_adv("", &[], &std::collections::HashMap::new()));
    }

    /// 把「佳明的 company id 到底是几」钉死在测试里。
    ///
    /// 之前把 `0x000d`（Texas Instruments）当成了佳明，扫描结果里那两台
    /// 「（未广播名称）厂商数据 0x0087（2 字节）」的佳明设备被全程标成
    /// 「非佳明 · 读不到」，而且现有测试用的是常量本身，怎么跑都是绿的。
    /// 所以这里必须写死字面值。
    #[test]
    fn garmin_company_id_is_0x0087_not_texas_instruments() {
        assert_eq!(GARMIN_COMPANY_ID, 0x0087, "佳明的 SIG company id 是 0x0087");
        assert_eq!(company_name(0x0087), Some("Garmin"));
        assert_eq!(company_name(0x000d), Some("Texas Instruments"));

        // 真机广播快照（2 字节，只有 company id，没有额外 payload）
        let mut garmin_adv = std::collections::HashMap::new();
        garmin_adv.insert(0x0087u16, vec![0x87, 0x00]);
        assert!(is_garmin_adv("", &[], &garmin_adv), "0x0087 必须判成佳明");

        // 反例：德州仪器的厂商数据不能被当成佳明
        let mut ti_adv = std::collections::HashMap::new();
        ti_adv.insert(0x000du16, vec![0x0d, 0x00]);
        assert!(!is_garmin_adv("", &[], &ti_adv), "0x000d 是德州仪器，不是佳明");

        // 苹果（iPhone / 手表外设常用）也不能误判
        let mut apple_adv = std::collections::HashMap::new();
        apple_adv.insert(0x004cu16, vec![0x4c, 0x00, 0x02]);
        assert!(!is_garmin_adv("", &[], &apple_adv), "0x004c 是 Apple，不是佳明");
    }

    /// 扫描结果里要能直接看出厂商名，不然用户只能对着 0x0087 猜。
    #[test]
    fn detail_shows_company_name() {
        let mut sig = AdvSignals {
            rssi: Some(-51),
            ..AdvSignals::default()
        };
        sig.manufacturer.insert(0x0087, vec![0x87, 0x00]);
        assert!(sig.detail().contains("Garmin"), "{}", sig.detail());
        assert!(sig.is_garmin());

        let mut ti = AdvSignals::default();
        ti.manufacturer.insert(0x000d, vec![0x0d, 0x00]);
        assert!(ti.detail().contains("Texas Instruments"), "{}", ti.detail());
        assert!(!ti.is_garmin());
    }

    #[tokio::test]
    async fn handshake_directory_download_mock_device() {
        let dev = mock_device();
        let transport: Arc<dyn BleTransport> = Arc::new(MockTransport::new(dev));
        let mut link = BleLink::new(transport).await;
        link.handshake(Duration::from_secs(3)).await.expect("handshake");
        assert!(link.gfdi_handle().is_some());

        // 5031 支持类型
        link.request_supported_file_types().await.unwrap();
        let resp = link
            .wait_response(Duration::from_secs(3), |r| matches!(r, Response::SupportedFileTypes(_)))
            .await
            .expect("supported types response");
        match resp {
            Response::SupportedFileTypes(Ok(types)) => {
                assert!(types.iter().any(|t| t.name == "FIT_TYPE_4"));
            }
            other => panic!("unexpected: {other:?}"),
        }

        // 目录
        let mut session = BleSession::new(link, BleSyncOptions::default());
        let dir = session.fetch_directory(Duration::from_secs(3)).await.expect("directory");
        assert_eq!(dir.len(), 3);
        assert_eq!(dir[0].sub_type, 4);

        // 下载第一个文件
        let data = session
            .download_entry(&dir[0], Duration::from_secs(3))
            .await
            .expect("download");
        assert_eq!(data.len(), 300);
        assert_eq!(&data[8..12], b".FIT");
    }

    #[tokio::test]
    async fn low_mtu_fragments_survive() {
        let dev = mock_device().with_low_mtu();
        let transport: Arc<dyn BleTransport> = Arc::new(MockTransport::new(dev));
        let mut link = BleLink::new(transport).await;
        assert_eq!(link.max_write(), 20);
        link.handshake(Duration::from_secs(3)).await.expect("handshake");
        let mut session = BleSession::new(link, BleSyncOptions::default());
        let dir = session.fetch_directory(Duration::from_secs(5)).await.expect("directory");
        assert_eq!(dir.len(), 3);
        let data = session.download_entry(&dir[1], Duration::from_secs(5)).await.expect("download");
        assert_eq!(data.len(), 300);
    }

    #[tokio::test]
    async fn sync_all_returns_files_and_archives() {
        let dev = mock_device();
        let transport: Arc<dyn BleTransport> = Arc::new(MockTransport::new(dev));
        let link = BleLink::new(transport).await;
        let mut session = BleSession::new(link, BleSyncOptions::default());
        let files = session.sync_all(Duration::from_secs(5)).await.expect("sync_all");
        assert_eq!(files.len(), 3); // 4（活动）/49（睡眠）/68（HRV）均在默认类型中
        assert_eq!(files[0].fit_type, "FIT_TYPE_4");
        assert_eq!(files[1].fit_type, "FIT_TYPE_49");
        assert_eq!(files[2].fit_type, "FIT_TYPE_68");
        assert_eq!(files[0].device.source, "ble");
        assert_eq!(files[0].device.serial, "3883393071");
    }

    /// 目录条数、配对指引这类提示必须真的送到界面上。
    ///
    /// `BleSession::progress()` 的回调以前从没接线，`on_event` 也没发过任何
    /// 「目录共 N 项」，于是「设备目录里有 0 个待下载文件」是唯一能看到的信息 ——
    /// 分不清是设备上没文件、类型白名单不认，还是目录根本没解析出来。
    #[tokio::test]
    async fn progress_reaches_the_event_sink() {
        let dev = mock_device();
        let transport: Arc<dyn BleTransport> = Arc::new(MockTransport::new(dev));
        let link = BleLink::new(transport).await;
        let mut session = BleSession::new(link, BleSyncOptions::default());

        let seen: Arc<std::sync::Mutex<Vec<BleEvent>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        session.on_event = Some(Arc::new(std::sync::Mutex::new(Box::new(
            move |ev: BleEvent| {
                if let Ok(mut v) = seen2.lock() {
                    v.push(ev);
                }
            },
        ))));

        session
            .sync_all(Duration::from_secs(5))
            .await
            .expect("sync_all");

        let events = seen.lock().unwrap();
        let notices: Vec<&str> = events
            .iter()
            .filter_map(|e| match e {
                BleEvent::Notice { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert!(
            notices.iter().any(|n| n.contains("目录共")),
            "目录条数必须作为 Notice 送到界面，实际收到: {notices:?}"
        );
        assert!(
            notices.iter().any(|n| n.contains("目录原始数据")),
            "原始字节数也要能看到，实际收到: {notices:?}"
        );
    }
}
