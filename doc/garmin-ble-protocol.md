# Garmin Connect BLE 文件同步协议笔记

> 来源：Garmin Connect Android 5.31.1（`com.garmin.android.apps.connectmobile`）APK 反编译 + Gadgetbridge / garmin-ble 公开实现对照。
> 目的：给 Rust 客户端实现 BLE 拉取 FIT 文件提供可落地的报文格式。
> 说明：本文只记录协议事实，不复用 GPL 代码。

## 1. 样本与工具

| 项 | 值 |
| --- | --- |
| APK | `/tmp/garmin-connect/garmin-connect.xapk` → `base.apk`（APKPure 5.31.1，157 MB） |
| 反编译 | JADX CLI 1.5.1（`~/.local/share/jadx-cli/bin/jadx --single-class ... --show-bad-code`） |
| 主要类 | `com.garmin.gfdi.file.a`（FileManager）、`cuz`（ReadFileFromTask）、`ex40`（标准数据解析）、`sv7`（压缩数据解析）、`w45`（CRC）、`com.garmin.android.gfdi.framework.GfdiServiceSubscriber`、`MLRConnectionHelper` |
| 参考实现 | Gadgetbridge（GPLv3，只读参考）、`gwerneckp/garmin-ble`（AGPL，只读参考） |

APK 中同时存在旧版 **GFDI over Multi-Link**（`com.garmin.gfdi.file.*`）和新版 **protobuf DataTransferService**（`com.garmin.android.apps.connectmobile.gfdi.protobuf.DataTransferCompat` 等）。
5.31.1 的 DEX 字符串里未直接出现 `FileSyncService`，新机型文件同步可能走 `DataTransferService`（`gdi_data_transfer_service.proto`），需真机抓包确认。

## 2. GATT 与传输层

### 2.1 UUID

- Multi-Link 服务：`6A4E2800-667B-11E3-949A-0800200C9A66`
- 通知/读特征：`6a4e281x-667b-11e3-949a-0800200c9a66`
- 写特征：`6a4e282x-667b-11e3-949a-0800200c9a66`（x = 队列号，常见 0–2，新设备 3–4）
- APK 中还出现 `6a4e2500~250d`、`6a4e2600~2602`、`6a4e2401/2403`、`6a4e3e10` 等其他 Garmin 服务 UUID，连接时按 GATT 枚举结果做能力探测。

### 2.2 Multi-Link（ML）与可靠传输（MLR）

- **ML 控制帧**（13 字节，小端，首字节固定 `0x00`）：
  `0x00 | type(u8) | client_id(u64 LE) | short(u16 LE) | tail(u8)`。
  - `client_id = 2`（Gadgetbridge / garmin-ble 一致，**不是 0x01**）。
  - 请求：`REGISTER_REQ = 0`（`short = service_code`，`tail = 2` 表示 RELIABLE、`0` 表示非可靠）、`CLOSE_HANDLE_REQ = 2`、`CLOSE_ALL_REQ = 5`。
  - 响应：`REGISTER_ML_RESP = 1`（含 service、status、handle）、`CLOSE_HANDLE_RESP = 3`、`CLOSE_ALL_RESP = 6`。
  - 服务代码：`1 = GFDI`、`4 = REGISTRATION`、`22 = KEEP_ALIVE`。先发 `CLOSE_ALL_REQ` 清除上一个客户端残留句柄，再 `REGISTER_REQ(SERVICE_GFDI)` 拿到 GFDI 句柄。
- **MLR 路由字节**（不是 2 字节 `handle|req_num|seq_num` 头）：
  - 设备→主机：`b & 0x80 != 0` 为带标志帧，句柄 `handle = (b & 0x70) >> 4`；否则为裸句柄字节；`b == 0` 为控制通道。
  - 主机→设备：`[handle] + payload`。
  - 每次 BLE 通知承载**一个完整 MLR 包**（1 字节路由 + COBS 分片字节流），不能再对 MLR 包做二次切分；主机写入按 `max_write = mtu - 3`（至少 20）切分，每片含 1 字节 handle。
- 注：Garmin Connect 的 MLR 核心逻辑在 native 库（`MLRConnectionHelper` 里是 JNI 方法 `mlrReceiveRawPacket` / `onParsedReceivedPacket`），Java 层只做回调；协议细节以 Gadgetbridge / garmin-ble 的公开实现为准。

### 2.3 GFDI 帧

```
size(u16 LE，含整帧) | type(u16 LE) | payload | crc16(u16 LE)
```

- `size` 包含自身 2 字节、`type` 2 字节、`payload` 与末尾 `crc16`；**最小合法帧 6 字节**（空 payload，如 `5031 SUPPORTED_FILE_TYPES_REQ`）。
- `crc16` = CRC-16/ARC（反射多项式 `0xA001`，init 0，无 xorout；与 Garmin Connect `w45.a` / Gadgetbridge `ChecksumCalculator` 一致），覆盖 **`size + type + payload`**（即 `bytes[..size - 2]`），不是只覆盖 `type + payload`。
- **COBS 编码（Garmin 变体）**：`cobs_frame_encode(payload)` 直接返回标准 COBS 编码结果 `0x00 | code1 | data... | 0x00`，首尾各有一个 `0x00` 定界符；**不要额外再加前导零**（否则线上出现双 `0x00`，对端解帧失败）。
- 流式解码 `CobsStream::feed`：按 `0x00` 切帧，COBS 解码后用 `size` 自洽 + CRC 校验剔除垃圾/半截帧，支持 BLE 通知任意分片、连续帧与尾随零缺失。
- 带序号请求：包头单字节最高位 `0x80` 置位，`type = 5000 + req[2]`，5 位序号。
- 响应统一为 `type = 5000`，payload 为 `ref_msg_type(u16 LE) | status(u8) | extra...`（`status = 0` 为 ACK），后续 `extra` 随消息而定。

## 3. GFDI 消息号

| 消息 | 方向 | 用途 |
| --- | --- | --- |
| 5000 | 设备→主机 | RESPONSE |
| 5002 | 主机→设备 | DOWNLOAD_REQUEST（请求读文件） |
| 5003 | 主机→设备 | UPLOAD_REQUEST（写文件） |
| 5004 | 设备→主机 | FILE_TRANSFER_DATA（未压缩数据块） |
| 5005 | 主机→设备 | CREATE_FILE |
| 5007 | 主机→设备 | FILTER（目录过滤） |
| 5008 | 主机→设备 | SET_FILE_FLAG（ARCHIVE 等） |
| 5011 / 5012 | 设备→主机 | FIT_DEFINITION / FIT_DATA（实时 FIT 流，非文件传输） |
| 5022 | 设备→主机 | 取消传输 |
| 5024 | 设备→主机 | DEVICE_INFORMATION |
| 5030 | 双向 | SYSTEM_EVENT |
| 5031 | 主机→设备 | SUPPORTED_FILE_TYPES_REQ |
| 5043 / 5044 | 双向 | PROTOBUF_REQUEST / RESPONSE |
| 5054 | 设备→主机 | 压缩文件数据块 |
| 5052 | 主机→设备 | CURRENT_TIME_REQUEST |
| 5101 | 双向 | AUTH_NEGOTIATION |

## 4. 文件同步流程（旧机型，已从 5.31.1 反编译确认）

### 4.1 过滤目录：5007 FILTER

- 请求 payload 1 字节：`0 = NO_FILTER`、`1 = DEFAULT`、`3 = PENDING_UPLOADS_ONLY`。
- 响应 payload 1 字节：`0` 表示设备支持该过滤，非 0 表示不支持。

### 4.2 支持的文件类型：5031 SUPPORTED_FILE_TYPES_REQ

- 请求 payload 为空。
- 响应：`count(u8)`，随后 `count` 项：`dataType(u8) | subType(u8) | nameLen(u8) | name(ASCII)`。
- 例如 `128, 4, "FIT_TYPE_4"`（dataType 128 = FIT 文件）。
- 老设备返回 `UNKNOWN_OR_NOT_SUPPORTED` 时，客户端回退为内置的 `FIT_TYPE_4`、`FIT_TYPE_36`。

### 4.3 读目录：文件索引 0

- 目录固定用文件索引 `0` 读取（`DIRECTORY_FILE_INDEX = 0`），`GarminDevice.xml` 固定索引 `65533`。
- 目录内容前 16 字节是头部，跳过；之后每 16 字节一条目录项（小端）：

| 偏移 | 长度 | 字段 |
| --- | --- | --- |
| 0 | u16 | fileIndex |
| 2 | u8 | dataType（128 = FIT） |
| 3 | u8 | subType（FIT_TYPE_x 的 x） |
| 4 | u16 | fileNumber |
| 6 | u8 | specificFlags |
| 7 | u8 | fileFlags（权限位：`0x80 READ`、`0x40 WRITE`、`0x20 ERASE`、`0x10 ARCHIVE`、`0x08 APPEND`、`0x04 CRYPTO`） |
| 8 | u32 | fileSize |
| 12 | u32 | fileDate（Garmin epoch，1990-01-01 起秒数） |

- 客户端按 `dataType + subType` 去匹配 5031 返回的类型名（`FIT_TYPE_4` = 活动等）。

### 4.4 读文件：5002 DOWNLOAD_REQUEST

请求 payload（共 14 字节，小端；反编译类 `cuz.c`）：

| 偏移 | 长度 | 字段 | 说明 |
| --- | --- | --- | --- |
| 0 | u16 | fileIndex | 目录里的索引 |
| 2 | u32 | dataOffset | 首次为 0 |
| 6 | u8 | requestType | `0 = CONTINUE`，`1 = NEW` |
| 7 | u16 | crcSeed | 首次为 0 |
| 9 | u32 | dataSize | 首次为 0 |
| 13 | u8 | compression | `1` = 允许 5054 压缩传输，`0` = 只用 5004 |

> 反编译里 `ByteArrayOutputStream(13)` 只是初始容量，实际写入 14 字节。

响应（5000 RESPONSE，payload = `ref_msg_type(5002, u16 LE) | status(u8) | extra...`；剥离 5000 外壳后）：

- 首字节状态：`0 ACK`、`1 索引不存在`、`2 索引不可读`、`3 NOT_READY`（客户端最多重试 1 次，间隔 1000 ms）、`4 INVALID_REQUEST`、`5 CRC_MISMATCH`、`6 请求越界`。
- 状态 0 时后 4 字节为 u32（设备允许的单次/最大数据量，实现按 Gadgetbridge 取 `maxFileSize` 校验）。
- 客户端随后循环发送 5002 续传（`dataOffset = 已收字节数`，`requestType = 0`，`crcSeed` 用已算出的 CRC）直到收完 `fileSize`。

### 4.5 数据块：5004 FILE_TRANSFER_DATA（未压缩）

设备主动推送，payload：

| 偏移 | 长度 | 字段 |
| --- | --- | --- |
| 0 | u8 | flags（忽略） |
| 1 | u16 | crc16（截至本块末尾的累计 CRC） |
| 3 | u32 | dataOffset（本块在文件中的偏移，必须等于已收字节数） |
| 7 | N | data |

- 每块最大约 500 字节（受 MLR 单包 20 字节与 GFDI 帧长限制，Gadgetbridge 取 `maxBlockSize = 500`）。
- 主机校验后回 `5000 RESPONSE`，其 payload = `ref_msg_type(5004, u16 LE) | status(u8) | offset(u32 LE)`（即 5000 外壳内的 ACK 数据为 5 字节 `status(0) + offset(u32 LE)`）：
  - `dataOffset` 与期望一致、CRC 一致 → 写入文件，回 `status(0) + 当前 offset(u32 LE)`；
  - 偏移等于“上一块偏移”（重复包）→ 回 `0 + 当前 offset`，等待重发；
  - 偏移不一致 → 回 `4 + 当前 offset`；CRC 错误 → 回 `3 + 当前 offset`；
  - 连续 3 个非法包 → 回 `2` 并中止。
- CRC 算法：`w45.a(byte, crc)` 的 16 项半字节表即 **CRC-16/ARC（多项式 0xA001 反射，init 0，无 xorout）**；`crc = (crc >> 4) ^ table[(crc ^ byte) & 0xF]` 逐字节更新。
- 注意：标准 5004 的 CRC 覆盖 **解压后的文件字节**，所以压缩模式与未压缩模式共用同一套累计值。

### 4.6 压缩数据块：5054（可选）

仅当 5002 请求末字节 `compression = 1` 且设备支持时使用；解码失败（例如 `CANCELLED_BY_DEVICE`）时客户端会自动改为 `compression = 0` 重试。

payload：

| 偏移 | 长度 | 字段 |
| --- | --- | --- |
| 0 | u8 | seq（0–255 循环，下一包必须 +1） |
| 1 | u8 | flags（bit1 `0x02` = 当前压缩块结束，需 `Inflater.finish()` 并重置） |
| 2 | u32 | uncompressedOffset（解压后流中的偏移，用于校验 CRC） |
| 6 | u16 | crc16（解压后数据截至该偏移的累计 CRC-16/ARC） |
| 8 | N | zlib 流（Java `InflaterOutputStream`，带 zlib 头） |

响应以 `5000 RESPONSE` 承载，payload = `ref_msg_type(5054, u16 LE) | seq(u8) | status(u8)`（`status`：`0 ACK`、`1 写入/格式错误`、`2 CRC 错`、`3 解压错`、`4 seq 不匹配`；seq 不匹配时附期望 seq）。
解压实现用持续 zlib 流 `flate2::Decompress::new(true)`，按 `total_in()` / `total_out()` 差值计算每次消耗与产出，避免预读造成循环卡死。

### 4.7 其它文件操作

- 归档：5008 SET_FILE_FLAG，payload 3 字节：`fileIndex(u16 LE) | flag(u8=0x10 ARCHIVE)`。
- 取消：设备发 5022，主机终止当前读任务并清理。
- 写文件（上传）：5003 UPLOAD_REQUEST / 5005 CREATE_FILE，流程对称；本客户端只做读取，不实现上传。

## 5. 设备信息与时间

- 5024 DEVICE_INFORMATION：`protocolVersion(u16) | productNumber(u16) | unitNumber(u32) | softwareVersion(u16) | maxPacketSize(u16) | bluetoothName(pascal) | deviceName(pascal) | deviceModel(pascal)`。
- 5052 CURRENT_TIME_REQUEST 响应：`refMsgType(u16) | status(u8) | referenceID(u32) | garminTimestamp(u32) | utcOffset(i32) | dstEnd(i32) | dstStart(i32)`；Garmin epoch 偏移 631065600 秒。

## 6. 新机型 protobuf（DataTransferService）

APK 中 `gdi_data_transfer_service.proto` 定义（与 garmin-ble 仓库一致）：

- `DataDownloadRequest { id = 1; offset = 2; maxChunkSize = 3; }`
- `DataDownloadResponse { status = 1; id = 2; offset = 3; payload = 4; }`，`status`：`UNKNOWN / SUCCESS / INVALID_ID / INVALID_OFFSET`
- 另有 `CapabilitiesRequest`、`DataUploadRequest`、`FileAccessItemRequest` 等。
- 外层通过 GFDI `5043 PROTOBUF_REQUEST` / `5044 PROTOBUF_RESPONSE` 承载：
  `requestId(u16) | dataOffset(u32) | totalLength(u32) | protoLen(i32) | protoBytes`。
- `FileSyncService`（`file_list_request=9` 等字段）在 5.31.1 DEX 字符串中未直接命中，可能是新固件/灰度功能，保留为待验证分支。

## 7. Rust 实现现状与约束

对应代码：`app/src/gfdi.rs`（COBS/CRC/GFDI/ML/MLR/目录/文件与压缩接收器/MockDevice）、`app/src/source/ble.rs`（真实 btleplug 传输与同步状态机）。

1. BLE 源 `source/ble` 先探测 GATT 服务；有 `6a4e2800` 走 ML + MLR + GFDI，其余未知服务直接报“不支持”。
2. ML 握手：`CLOSE_ALL_REQ(5)` → `REGISTER_REQ(0, SERVICE_GFDI=1, reliable=true)`，收到 `REGISTER_ML_RESP(1)` 后得到 handle；注册成功后模拟设备主动推送 `5024 DEVICE_INFORMATION`（含 serial/model/firmware）。
3. MLR 每次 BLE 通知为一个完整包（1 字节路由 + COBS 分片）；主机写按 `mtu - 3`（至少 20）切分，每片带 1 字节 handle。当前实现单任务串行发送，尚未实现隐式 ACK 超时重传。
4. 文件下载状态机按 4.4–4.6 实现：目录索引 0 → 5002 请求（先压缩 5054，失败回退 5004）→ 5000 ACK → 累计 CRC 校验；`FileReceiver::complete()` / `CompressedReceiver::complete()` 仅在 `file_size > 0 && data.len() >= file_size` 时判定完成，避免未知目录大小时误判。
5. 单测锁定：COBS 编解码（首尾零）、CRC-16/ARC 向量、最小 6 字节 GFDI 帧、ML 控制帧与 MLR 路由、5002/5004/5054 报文的字节级构造与解析、目录项 16 字节解析、`MockDevice` 全链路。
6. 真机验证仍待进行（本机无支持 BLE 的佳明手表）；Gadgetbridge 为 GPLv3，只参考协议字段，不复制代码。
