# GarminWong 桌面客户端：设备直连 → MQTT 实现方案

> 目标：新增一个 Rust 桌面客户端，参考 `racewong` 的工程形态（egui + tokio + BLE + MQTT + spool + 托盘），
> 直接从佳明设备抽取 FIT 原始数据，只通过 MQTT 发布；**不登录 Garmin Connect、不上传 Garmin Connect、不写数据库**。
> 消费端由用户自行实现。
>
> 调研日期：2026-12-26

---

## 一、先给结论

1. **数据源不要把 BLE 当唯一路径**。本机 Garmin Express 缓存显示现有设备是 Forerunner 910XT（USB 大容量存储同步，
   无 BLE），缓存目录里已有大量 `FIT_TYPE_4`（活动）等 FIT 文件。对这类设备，**USB 大容量存储 / Garmin Express
   本地缓存是零逆向、当天就能跑通的路径**；BLE 直连只面向新款手表。
2. **客户端只做三件事：发现设备 → 取 FIT 文件 → 发布 MQTT**。FIT 解析是公开协议（Garmin FIT SDK），
   不需要反编译；反编译 Garmin Connect 的价值集中在 **BLE 协议（老机型 GFDI/MLR、新机型 protobuf 文件同步）**。
3. **MQTT 建议发布原始 FIT 分片 + 清单，再可选发布归一化 JSON**。原始 FIT 是 source of truth，消费端可以自己解析，
   不会因为客户端字段映射漏掉数据；归一化 JSON 只是方便直接入库。
4. **不擦除设备文件**。Garmin 没有 RaceBox 那种"同步后清空内存"的语义，设备空间由固件自己管理；
   客户端只记录本地已同步索引，绝不删除设备上的 FIT。
5. **APK 与反编译已完成第一轮**：已通过 APKPure API 下载 Garmin Connect 5.31.1（`/tmp/garmin-connect/base.apk`），
   配好 JDK 21 / JADX CLI / adb；rea 7.2.0 的 JADX 集成在本机因 macOS 进程基线检查不可用而未能跑通，改用 JADX CLI 单类反编译。
   已确认旧机型 GFDI 文件传输的完整报文格式（5007/5031/5002/5004/5054/5008），详见 `doc/garmin-ble-protocol.md`；
   新机型 protobuf 的 `DataTransferService` 已定位，`FileSyncService` 仍需真机抓包确认。

---

## 二、本机实测发现（影响优先级）

| 发现 | 证据 | 对方案的影响 |
| --- | --- | --- |
| 本机有 3 台 Forerunner 910XT 的 Garmin Express 记录 | `~/Library/Application Support/Garmin/Express/RegisteredDevices/*/GarminDevice.xml` 中 `<Description>Forerunner 910XT</Description>` | 现有设备是 USB 同步，不是 BLE |
| 910XT 走 `MassStorageMode`，数据类型和路径由设备自己声明 | `GarminDevice.xml` 中 `FIT_TYPE_4 → Activities/FIT`、`FIT_TYPE_9 → Weight/FIT` 等 | 可以直接读 `GarminDevice.xml` 得到机型、序列号、固件和 FIT 目录，不用猜 |
| Garmin Express 会把 FIT 缓存到本地 | `~/Library/Application Support/Garmin/GarminConnect/<型号-序列号>/Upload/FIT_TYPE_4/*.fit`，共约 11 MB | 可作为 **P0 测试源 / 快速 MVP**：监听该目录即可把历史与新增 FIT 发 MQTT，完全不需要设备在场 |
| 本机 Garmin Express 8.0.1.0 已安装 | `/Applications/Garmin Express.app` | 可作为 USB 同步行为的参照实现；它不是 Garmin Connect，不用于 BLE |
| `rea` 7.2.0 已装，但内建 JADX 集成在本机不可用 | `rea doctor` 报 `baseline_unavailable`（macOS 进程所有权基线检查失败）；JADX CLI 1.5.1 可正常单类反编译 | 协议确认改用 JADX CLI；rea 仍可用于静态扫描/后续修复 |
| Garmin Connect 5.31.1 APK 已下载 | `/tmp/garmin-connect/garmin-connect.xapk` → `base.apk`（APKPure 内部 API） | 已完成第一轮反编译，见 `doc/garmin-ble-protocol.md` |
| `adb` 已安装（37.0.3），当前无设备连接 | `adb devices` 为空 | 后续可真机调试/抓包，需用户连一台已装 Garmin Connect 的安卓机 |

> 说明：如果后续换新款手表（Forerunner 245/255/265、Venu、Fenix、Edge 等），才需要 BLE 或 MTP 通道。
> 方案把"数据源"做成可插拔的，USB 先跑通，BLE 按机型逐步补。

---

## 三、总体架构

```
┌──────────────────────────────┐
│ UI（egui/eframe，同 racewong）│  设备卡片 / 同步进度 / 日志抽屉 / 设置页 / 托盘
└──────────────┬───────────────┘
               │ UiEvent / 命令
┌──────────────▼───────────────┐
│ worker 状态机                 │  通道自检 → 发现设备 → 枚举文件 → 下载 → 解析 → 发布 → 记账
│ 取消检查点 / 重试 / 失败转 spool │
└──────┬───────────────┬───────┘
       │               │
┌──────▼─────────┐ ┌───▼─────────────────────────────┐
│ Source（可插拔）│ │ Sink：MqttSink + Spool            │
│ 1. MassStorage │ │  - QoS 1，等 PUBACK 才算成功       │
│ 2. ExpressCache│ │  - 单包 ≤ broker 限制（实测 10KB）  │
│ 3. BleGfdi     │ │  - 失败写本地 outbox，启动重放      │
│ 4. BleNewProto │ └──────────────────────────────────┘
│ 5. Mtp         │
└──────┬─────────┘
       │ 产出 FitFile { device, data_type, file_name, bytes, sha256 }
┌──────▼─────────┐
│ fit 解析 / 归一化│  activity / monitoring / sleep / hrv / weight …
└──────┬─────────┘
       │
┌──────▼─────────┐
│ 本地索引 SQLite  │  files(serial, file_key, sha256, type, status, synced_at)
└────────────────┘
```

与 racewong 的对应关系：

| racewong | 本项目 |
| --- | --- |
| `ble.rs` 扫描/连接 RaceBox | `source/` 多来源：USB 大容量存储 / Express 缓存 / BLE |
| `protocol.rs` RaceBox 帧 + 80 字节记录 | `fit/` FIT 解析；`ble/gfdi.rs` Garmin GFDI 帧 + MLR |
| `sink/mqtt.rs` RBX2 组帧、PUBACK | `sink/mqtt.rs` JSON 清单 + 分片，QoS 1 + PUBACK |
| `sink/spool.rs` 失败缓存 | 同思路，用 SQLite outbox + 原始 FIT 文件 |
| `worker.rs` 状态机、取消 | 同结构，去掉擦除阶段，增加"文件枚举 / 去重" |
| `ui.rs` / `i18n` / `tray.rs` / `updater.rs` | 直接复用工程模式 |
| 同步前通道自检 | 保留：先等 MQTT CONNACK，不通不碰设备 |
| 上传成功后擦除设备 | **删除**：Garmin 不擦除，绝不删设备文件 |

---

## 四、数据源方案

### 4.1 P0：USB 大容量存储（MassStorage）

适用：Forerunner 910XT、老 Forerunner、部分 Edge 码表等。设备插 USB 后挂载为磁盘，根目录有 `GARMIN/`。

流程：

1. 枚举挂载点（macOS `/Volumes/*`、Linux `/media/*` `/run/media/*`、Windows 盘符），找 `GARMIN/GarminDevice.xml`。
2. 解析 `GarminDevice.xml`：
   - `<Model><PartNumber>`、`<SoftwareVersion>`、`<Description>` → 机型/固件；
   - `<Id>` → 设备序列号（MQTT topic 用）；
   - `<MassStorageMode><DataType>` → `FIT_TYPE_x` 对应的 `<Location><Path>` 和 `<FileExtension>`。
3. 只取输出方向（`OutputFromUnit`）且类型在允许列表里的 FIT 文件（默认活动 + 健康监测；体重/设置等可配置）。
4. 按文件大小 + mtime + 内容 sha256 与本地索引比对，跳过已同步。
5. 复制到本地 staging 目录，读完整文件后校验 FIT header/CRC，再交给发布层。
6. **不删除、不修改设备文件**；可选"同步完成后在本地标记已读"，不写回设备。

优点：零逆向、速度快（几 MB/s）、离线可用、跨平台逻辑简单。
注意：新版手表插 USB 后多是 **MTP** 而不是大容量存储，macOS 原生不挂载 MTP，需要 libmtp（P2）。

### 4.2 P0（可选，强烈建议先做）：Garmin Express 本地缓存源

适用：已经用 Garmin Express 同步过的机器；也是开发期最好的测试数据源。

- 目录：`<OS 用户数据目录>/Garmin/GarminConnect/<型号-序列号>/Upload/FIT_TYPE_*/`。
  - macOS：`~/Library/Application Support/Garmin/GarminConnect/`
  - Windows：`%LOCALAPPDATA%\Garmin\GarminConnect\`（以实际为准）
- 监听目录变化（`notify` crate）或定时扫描；新文件出现 → 按上面的发布流程走。
- 这只是"旁路导入"，不依赖 Garmin Express 进程；用户没装 Garmin Express 时自动隐藏该来源。
- 风险：Garmin Express 升级可能改目录结构；因此只作为可选来源，不替代 USB/BLE。

### 4.3 P1：BLE 直连（Garmin Connect 同款路径）

适用：支持 BLE 同步的新款手表。设备同一时间只接受一个主机连接，**同步前需要关闭手机上的 Garmin Connect / 蓝牙**，
这一点要在 UI 上明确提示（与 RaceBox 体验不同）。

协议分两代，按设备能力自动选择：

**A. 老机型：GFDI over Multi-Link（ML/MLR）**

- GATT：Multi-Link 服务 `6A4E2800-667B-11E3-949A-0800200C9A66`，写特征 `6a4e282x`，读/通知特征 `6a4e281x`
  （x = 队列号，常见 0–2；新设备有 3–4）。
- 控制层：13 字节 ML 控制帧 `0x00 | type(u8) | client_id(u64 LE) | short(u16 LE) | tail(u8)`，`client_id = 2`；`CLOSE_ALL_REQ(5)` → `REGISTER_REQ(0, service=1 GFDI, reliable)`，服务代码 `1 = GFDI`、`4 = REGISTRATION`、`22 = KEEP_ALIVE`。
- 可靠传输：MLR 路由字节（设备→主机 `b & 0x80 != 0` 时 `handle = (b & 0x70) >> 4`；主机→设备 `[handle] + payload`），每通知一个完整 MLR 包，主机写按 `mtu - 3`（至少 20）切分。
- GFDI 帧：`size(u16 LE，含整帧) | type(u16) | payload | crc16`，最小 6 字节；COBS 首尾 `0x00` 定界；CRC-16/ARC 覆盖 `size + type + payload`；5000 响应 payload 为 `ref_msg_type(u16) | status(u8) | extra...`。
- 文件操作（已由 APK 反编译确认，报文细节见 `doc/garmin-ble-protocol.md`）：
  - 5007 FILTER（0/1/3）过滤目录；5031 SUPPORTED_FILE_TYPES 取类型表；文件索引 0 = 目录，65533 = GarminDevice.xml；
  - 目录项 16 字节：`fileIndex(u16) | dataType(u8) | subType(u8) | fileNumber(u16) | specificFlags(u8) | fileFlags(u8) | fileSize(u32) | fileDate(u32)`；
  - 5002 DOWNLOAD_REQUEST（14 字节）：`fileIndex(u16) | dataOffset(u32) | type(u8) | crcSeed(u16) | dataSize(u32) | compression(u8)`；
  - 设备回 5004（未压缩：`flags(u8) | crc(u16) | offset(u32) | data`）或 5054（压缩：`seq(u8) | flags(u8) | uncompressedOffset(u32) | crc(u16) | zlib`），主机回 5 字节 / 2 字节 ACK；
  - 校验：CRC-16/ARC，覆盖解压后的文件字节；5008 可归档文件，5022 为设备取消传输。
- 设备信息：REGISTRATION 服务 `0x03 PRODUCT_NUMBER` 返回 productNumber、firmware、unitId（可作为设备唯一标识）。
- 风险：Gadgetbridge 是 GPLv3，**只参考协议文档与抓包结论，不复制其代码**，保持本项目 MIT 的 clean-room 实现。

**B. 新机型：protobuf 文件同步（FileSyncService / DataTransferService 等）**

- 据现有社区资料，Venu 3 / Fenix 8 等新固件改用 protobuf 服务做文件同步和分片传输；
  具体服务 UUID、消息字段、握手顺序需要 **反编译 Garmin Connect APK + 真机抓包** 确认。
- 实现上按"能力探测"分支：连上后枚举 GATT 服务，出现新服务走新协议，否则走 GFDI；不支持的机型给出明确提示，
  并降级建议用 USB/MTP。

### 4.4 P2：MTP（可选）

- 新版手表 USB 模式为 MTP，文件路径仍是 `GARMIN/Activity`、`GARMIN/Monitor`、`GARMIN/Sleep` 等。
- Windows 可用 WPD/COM；macOS 需要 libmtp（brew 安装）或自带库；Linux 走 libmtp/gvfs。
- 成本主要在跨平台 MTP 绑定与权限，不作为 MVP 前置。

### 4.5 不采用的路径

- **Garmin Connect 云 / garth / 官方 Personal API**：用户明确不导入 Garmin Connect，不登录、不上传；仅作为无法直连时的远期备选，不纳入本期。
- **Garmin Express 本地服务/数据库逆向**：版本升级易碎，不如直接读缓存目录或 USB。
- **仅 BLE**：现有 910XT 无 BLE，会把现有设备排除在外。

---

## 五、设备里有什么数据 & 与现有表的映射

设备侧 FIT 是"原始记录"，现有 `garminwong` 表是"云端聚合后的结构"。客户端只负责交付原始数据与基础归一化，
云端算法指标（睡眠评分、HRV 基线/状态、Body Battery、Training Readiness 等）设备 FIT 不一定有，需要消费端自行计算或不提供。

| FIT 来源（以设备声明为准） | 主要消息 | 可映射到现有表 | 说明 |
| --- | --- | --- | --- |
| Activity FIT（910XT：`Activities/FIT`，新表：`GARMIN/Activity`） | `file_id`、`record`、`lap`、`session`、`activity`、`device_info`、`event` | `garmin_activity`、`garmin_activity_detail` | `record` 提供时间、经纬度、海拔、心率、速度、踏频、功率、温度、累计距离；`session`/`lap` 提供汇总、训练效果等。设备侧没有 Garmin 云 `activityId`，用 `serial + file_id.time_created` 或 sha256 生成稳定 `activity_id` |
| Monitoring FIT（新表：`GARMIN/Monitor`、`GARMIN/Monitoring` 等） | `monitoring`、`monitoring_hr`、`monitoring_info`、`stress_level`、`respiration_rate`、`spo2_data` 等 | `garmin_heartrate(_detail)`、`garmin_stress(_detail)`、`garmin_spo2(_detail)`、`garmin_respiration(_detail)` | 设备给的是时序采样；日汇总（avg/min/max、静息心率）由客户端或消费端聚合 |
| Sleep FIT（新表：`GARMIN/Sleep` 或 Monitor 内） | `sleep_level`、`sleep_assessment` 等 | `garmin_sleep`、`garmin_sleep_detail` | 睡眠阶段（深/浅/REM/清醒）来自 `sleep_level`；睡眠评分可能不在设备端 |
| HRV FIT / monitoring HRV（新表：`GARMIN/HRV` 等） | `hrv_data`、`hrv_status` 等（视机型） | `garmin_hrv` | 设备通常有夜间 HRV 采样；周均/基线/状态可能是云端计算 |
| Weight FIT（910XT：`Weight/FIT`） | `weight_scale`、`body_composition` 等 | 暂无对应表 | 可先原样发布原始 FIT，消费端按需解析 |

> 关键点：`GarminDevice.xml` 里声明了每台设备实际输出的 `FIT_TYPE_x` 与路径，枚举时以它为准，不假设所有机型目录一致。
> FIT 解析使用公开 FIT profile（可选用 Rust `fitparser` crate，必要时对缺失字段补自定义解析）；解析失败的文件仍可发布原始 FIT，
> 但要带 `parse_error` 标记，不能静默丢弃。

---

## 六、MQTT 协议设计（给消费端的契约）

### 6.1 连接

- 复用 racewong 的 `rumqttc` 用法：QoS 1、等 broker 的 `PUBACK` 才算发布成功；每次连接 `client_id` 加随机后缀避免互踢；
  keepalive 可配置；启动/同步前先等 `CONNACK` 做通道自检。
- 默认不开 TLS（与 racewong 的 `rumqttc` 默认特性关闭一致，方便交叉编译）；如需要 TLS 单独加 `rustls` 特性并配置。
- 单包上限按 broker 限制配置，默认按 racewong 实测的 **10240 字节** 留余量设计。

### 6.2 Topic

```
garmin/{serial}/data       # 数据消息，QoS 1，JSON envelope
garmin/{serial}/status     # 在线/离线状态，retained，LWT = offline
```

`serial` 取设备 `GarminDevice.xml` 的 `<Id>` 或 BLE `unitId`；topic 前缀可配置。

### 6.3 统一信封

```json
{
  "schema": "gw.device.v1",
  "msg_id": "0194f0c2-...",
  "device": {
    "serial": "1234567890",
    "model": "Forerunner 910XT",
    "firmware": "2.50",
    "source": "usb | express_cache | ble_gfdi | ble_proto"
  },
  "type": "fit.begin | fit.chunk | fit.end | activity.summary | activity.track | monitor.samples | sleep.summary | sleep.stages | hrv.summary",
  "file_key": "sha256 或 serial:file_id.time_created",
  "synced_at": "2026-12-26T22:30:00+08:00",
  "payload": {}
}
```

### 6.4 原始 FIT 分片（默认，必做）

大文件无法塞进 10KB 单包，按"清单 + 分片 + 结束标记"发：

1. `fit.begin`
   ```json
   {
     "type": "fit.begin",
     "payload": {
       "file_key": "a1b2...",
       "file_name": "2026-12-25-08-00-00.FIT",
       "fit_type": "FIT_TYPE_4",
       "data_type": "activity",
       "size": 48213,
       "sha256": "a1b2...",
       "chunk_count": 10,
       "chunk_bytes": 5120,
       "device_time_created": "2026-12-25T00:00:00Z"
     }
   }
   ```
2. `fit.chunk`（重复 `chunk_count` 次）
   ```json
   {
     "type": "fit.chunk",
     "payload": { "file_key": "a1b2...", "index": 0, "total": 10, "data": "<base64 原始字节>" }
   }
   ```
   - 每片原始 5 KB → base64 约 6.7 KB，加信封后 < 10 KB；`chunk_bytes` 可配置。
   - 消费端按 `index` 重组，校验 `sha256`，再自己解析 FIT。
3. `fit.end`（提交标记；消费端收到后才把该文件标记为完整）

幂等：以 `file_key`（内容 sha256）去重；重复发布不会产生脏数据。

### 6.5 归一化 JSON（可选，P1）

如果消费端不想自己解析 FIT，客户端可以额外发布已解析的数据（`sync.publish_mode: raw | normalized | both`，默认 `both`）：

- `activity.summary`：对应 `garmin_activity` 字段（activity_id、名称/类型、起止时间、时长、距离、卡路里、平均/最大心率、
  速度、踏频、爬升/下降、起点/终点、训练效果、功率、VO2max 等），加 `raw` 保留关键 FIT 字段。
- `activity.track`：轨迹点分批（建议 200–300 点/包，控制 < 10KB），字段对应 `garmin_activity_detail`：
  `pointtime, latitude, longitude, elevation, heartrate, speed, cadence, power, temperature, distance`。
- `monitor.samples`：按天/类型分批，对应心率、压力、血氧、呼吸时序。
- `sleep.summary` / `sleep.stages`：对应 `garmin_sleep` / `garmin_sleep_detail`。
- `hrv.summary`：对应 `garmin_hrv`。

归一化消息必须带 `file_key`，消费端可与原始 FIT 关联；解析字段缺失时置 `null`，不要填 0。

### 6.6 发布可靠性

- 每条消息等对应 `PUBACK`（按 `pkid` 精确匹配，别只数 ACK 数量）；超时/断线转 spool。
- 本地 SQLite 记录每个 `file_key` 的 `begin/chunk/end` 发送进度；重启后从断点重放，避免大文件重传整包。
- 连接 broker 失败：不开始枚举/下载，UI 直接报错（保留 racewong 的"通道自检"原则）。

---

## 七、Rust 工程结构（参考 racewong）

```
app/                              # crate: garminwong-app
  Cargo.toml
  src/main.rs                     # GUI 入口；--check 连通性自检
  src/config.rs                   # serde(default)，旧配置缺字段不失败；原子写
  src/credentials.rs              # keyring 存 MQTT 密码
  src/single_instance.rs / tray.rs / style.rs / i18n*
  src/state.rs                    # SQLite：文件索引 + outbox
  src/source/
    mod.rs                        # Source trait：discover / list / read
    mass_storage.rs               # GarminDevice.xml 解析 + 挂载点枚举
    express_cache.rs              # 本地缓存目录扫描
    ble/
      mod.rs                      # 扫描/连接/能力探测
      gfdi.rs                     # GFDI 帧、COBS、CRC16
      mlr.rs                      # Multi-Link 可靠传输
      transfer.rs                 # 文件目录/下载/分片
      newproto.rs                 # 新机型 protobuf（待 APK 确认）
  src/fit/
    mod.rs                        # FIT 容器解析（header/CRC/definition/data）
    activity.rs / monitor.rs / sleep.rs / hrv.rs / weight.rs
    normalize.rs                  # 转成 gw.device.v1 归一化结构
  src/sink/
    mod.rs                        # DataSink trait
    mqtt.rs                       # 清单/分片发布 + PUBACK
    spool.rs                      # outbox 重放
  src/worker.rs                   # 同步状态机 + 取消检查点
  src/ui.rs                       # 设备卡 / 来源切换 / 进度 / 日志抽屉
```

依赖建议：

- `eframe = "0.31"`、`tokio`、`btleplug = "0.11"`、`rumqttc = { version = "0.24", default-features = false }`
- `serde` / `serde_json`、`rusqlite`（bundled）、`sha2`、`base64`、`uuid`、`chrono`、`crc`（CRC16）、`cobs`
- `fitparser`（或自研 FIT 解析）、`quick-xml`（解析 `GarminDevice.xml`）、`notify`（缓存目录监听）
- `directories`、`keyring`、`tray-icon`、`rfd`、`log`、`async-trait`、`futures-util`

同步状态机：

```
Idle → Preflight(MQTT CONNACK) → Discover(设备/来源) → Listing(枚举 FIT)
     → Download(复制/读取到 staging) → Parse(校验+解析) → Publish(begin/chunks/end)
     → Commit(写本地索引) → Done
                 ↘ 任一步失败 → 写 spool → 可重试/启动重放
```

取消检查点：Preflight、扫描/挂载检测、每个文件下载前、每个 chunk 发布前。取消后已下载文件保留在 staging，不删设备数据。

配置项（全部 `#[serde(default)]`）：

实际配置见 `app/conf/config.json.example`，结构如下（全部 `#[serde(default)]`）：

```json
{
  "mqtt": { "broker": "", "port": 1883, "user": "", "password": "", "client_id": "garminwong", "topic_prefix": "garmin", "keepalive_secs": 60 },
  "source": { "usb": true, "express_cache": true, "express_cache_dir": "", "ble": false, "ble_name": "", "ble_mac": "", "ble_archive": true },
  "sync": { "chunk_bytes": 5120, "max_packet_bytes": 10240, "state_dir": "", "publish_mode": "both", "fit_types": [] },
  "gui": { "width": 940.0, "height": 660.0, "close_to_tray": true }
}
```

---

## 八、rea / JADX 反编译记录（BLE 协议确认）

现状（2026-12-26）：

- `/tmp/node26/bin/rea` 7.2.0 已安装，已配置 `REA_JADX_MCP_JAR=~/.local/share/jadx/jadx-headless-mcp-0.8.0-all.jar`，但 `rea doctor` 在本机报
  `baseline_unavailable`（macOS 进程所有权基线检查失败，系统 Java 20 / Temurin 21 / wrapper 均未绕过）；`rea analyze --provider jadx` 也不支持。
- 已改用 **JADX CLI 1.5.1**（`~/.local/share/jadx-cli/bin/jadx --single-class ... --show-bad-code`）直接反编译，效果等同。
- APK：APKPure 内部 API（apkeep 同款 `api.pureapk.com/m/v3/cms/app_version`）拿到下载链接，已保存
  `/tmp/garmin-connect/garmin-connect.xapk` → `base.apk`（5.31.1）。
- 已安装：`adb`（`/opt/homebrew/bin/adb`，37.0.3，当前无设备）、Temurin JDK 21、JADX CLI、jadx-headless-mcp JAR、patchright Chromium。

已确认结论写入 `doc/garmin-ble-protocol.md`，主要包括：

1. ML 服务 `6a4e2800`、写 `6a4e282x`、读/通知 `6a4e281x`；ML 注册 service 1 = GFDI、4 = REGISTRATION、22 = KEEP_ALIVE。
2. GFDI 帧 `len(u16) | type(u16) | payload | crc16` + COBS；消息 5007/5031/5008/5002/5004/5054/5022/5030/5043/5044/5101 等。
3. 目录项 16 字节格式、5002 14 字节下载请求、5004/5054 数据块格式、CRC-16/ARC、压缩失败自动回退未压缩。
4. 新机型 `DataTransferService` 的 protobuf 字段（`DataDownloadRequest/Response` 等）与 5043/5044 外层封装；`FileSyncService` 在 5.31.1 未直接命中，留待真机验证。

GitHub 参考实现（只读参考协议，不复制 GPL 代码）：

- Gadgetbridge `service/devices/garmin`：GFDI 文件传输、COBS、CRC、目录/下载状态机最完整。
- `gwerneckp/garmin-ble`：GFDI/protobuf 定义与实时遥测，文件传输仍在其 ROADMAP。
- `mjsir911/GarminBLE`：早期 GFDI 帧与设备信息解析。

后续待做：

1. 真机抓包（Android HCI snoop log 或 macOS PacketLogger）验证 5002 首包后设备推流节奏、5054 压缩流细节。
2. 反编译 `com.garmin.android.apps.connectmobile.gfdi.protobuf.DataTransferCompat` / `DataTransferCallback` 与新机型 `FileSyncService` 相关类。
3. 把协议常量写成 Rust 单测（COBS、CRC-16/ARC、5002/5004/5054 字节级构造）。

---

## 九、里程碑与工作量

| 阶段 | 内容 | 人天 | 前置 |
| --- | --- | --- | --- |
| P0-1 | Rust 工程骨架 + 配置 + MQTT sink（清单/分片/PUBACK/spool）+ `--check` | 2–3 | 无 |
| P0-2 | Express 缓存源（或直接选一个目录做本地导入）→ 跑通 FIT → MQTT 全链路 | 1–2 | P0-1 |
| P0-3 | USB 大容量存储源：挂载点发现 + `GarminDevice.xml` 解析 + 文件复制 + 索引去重 | 2–3 | P0-1；需插 910XT 实测 |
| P1-1 | FIT 解析与归一化 JSON（活动 + 轨迹点 + 健康时序） | 3–4 | P0-2 |
| P1-2 | BLE 老协议（GFDI/MLR/文件传输）+ 真机兼容 | 4–6 | APK/协议文档 + 支持 BLE 的手表 |
| P1-3 | 桌面 UI 完善（设备卡、来源切换、托盘、开机启动、多语言、打包） | 2–3 | 主链路通 |
| P2-1 | 新机型 protobuf 文件同步（APK 反编译确认后） | 4–8 | APK + 新机型真机 |
| P2-2 | MTP 源（新版手表 USB） | 3–5 | 新机型真机 |

建议顺序：**P0-1 → P0-2（当天可验证 MQTT 契约）→ P0-3（接上你的 910XT）→ P1-1 → P1-2 → P1-3**。
如果手头只有 910XT，P1-2/P2-1 可以暂缓；如果后续换表再投入 BLE。

> 当前状态：P0-1 / P0-2 / P0-3 / P1-1 / P1-3 代码已完成（P0-3 与 P1-2 等待真机）；P1-2 的 GFDI/MLR 协议与 MockDevice 全链路已完成、真机待验；P2-1 / P2-2 未实现。详见第十一节。

---

## 十、风险与待确认

| 风险 | 等级 | 应对 |
| --- | --- | --- |
| 没有 APK，新机型 BLE 协议无法确认 | 中 | 先做 USB/缓存源；APK 到位后再补 BLE 新协议 |
| 910XT 等老设备只有 USB，没有 BLE | 已确认 | USB 作为 P0 数据源，不把 BLE 当唯一路径 |
| Gadgetbridge GPLv3 许可 | 中 | 只按协议文档 clean-room 实现，不复制代码 |
| 不同机型 FIT 目录/类型不同 | 中 | 以 `GarminDevice.xml` 声明为准；支持类型白名单 + 可配置 |
| MQTT 单包 10KB 限制 | 中 | 原始 FIT 分片（默认 5KB/片）；归一化轨迹点分批；超限重连/重试 |
| 手机 App 占用 BLE 连接 | 中 | UI 明确提示关闭手机蓝牙/Garmin Connect；支持重试 |
| 云端算法指标设备端没有 | 高 | 明确契约只交付设备原始数据；消费端自行计算或忽略 |
| FIT 解析字段随固件变化 | 中 | 原始 FIT 始终发布（source of truth）；解析失败标记 `parse_error` 不丢文件 |
| Garmin Express 缓存目录变更 | 低 | 缓存源作为可选项；USB 源为主 |

需要你确认的决策：

1. **目标设备**：只用现有 910XT（USB），还是也有支持 BLE 的新款手表？后者决定 BLE 协议投入。
2. **APK 来源**：能提供 APK 文件路径，还是用安卓手机 `adb pull`？
3. **MQTT 契约**：是否接受"原始 FIT 分片 + 可选归一化 JSON"？topic 前缀、是否需要 TLS、`publish_mode` 默认值。
4. **归一化字段**：消费端是希望直接对齐现有 `garmin_*` 表结构，还是只收原始 FIT 自己解析？
5. **UI 形态**：先做带界面的桌面应用（同 racewong），还是先 CLI/后台服务跑通 MQTT？

---

## 十一、实现与验证结果

### 11.1 已完成

- 调研阶段：阅读 `garminwong` 现有采集逻辑与表结构、`racewong` 架构；确认本机 3 台 Forerunner 910XT 的 Express 注册信息与约 175 个 FIT 缓存文件；下载 Garmin Connect 5.31.1 APK 并用 JADX CLI 完成 BLE 协议反编译（见 `doc/garmin-ble-protocol.md`）。
- `app/`（crate `garminwong-app`，二进制 `garminwong`）已实现：
  - 数据源：Express 缓存、USB 大容量存储（`GarminDevice.xml` 解析）、BLE 直连（`source/ble.rs` + `gfdi.rs`，ML/MLR + GFDI 目录/文件/5054 压缩下载状态机、`MockDevice` 全链路）。
  - FIT 解析（`fit.rs`）：definition/data/compressed timestamp，归一化输出 `fit.index`、`activity.summary`、`activity.track`、`monitor.samples`、`sleep.stages`、`sleep.summary`、`hrv.summary`、`fit.meta`，大数组自动分批。
  - MQTT 发布（`mqtt.rs` / `publish.rs` / `sync.rs` / `spool.rs` / `state.json`）：`gw.device.v1` 信封、QoS 1 + PUBACK、retained `online/offline`、`raw`/`normalized`/`both` 三种模式、失败 spool 重放、sha256 去重。
  - GUI 与托盘（`ui.rs` / `tray.rs` / `assets/icon256.png`）：egui/eframe 0.31，设备/设置/日志三页，BLE 与缓存同步、MQTT 自检按钮、CJK 字体、Windows/macOS 托盘与关闭到托盘。
  - CLI：`gui`（默认）、`scan`、`ble-scan`、`check`、`sync`、`ble-sync --mock`、`init-config`、`help`。

### 11.2 验证

- `cargo test --offline`：**31 passed, 0 failed**（COBS/CRC、GFDI 帧、目录与 5002/5004/5054、MockDevice 全链路、FIT 解析归一化、MQTT 消息规划）。
- `cargo build --offline` 成功；`garminwong help`、`ble-sync --mock --dry-run`、`scan` 冒烟通过。
- MQTT 端到端联调：本机 Homebrew 安装 mosquitto 被系统沙箱拒绝，改用自写 `tests/mini_broker.py`（MQTT 3.1.1 子集）与 `tests/e2e_mqtt.py` 验证真实 TCP MQTT：
  - `ble-sync --mock` 发布 7 条消息、FIT sha256 一致、status retained；
  - `raw` / `normalized` / `both` 模式均通过；
  - 真实 Express 缓存 FIT 同步得到 `activity.summary`、`activity.track`、`monitor.samples`、`fit.index` 及 `fit.begin/chunk/end`，单包均 ≤ 10240 字节。

### 11.3 仍未验证

- 真机 BLE：本机无支持 BLE 的佳明手表，仅用 `MockDevice` 覆盖协议链路；新机型 protobuf `DataTransferService` / `FileSyncService` 尚未实现。
- GUI 已做启动验证（进程存活、无 panic/stderr），但窗口按钮与托盘菜单的真实交互未做自动化验证。
- MTP 数据源未实现。
