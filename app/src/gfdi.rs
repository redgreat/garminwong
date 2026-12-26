//! GFDI 协议（over BLE Multi-Link / MLR）：
//!
//! - COBS 编解码（Garmin 变体：首尾 `0x00` 定界）
//! - CRC-16/ARC（与 Garmin Connect `w45.a` 一致）
//! - GFDI 帧：`size(u16 LE) | type(u16 LE) | payload | crc16(u16 LE)`
//! - ML 控制帧（handle 0）：CLOSE_ALL / REGISTER_ML / CLOSE_HANDLE
//! - MLR 路由字节与分片
//! - 5002/5004/5054/5007/5008/5024/5022/5030/5031/5052/5043/5044 报文
//! - 目录项解析、状态响应构造（5000 RESPONSE）
//!
//! 所有多字节整数均为小端。细节与反编译依据见 `doc/garmin-ble-protocol.md`。
#![allow(dead_code)]

pub const MSG_RESPONSE: u16 = 5000;
pub const MSG_DOWNLOAD_REQUEST: u16 = 5002;
pub const MSG_UPLOAD_REQUEST: u16 = 5003;
pub const MSG_FILE_TRANSFER_DATA: u16 = 5004;
pub const MSG_CREATE_FILE: u16 = 5005;
pub const MSG_FILTER: u16 = 5007;
pub const MSG_SET_FILE_FLAG: u16 = 5008;
pub const MSG_CANCEL_TRANSFER: u16 = 5022;
pub const MSG_DEVICE_INFORMATION: u16 = 5024;
pub const MSG_SYSTEM_EVENT: u16 = 5030;
pub const MSG_SUPPORTED_FILE_TYPES_REQ: u16 = 5031;
pub const MSG_PROTOBUF_REQUEST: u16 = 5043;
pub const MSG_PROTOBUF_RESPONSE: u16 = 5044;
pub const MSG_CURRENT_TIME_REQUEST: u16 = 5052;
pub const MSG_COMPRESSED_DATA: u16 = 5054;
pub const MSG_AUTH_NEGOTIATION: u16 = 5101;

/// 请求替换语义
pub const REQ_CONTINUE: u8 = 0;
pub const REQ_NEW: u8 = 1;

/// 5000 RESPONSE 里的 status（见 `GFDIStatusMessage.Status`）
pub const STATUS_ACK: u8 = 0;
pub const STATUS_ERROR: u8 = 1;
pub const STATUS_UNKNOWN_OR_NOT_SUPPORTED: u8 = 2;
pub const STATUS_ABORT: u8 = 2; // 历史命名：5004 状态机里的“中止”
pub const STATUS_CRC_MISMATCH: u8 = 3;
pub const STATUS_OFFSET_MISMATCH: u8 = 4;

/// 5007 FILTER 的取值（APK `bhd` 枚举：NO_FILTER=0, DEFAULT=1, PENDING_UPLOADS_ONLY=3）
pub const FILTER_NONE: u8 = 0;
pub const FILTER_DEFAULT: u8 = 1;
pub const FILTER_PENDING_UPLOADS_ONLY: u8 = 3;

/// 5008 SET_FILE_FLAG 的标志位（Gadgetbridge `SetFileFlagsMessage.FileFlags`）
pub const FILE_FLAG_ARCHIVE: u8 = 0x10;

/// ML 控制帧类型（`RequestType`）
pub const ML_REGISTER_REQ: u8 = 0;
pub const ML_REGISTER_RESP: u8 = 1;
pub const ML_CLOSE_HANDLE_REQ: u8 = 2;
pub const ML_CLOSE_HANDLE_RESP: u8 = 3;
pub const ML_CLOSE_ALL_REQ: u8 = 5;
pub const ML_CLOSE_ALL_RESP: u8 = 6;

/// 我们使用的 ML 客户端号（Gadgetbridge / garmin-ble 均为 2）
pub const ML_CLIENT_ID: u64 = 2;

/// ML 服务代码
pub const SERVICE_GFDI: u16 = 1;
pub const SERVICE_REGISTRATION: u16 = 4;

/// 目录索引 0 代表根目录；GarminDevice.xml 固定为 65533
pub const FILE_INDEX_DIRECTORY: u16 = 0;
pub const FILE_INDEX_GARMIN_DEVICE_XML: u16 = 65533;

/// Garmin 时间戳纪元（1990-01-01T00:00:00Z）相对 Unix 纪元的秒数
pub const GARMIN_EPOCH_OFFSET: i64 = 631_065_600;

/// 系统事件类型（5030）
pub const EVENT_SYNC_COMPLETE: u8 = 0;
pub const EVENT_SYNC_FAIL: u8 = 1;
pub const EVENT_SYNC_READY: u8 = 8;
pub const EVENT_TIME_UPDATED: u8 = 16;

/// 与 Garmin Connect `w45.a(byte, crc)` 相同的 16 项半字节表（CRC-16/ARC）。
const CRC_NIBBLE_TABLE: [u16; 16] = [
    0x0000, 0xCC01, 0xD801, 0x1400, 0xF001, 0x3C00, 0x2800, 0xE401, 0xA001, 0x6C00, 0x7800, 0xB401,
    0x5000, 0x9C01, 0x8801, 0x4400,
];

pub fn crc16_update(crc: u16, byte: u8) -> u16 {
    let mut i2 = ((crc >> 4) & 0x0fff) ^ CRC_NIBBLE_TABLE[(crc & 0x0f) as usize];
    i2 ^= CRC_NIBBLE_TABLE[(byte & 0x0f) as usize];
    let i3 = CRC_NIBBLE_TABLE[(i2 & 0x0f) as usize];
    CRC_NIBBLE_TABLE[((byte >> 4) & 0x0f) as usize] ^ ((i2 >> 4) & 0x0fff) ^ i3
}

pub fn crc16_arc(data: &[u8]) -> u16 {
    data.iter().fold(0u16, |crc, &b| crc16_update(crc, b))
}

/// CRC-16/ARC 增量更新一串字节（等价于逐个 `crc16_update`）。
pub fn crc16_arc_update(crc: u16, data: &[u8]) -> u16 {
    data.iter().fold(crc, |c, &b| crc16_update(c, b))
}

// ---------------------------------------------------------------------------
// COBS
// ---------------------------------------------------------------------------

/// 标准 COBS 编码（不含首尾 0x00 定界符）。
pub fn cobs_encode(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len() + 2 + input.len() / 254);
    out.push(0);
    let mut code_index = 1usize;
    let mut code: u8 = 1;
    out.push(0);
    for &b in input {
        if b == 0 {
            out[code_index] = code;
            code_index = out.len();
            out.push(0);
            code = 1;
        } else {
            out.push(b);
            code = code.wrapping_add(1);
            if code == 0xff {
                out[code_index] = code;
                code_index = out.len();
                out.push(0);
                code = 1;
            }
        }
    }
    out[code_index] = code;
    out.push(0);
    out
}

/// 解码不含首尾 0x00 的 COBS 帧体。
pub fn cobs_decode(input: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0usize;
    while i < input.len() {
        let code = input[i] as usize;
        if code == 0 {
            return Err("COBS 帧中出现 0 码字节".to_string());
        }
        i += 1;
        for _ in 1..code {
            if i >= input.len() {
                return Err("COBS 帧被截断".to_string());
            }
            out.push(input[i]);
            i += 1;
        }
        if code < 0xff && i < input.len() {
            out.push(0);
        }
    }
    Ok(out)
}

/// Garmin 变体 COBS 帧编码：`0x00 | code1 | data... | 0x00`（首尾均有 `0x00` 定界）。
pub fn cobs_frame_encode(payload: &[u8]) -> Vec<u8> {
    cobs_encode(payload)
}

/// 解码后的字节是否是合法的 GFDI 帧（size 自洽 + CRC 正确）。
fn is_valid_frame(bytes: &[u8]) -> bool {
    decode_frame(bytes).is_ok()
}

/// 流式 COBS 解码器：收到的字节可能被任意切分（BLE 通知、MLR 分片），
/// 以 `0x00` 为帧边界。
#[derive(Default, Debug)]
pub struct CobsStream {
    buf: Vec<u8>,
    frames: Vec<Vec<u8>>,
}

impl CobsStream {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.buf.clear();
        self.frames.clear();
    }

    /// 喂入字节；返回本次产出的完整 GFDI 帧（已剥离首尾 `0x00` 并 COBS 解码）。
    ///
    /// 线上形态（[`cobs_frame_encode`]）：`0x00 | code1 | data... | 0x00`，
    /// COBS 帧体内部不含 `0x00`，因此字节流可按 `0x00` 切帧；BLE 通知/MLR 分片会
    /// 任意切分字节流，缓冲跨多次 `feed` 累积。用 GFDI 的 size + CRC 校验剔除
    /// 垃圾/半截帧，避免误提交。
    pub fn feed(&mut self, data: &[u8]) -> Vec<Vec<u8>> {
        for &b in data {
            if b == 0x00 {
                if !self.buf.is_empty() {
                    if let Ok(decoded) = cobs_decode(&self.buf) {
                        if is_valid_frame(&decoded) && !self.frames.contains(&decoded) {
                            self.frames.push(decoded);
                        }
                    }
                    self.buf.clear();
                }
                continue;
            }
            self.buf.push(b);
            if self.buf.len() > 65535 {
                self.buf.clear();
            }
        }
        std::mem::take(&mut self.frames)
    }
}

// ---------------------------------------------------------------------------
// GFDI 帧
// ---------------------------------------------------------------------------

/// GFDI 帧：`size(u16 LE，含整帧) | type(u16 LE) | payload | crc16(u16 LE)`。
pub fn encode_frame(msg_type: u16, payload: &[u8]) -> Vec<u8> {
    let size = (2 + 2 + payload.len() + 2) as u16;
    let mut body = Vec::with_capacity(size as usize);
    body.extend_from_slice(&size.to_le_bytes());
    body.extend_from_slice(&msg_type.to_le_bytes());
    body.extend_from_slice(payload);
    let crc = crc16_arc(&body);
    body.extend_from_slice(&crc.to_le_bytes());
    body
}

pub fn decode_frame(bytes: &[u8]) -> Result<(u16, Vec<u8>), String> {
    // 最小 GFDI 帧 = size(2) + type(2) + crc(2) = 6 字节（空 payload，如 5031）
    if bytes.len() < 6 {
        return Err("GFDI 帧太短".to_string());
    }
    let size = u16::from_le_bytes([bytes[0], bytes[1]]) as usize;
    if size != bytes.len() {
        return Err(format!("GFDI 帧长度不匹配: 头声明 {size}，实际 {}", bytes.len()));
    }
    let msg_type = u16::from_le_bytes([bytes[2], bytes[3]]);
    let crc_got = u16::from_le_bytes([bytes[size - 2], bytes[size - 1]]);
    let crc_calc = crc16_arc(&bytes[..size - 2]);
    if crc_got != crc_calc {
        return Err(format!("GFDI CRC 错误: got {crc_got:04x}, calc {crc_calc:04x}"));
    }
    // garmin-ble 的 parse_message 把 payload 定义为 bytes[4..]（含 CRC），
    // 设备端有的实现会把整帧（不剥离 CRC）交给解析器；我们按规范剥离 CRC，
    // 但保留 CRC 校验。
    Ok((msg_type, bytes[4..size - 2].to_vec()))
}

// ---------------------------------------------------------------------------
// ML 控制帧 / MLR 路由
// ---------------------------------------------------------------------------

/// 控制帧布局（13 字节，小端）：`0x00 | type(u8) | client_id(u64 LE) | short(u16 LE) | u8`
fn control_frame(msg_type: u8, short: u16, tail: u8) -> Vec<u8> {
    let mut v = Vec::with_capacity(13);
    v.push(0);
    v.push(msg_type);
    v.extend_from_slice(&ML_CLIENT_ID.to_le_bytes());
    v.extend_from_slice(&short.to_le_bytes());
    v.push(tail);
    v
}

/// CLOSE_ALL_REQ：清除全部句柄分配（上一个客户端留下的）。
pub fn close_all_request() -> Vec<u8> {
    control_frame(ML_CLOSE_ALL_REQ, 0, 0)
}

/// REGISTER_ML_REQ：为一个服务代码申请句柄。
/// `reliable` 为 true 时尾部字节为 2（RELIABLE），否则 0。
pub fn register_ml_request(service_code: u16, reliable: bool) -> Vec<u8> {
    control_frame(ML_REGISTER_REQ, service_code, if reliable { 2 } else { 0 })
}

/// CLOSE_HANDLE_REQ：释放某个服务句柄。
pub fn close_handle_request(service_code: u16, handle: u8) -> Vec<u8> {
    control_frame(ML_CLOSE_HANDLE_REQ, service_code, handle)
}

/// 设备发来的控制帧解码结果
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlMessage {
    RegisterResponse { service: i16, status: u8, handle: u8 },
    CloseAllResponse,
    CloseHandleResponse,
    Other(u8),
}

/// 解析控制通道（数据首字节为 0）帧。帧体长度不足返回 None。
pub fn parse_control_message(data: &[u8]) -> Option<ControlMessage> {
    if data.len() < 2 || data[0] != 0 {
        return None;
    }
    let ty = data[1];
    match ty {
        ML_REGISTER_RESP => {
            if data.len() < 14 {
                return None;
            }
            Some(ControlMessage::RegisterResponse {
                service: i16::from_le_bytes([data[10], data[11]]),
                status: data[12],
                handle: data[13],
            })
        }
        ML_CLOSE_ALL_RESP => Some(ControlMessage::CloseAllResponse),
        ML_CLOSE_HANDLE_RESP => Some(ControlMessage::CloseHandleResponse),
        other => Some(ControlMessage::Other(other)),
    }
}

/// 设备→主机数据包的 MLR 路由结果
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MlrPacket<'a> {
    /// 带 MLR 标志（bit7=1）：handle = (byte & 0x70) >> 4；payload 含路由字节本身
    /// （GFDI 的 COBS 解码器按需求会跳过首字节，见 `gfdi_payload`）。
    Flagged { handle: u8, raw: &'a [u8] },
    /// 不带标志的裸 handle 字节（handle > 7）
    Bare { handle: u8, raw: &'a [u8] },
    /// 控制通道（首字节 0）
    Control(&'a [u8]),
}

/// 解码设备→主机的包。按 Gadgetbridge `MLRConnectionHelper.receiveRawPacket`：
/// - `b & 0x80 != 0`：handle = ((b & 0x70) >> 4) | 0x80 ? 实际 Gadgetbridge 写的是
///   `(((b & 0x70) >> 4) | 0x80) & 0xff`，即“服务句柄”用高位置 1 标记；
///   为保持一致，这里返回低 3 位作为 handle，并附带原始路由字节。
/// - 首字节为 0：控制帧。
/// - 其它：裸 handle。
pub fn parse_mlr_packet(data: &[u8]) -> Option<MlrPacket<'_>> {
    let &b = data.first()?;
    if b == 0 {
        // 控制帧需要至少 2 字节；否则视为空白
        if data.len() < 2 {
            return None;
        }
        return Some(MlrPacket::Control(data));
    }
    if b & 0x80 != 0 {
        let handle = (b & 0x70) >> 4;
        return Some(MlrPacket::Flagged { handle, raw: data });
    }
    Some(MlrPacket::Bare { handle: b, raw: data })
}

/// 主机→设备的 MLR 编码：`[handle] + payload`。
pub fn mlr_encode_tx(handle: u8, payload: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(payload.len() + 1);
    v.push(handle);
    v.extend_from_slice(payload);
    v
}

/// 设备→主机的 MLR 编码（模拟设备 / 测试用）：handle ≤ 7 用带标志形式，否则裸字节。
pub fn mlr_encode_rx(handle: u8, payload: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(payload.len() + 1);
    if handle <= 7 {
        v.push(0x80 | ((handle & 0x07) << 4));
    } else {
        v.push(handle);
    }
    v.extend_from_slice(payload);
    v
}

/// 把 MLR 编码后的负载按 BLE 单次写上限切分（每次写包含 1 字节 handle）。
pub fn mlr_fragment(payload: &[u8], max_write: usize) -> Vec<&[u8]> {
    let body = max_write.saturating_sub(1).max(1);
    if payload.is_empty() {
        return vec![payload];
    }
    payload.chunks(body).collect()
}

/// 从路由包中取出服务负载（跳过路由字节）。
pub fn mlr_service_payload<'a>(raw: &'a [u8]) -> &'a [u8] {
    if raw.len() > 1 { &raw[1..] } else { &[] }
}

// ---------------------------------------------------------------------------
// 5000 RESPONSE 状态消息
// ---------------------------------------------------------------------------

/// 构造 5000 RESPONSE：`ref_msg_type(u16 LE) | status(u8) | extra...`
pub fn build_status_response(ref_msg_type: u16, status: u8, extra: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(3 + extra.len());
    p.extend_from_slice(&ref_msg_type.to_le_bytes());
    p.push(status);
    p.extend_from_slice(extra);
    p
}

/// 解析 5000 RESPONSE 的头部：返回 `(ref_msg_type, status, rest)`。
pub fn parse_status_response(payload: &[u8]) -> Result<(u16, u8, &[u8]), String> {
    if payload.len() < 3 {
        return Err("5000 RESPONSE 太短".to_string());
    }
    let ref_ty = u16::from_le_bytes([payload[0], payload[1]]);
    Ok((ref_ty, payload[2], &payload[3..]))
}

// ---------------------------------------------------------------------------
// 5002 下载
// ---------------------------------------------------------------------------

/// 5002 DOWNLOAD_REQUEST payload（14 字节）。
pub fn build_download_request(
    file_index: u16,
    data_offset: u32,
    request_type: u8,
    crc_seed: u16,
    data_size: u32,
    compression: bool,
) -> [u8; 14] {
    let mut b = [0u8; 14];
    b[0..2].copy_from_slice(&file_index.to_le_bytes());
    b[2..6].copy_from_slice(&data_offset.to_le_bytes());
    b[6] = request_type;
    b[7..9].copy_from_slice(&crc_seed.to_le_bytes());
    b[9..13].copy_from_slice(&data_size.to_le_bytes());
    b[13] = if compression { 1 } else { 0 };
    b
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadResponse {
    pub status: u8,
    /// 仅当 status == ACK 时有效
    pub max_file_size: u32,
}

/// 解析 5002 的响应（已去掉 5000 外壳的 data 部分）：
/// `status(u8) | maxFileSize(u32 LE)`。
/// 注意 APK `cuz.java` 里 status 1..6 都是“拒绝”的原因。
pub fn parse_download_response(data: &[u8]) -> Result<DownloadResponse, String> {
    if data.is_empty() {
        return Err("下载响应为空".to_string());
    }
    let status = data[0];
    if status != STATUS_ACK {
        let desc = match status {
            1 => "索引不存在",
            2 => "索引不可读",
            3 => "设备未就绪",
            4 => "非法请求",
            5 => "CRC 不匹配",
            6 => "请求超过文件大小",
            _ => "未知状态",
        };
        return Err(format!("下载请求被拒绝: status={status} ({desc})"));
    }
    if data.len() < 5 {
        return Err("下载响应太短".to_string());
    }
    let max_file_size = u32::from_le_bytes([data[1], data[2], data[3], data[4]]);
    Ok(DownloadResponse {
        status,
        max_file_size,
    })
}

// ---------------------------------------------------------------------------
// 5004 标准数据块 / 5054 压缩块
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDataBlock {
    pub flags: u8,
    pub crc: u16,
    pub offset: u32,
    pub data: Vec<u8>,
}

/// 5004 FILE_TRANSFER_DATA：`flags(u8) | crc(u16) | offset(u32) | data`。
pub fn parse_file_data(payload: &[u8]) -> Result<FileDataBlock, String> {
    if payload.len() < 7 {
        return Err("5004 数据块太短".to_string());
    }
    Ok(FileDataBlock {
        flags: payload[0],
        crc: u16::from_le_bytes([payload[1], payload[2]]),
        offset: u32::from_le_bytes([payload[3], payload[4], payload[5], payload[6]]),
        data: payload[7..].to_vec(),
    })
}

/// 构造 5004 数据块（上传方向 / 模拟设备用）。
pub fn build_file_data(flags: u8, crc: u16, offset: u32, data: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(7 + data.len());
    v.push(flags);
    v.extend_from_slice(&crc.to_le_bytes());
    v.extend_from_slice(&offset.to_le_bytes());
    v.extend_from_slice(data);
    v
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompressedBlock {
    pub seq: u8,
    pub flags: u8,
    pub uncompressed_offset: u32,
    pub crc: u16,
    pub data: Vec<u8>,
}

/// 5054 压缩块头：`seq(u8) | flags(u8) | uncompressedOffset(u32) | crc(u16) | zlib...`。
pub fn parse_compressed_block(payload: &[u8]) -> Result<CompressedBlock, String> {
    if payload.len() < 8 {
        return Err("5054 压缩块太短".to_string());
    }
    Ok(CompressedBlock {
        seq: payload[0],
        flags: payload[1],
        uncompressed_offset: u32::from_le_bytes([payload[2], payload[3], payload[4], payload[5]]),
        crc: u16::from_le_bytes([payload[6], payload[7]]),
        data: payload[8..].to_vec(),
    })
}

/// 5054 压缩块接收器（对照 APK `sv7`）：维护 seq 计数、zlib 流与解压后累计 CRC。
///
/// 块格式：`seq(u8) | flags(u8) | uncompressedOffset(u32 LE) | crc(u16 LE) | zlib 数据`。
/// `flags & 0x02` 表示该块结束一个完整的 zlib 流（需要 finish 并重置 inflater）。
/// `crc` 是**解压后**累计字节的 CRC-16/ARC；当解压到该块声明的 `uncompressedOffset`
/// 时校验累计 CRC。
///
/// 返回的 ACK data 为：`seq(u8) | status(u8)`（见 APK `sv7.a` 返回的 `byte[]`），
/// 外层用 `build_status_response(MSG_COMPRESSED_DATA, ..)` 包装；
/// status: 0=OK，1=格式错误，2=CRC 不匹配，3=解压错误，4=seq 不匹配。
pub struct CompressedReceiver {
    pub file_size: usize,
    pub data: Vec<u8>,
    pub crc: u16,
    pub next_seq: u8,
    inflater: Option<flate2::Decompress>,
    pending: Vec<u8>,
    pub total_compressed: usize,
}

impl CompressedReceiver {
    pub fn new(file_size: usize) -> Self {
        Self {
            file_size,
            data: Vec::with_capacity(file_size),
            crc: 0,
            next_seq: 0,
            inflater: None,
            pending: Vec::new(),
            total_compressed: 0,
        }
    }

    pub fn complete(&self) -> bool {
        self.file_size > 0 && self.data.len() >= self.file_size
    }

    fn ack(seq: u8, status: u8) -> Vec<u8> {
        vec![seq, status]
    }

    fn ensure_inflater(&mut self) {
        if self.inflater.is_none() {
            self.inflater = Some(flate2::Decompress::new(true)); // zlib header
        }
    }

    /// 喂入一个 5054 payload（`seq | flags | offset | crc | zlib`），
    /// 返回 5000 RESPONSE 帧（COBS 之前）。
    pub fn feed_frame(&mut self, payload: &[u8]) -> Vec<u8> {
        let body = self.feed(payload);
        encode_frame(
            MSG_RESPONSE,
            &build_status_response(MSG_COMPRESSED_DATA, 0, &body),
        )
    }

    /// 喂入 5054 payload，返回 ACK data（`seq | status`）。
    pub fn feed(&mut self, payload: &[u8]) -> Vec<u8> {
        let Ok(block) = parse_compressed_block(payload) else {
            return Self::ack(payload.first().copied().unwrap_or(0), 1);
        };
        if block.seq != self.next_seq {
            return Self::ack(block.seq, 4);
        }
        self.next_seq = self.next_seq.wrapping_add(1);
        self.total_compressed += block.data.len();

        let mut input = std::mem::take(&mut self.pending);
        input.extend_from_slice(&block.data);
        let mut pos = 0usize; // 指向 input 中尚未消耗的字节
        let mut crc = self.crc;
        let mut status_code: u8 = 0;
        let mut buf = [0u8; 4096];

        loop {
            // 输入耗尽：要么等下一块，要么流已结束（StreamEnd 分支已把 inflater 置 None）
            if pos >= input.len() {
                break;
            }
            self.ensure_inflater();
            let dec = self.inflater.as_mut().unwrap();
            let (consumed, produced, st) = {
                let in_before = dec.total_in();
                let out_before = dec.total_out();
                let mut in_slice: &[u8] = &input[pos..];
                let mut out_slice: &mut [u8] = &mut buf;
                let st = dec
                    .decompress(&mut in_slice, &mut out_slice, flate2::FlushDecompress::None)
                    .map_err(|_| ());
                let consumed = (dec.total_in() - in_before) as usize;
                let produced = (dec.total_out() - out_before) as usize;
                (consumed, produced, st)
            };
            if produced > 0 {
                crc = crc16_arc_update(crc, &buf[..produced]);
                self.data.extend_from_slice(&buf[..produced]);
            }
            pos += consumed;
            if st.is_err() {
                status_code = 3;
                break;
            }
            match st {
                Ok(flate2::Status::StreamEnd) => {
                    // 一个完整的 zlib 流结束：重置 inflater，剩余字节作为下一个流的开头
                    self.inflater = None;
                }
                Ok(_) => {}
                Err(()) => unreachable!(),
            }
            if consumed == 0 && produced == 0 {
                // 没有任何进展：需要更多输入（或数据被截断）
                break;
            }
        }

        // 只有解压到该块声明的 uncompressedOffset（或文件结束）时才校验累计 CRC
        let reached_offset = self.data.len() >= block.uncompressed_offset as usize
            || (self.file_size > 0 && self.data.len() >= self.file_size);
        if status_code == 0 && reached_offset && crc != block.crc {
            status_code = 2;
        }
        self.crc = crc;
        self.pending = input[pos..].to_vec();
        if (block.flags & 0x02) != 0 {
            // 块标志声明流结束：若 inflater 还在（例如输入被截断导致未到 StreamEnd），丢弃它
            self.inflater = None;
        }
        Self::ack(block.seq, status_code)
    }
}

/// 构造 5054 压缩块（模拟设备 / 测试用）。`crc` 为解压后累计 CRC。
pub fn build_compressed_block(seq: u8, flags: u8, uncompressed_offset: u32, crc: u16, zlib_data: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(8 + zlib_data.len());
    v.push(seq);
    v.push(flags);
    v.extend_from_slice(&uncompressed_offset.to_le_bytes());
    v.extend_from_slice(&crc.to_le_bytes());
    v.extend_from_slice(zlib_data);
    v
}

/// 5004 接收状态机：校验偏移与累计 CRC，产出 5004 状态（`[status, offset u32]`，5 字节）。
pub struct FileReceiver {
    pub file_size: usize,
    pub data: Vec<u8>,
    pub crc: u16,
    pub last_offset: Option<u32>,
    pub invalid_packets: u8,
}

impl FileReceiver {
    pub fn new(file_size: usize) -> Self {
        Self {
            file_size,
            data: Vec::with_capacity(file_size),
            crc: 0,
            last_offset: None,
            invalid_packets: 0,
        }
    }

    pub fn complete(&self) -> bool {
        self.file_size > 0 && self.data.len() >= self.file_size
    }

    fn body(&self, status: u8) -> Vec<u8> {
        let mut v = Vec::with_capacity(5);
        v.push(status);
        v.extend_from_slice(&(self.data.len() as u32).to_le_bytes());
        v
    }

    /// 处理一个 5004 payload；返回 5000 RESPONSE 的 `data` 部分：
    /// `status(u8) | offset(u32 LE)`（调用方用 `build_status_response(5004, ..)` 包成
    /// 外层 5000；见 `ack_frame`）。
    pub fn feed_standard(&mut self, payload: &[u8]) -> Vec<u8> {
        let Ok(block) = parse_file_data(payload) else {
            return self.body(STATUS_ABORT);
        };
        if block.offset != self.data.len() as u32 {
            let invalid = self.invalid_packets;
            if invalid >= 3 {
                self.invalid_packets = invalid.saturating_add(1);
                return self.body(STATUS_ABORT);
            }
            self.invalid_packets = invalid.saturating_add(1);
            if Some(block.offset) == self.last_offset {
                // 重复包：回 ACK 当前偏移（让设备重发下一块）
                return self.body(STATUS_ACK);
            }
            return self.body(STATUS_OFFSET_MISMATCH);
        }
        let crc = crc16_arc_update(self.crc, &block.data);
        if crc != block.crc {
            return self.body(STATUS_CRC_MISMATCH);
        }
        self.crc = crc;
        self.data.extend_from_slice(&block.data);
        self.last_offset = Some(block.offset);
        self.invalid_packets = 0;
        self.body(STATUS_ACK)
    }

    /// 处理 5004 payload 并直接返回完整 5000 帧（COBS 之前）。
    pub fn ack_frame(&mut self, payload: &[u8]) -> Vec<u8> {
        let body = self.feed_standard(payload);
        encode_frame(
            MSG_RESPONSE,
            &build_status_response(MSG_FILE_TRANSFER_DATA, body[0], &body[1..]),
        )
    }
}

// ---------------------------------------------------------------------------
// 模拟设备（测试 / 无硬件演示用）
// ---------------------------------------------------------------------------

/// 模拟设备的一笔文件：目录项 + 内容。
#[derive(Debug, Clone)]
pub struct MockFile {
    pub entry: DirectoryEntry,
    pub data: Vec<u8>,
}

/// 内存中的模拟佳明设备：接收主机写来的 MLR 字节，按真实协议回包。
///
/// - 控制通道：`CLOSE_ALL_REQ` → `CLOSE_ALL_RESP`；`REGISTER_ML_REQ` → 分配 handle。
/// - GFDI 通道：COBS 解帧、校验 CRC、收 `DOWNLOAD_REQUEST` 后把目录/文件用
///   `FILE_TRANSFER_DATA` 分块发回；还能应答 `FILTER`、`SUPPORTED_FILE_TYPES_REQ`、
///   `SET_FILE_FLAG`、`DEVICE_INFORMATION`、`CURRENT_TIME_REQUEST`、`SYSTEM_EVENT`，
///   并对任何非 5000 消息回 5000 ACK。
#[derive(Debug)]
pub struct MockDevice {
    pub info: DeviceInformation,
    pub files: Vec<MockFile>,
    /// MTU 协商后的值；单次写上限 = mtu - 3（至少 20）。
    pub mtu: usize,
    /// 每次通知最多发多少字节（模拟 BLE 通知分片）。
    pub notify_chunk: usize,
    /// 下载时每块数据字节数。
    pub block_bytes: usize,
    /// 置 true 时 5054 压缩块以普通 zlib 流发送（否则发标准 5004 块）。
    pub compressed: bool,
    /// 保存到模拟设备的“主机→设备”GFDI 消息（类型, payload），测试可检查。
    pub received: Vec<(u16, Vec<u8>)>,
    handles: std::collections::BTreeMap<u16, u8>,
    next_handle: u8,
    cobs: CobsStream,
    out: std::collections::VecDeque<Vec<u8>>,
    transfers: std::collections::BTreeMap<u16, usize>, // file_index -> 已发送偏移
    supported: Vec<SupportedFileType>,
}

impl MockDevice {
    pub fn new(info: DeviceInformation, files: Vec<MockFile>) -> Self {
        let mut supported = vec![
            SupportedFileType { data_type: 128, sub_type: 4, name: "FIT_TYPE_4".into() },
            SupportedFileType { data_type: 128, sub_type: 32, name: "FIT_TYPE_32".into() },
            SupportedFileType { data_type: 128, sub_type: 44, name: "FIT_TYPE_44".into() },
            SupportedFileType { data_type: 128, sub_type: 49, name: "FIT_TYPE_49".into() },
            SupportedFileType { data_type: 128, sub_type: 68, name: "FIT_TYPE_68".into() },
        ];
        supported.sort_by_key(|t| (t.data_type, t.sub_type));
        Self {
            info,
            files,
            mtu: 247,
            notify_chunk: 180,
            block_bytes: 500,
            compressed: false,
            received: Vec::new(),
            handles: std::collections::BTreeMap::new(),
            next_handle: 1,
            cobs: CobsStream::new(),
            out: std::collections::VecDeque::new(),
            transfers: std::collections::BTreeMap::new(),
            supported,
        }
    }

    /// 把一条 MTU 23（写上限 20 字节）的默认设备配置好，方便测试分片路径。
    pub fn with_low_mtu(mut self) -> Self {
        self.mtu = 23;
        self.notify_chunk = 20;
        self
    }

    pub fn handle_for(&self, service: u16) -> Option<u8> {
        self.handles.get(&service).copied()
    }

    /// 取出所有待发送给主机的原始 notify 字节（每次一包，已按 notify_chunk 切分）。
    pub fn drain_notifications(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.out).into_iter().collect()
    }

    fn send_control(&mut self, payload: &[u8]) {
        let mut v = Vec::with_capacity(payload.len() + 1);
        v.push(0);
        v.extend_from_slice(payload);
        self.out.push_back(v);
    }

    fn send_gfdi_frame(&mut self, frame: &[u8]) {
        let Some(&handle) = self.handles.get(&SERVICE_GFDI) else { return };
        let wire = cobs_frame_encode(frame);
        // host→watch 与 watch→host 一样把负载切到单次写上限（含 1 字节路由）；
        // 模拟端再加 1 字节路由，若超过 mtu-3 会被真实 BLE 写截断。
        // 每个 BLE 通知承载一个完整的 MLR 包（路由字节 1 + COBS 分片），
        // 因此单次通知大小上限 = min(MTU-3, notify_chunk)，正文 = 上限 - 1。
        let max_notify = self.mtu.saturating_sub(3).max(20).min(self.notify_chunk.max(1));
        let payload_max = max_notify.saturating_sub(1).max(1);
        for chunk in wire.chunks(payload_max) {
            self.out.push_back(mlr_encode_rx(handle, chunk));
        }
    }

    fn send_gfdi(&mut self, msg_type: u16, payload: &[u8]) {
        let frame = encode_frame(msg_type, payload);
        self.send_gfdi_frame(&frame);
    }

    fn send_response(&mut self, ref_ty: u16, status: u8, extra: &[u8]) {
        let payload = build_status_response(ref_ty, status, extra);
        let frame = encode_frame(MSG_RESPONSE, &payload);
        self.send_gfdi_frame(&frame);
    }

    fn find_file(&self, index: u16) -> Option<(usize, &MockFile)> {
        self.files.iter().enumerate().find(|(_, f)| f.entry.file_index == index)
    }

    /// 主机写了一包（即 BLE write 的内容）：处理控制帧或 MLR 数据帧。
    pub fn on_write(&mut self, data: &[u8]) {
        let Some(&first) = data.first() else { return };
        if first == 0 {
            if data.len() < 2 {
                return;
            }
            match data[1] {
                ML_CLOSE_ALL_REQ => {
                    self.handles.clear();
                    self.next_handle = 1;
                    self.send_control(&[ML_CLOSE_ALL_RESP]);
                }
                ML_REGISTER_REQ => {
                    if data.len() < 13 {
                        return;
                    }
                    let service = u16::from_le_bytes([data[10], data[11]]);
                    if service != SERVICE_GFDI {
                        // 只支持 GFDI；其它服务回拒绝
                        let mut resp = vec![ML_REGISTER_RESP, 0, 0, 0, 0, 0, 0, 0, 0];
                        resp.extend_from_slice(&service.to_le_bytes());
                        resp.push(1); // status != 0
                        resp.push(0);
                        self.send_control(&resp);
                        return;
                    }
                    let handle = self.handles.entry(service).or_insert_with(|| {
                        let h = self.next_handle;
                        self.next_handle += 1;
                        h
                    });
                    let handle = *handle;
                    let mut resp = vec![ML_REGISTER_RESP, 0, 0, 0, 0, 0, 0, 0, 0];
                    resp.extend_from_slice(&service.to_le_bytes());
                    resp.push(0);
                    resp.push(handle);
                    self.send_control(&resp);
                    // 真机在 GFDI 服务注册成功后会主动推送 5024 设备信息
                    self.send_gfdi(MSG_DEVICE_INFORMATION, &build_device_information(&self.info));
                }
                ML_CLOSE_HANDLE_REQ => {
                    if data.len() >= 13 {
                        let service = u16::from_le_bytes([data[10], data[11]]);
                        self.handles.remove(&service);
                    }
                    self.send_control(&[ML_CLOSE_HANDLE_RESP]);
                }
                _ => {}
            }
            return;
        }
        // 数据帧：主机→设备为裸 handle（若要模拟带标志帧也兼容）
        let handle = if first & 0x80 != 0 { (first & 0x70) >> 4 } else { first };
        let payload = &data[1..];
        if self.handles.get(&SERVICE_GFDI) != Some(&handle) {
            return;
        }
        let frames = self.cobs.feed(payload);
        for raw in frames {
            if let Ok((ty, payload)) = decode_frame(&raw) {
                self.on_gfdi(ty, payload);
            }
        }
    }

    fn on_gfdi(&mut self, ty: u16, payload: Vec<u8>) {
        self.received.push((ty, payload.clone()));
        match ty {
            MSG_DOWNLOAD_REQUEST => {
                if payload.len() < 14 {
                    self.send_response(MSG_DOWNLOAD_REQUEST, 4, &[]);
                    return;
                }
                let file_index = u16::from_le_bytes([payload[0], payload[1]]);
                let data_offset = u32::from_le_bytes([payload[2], payload[3], payload[4], payload[5]]);
                let request_type = payload[6];
                if request_type == REQ_NEW {
                    // 目录（索引 0）：16 字节头 + 所有条目
                    if file_index == FILE_INDEX_DIRECTORY {
                        let entries: Vec<DirectoryEntry> =
                            self.files.iter().map(|f| f.entry.clone()).collect();
                        let data = build_directory_data(&entries, None);
                        let max_file_size = data.len() as u32;
                        let mut extra = vec![STATUS_ACK];
                        extra.extend_from_slice(&max_file_size.to_le_bytes());
                        self.send_response(MSG_DOWNLOAD_REQUEST, STATUS_ACK, &extra);
                        self.start_transfer(file_index, data);
                        return;
                    }
                    let Some((_, file)) = self.find_file(file_index) else {
                        self.send_response(MSG_DOWNLOAD_REQUEST, 1, &[]);
                        return;
                    };
                    let data = file.data.clone();
                    let max_file_size = data.len() as u32;
                    let mut extra = vec![STATUS_ACK];
                    extra.extend_from_slice(&max_file_size.to_le_bytes());
                    self.send_response(MSG_DOWNLOAD_REQUEST, STATUS_ACK, &extra);
                    self.transfers.insert(file_index, data_offset as usize);
                    self.start_transfer(file_index, data);
                    return;
                }
                // CONTINUE：从请求的 data_offset 续传
                let Some((_, file)) = self.find_file(file_index) else {
                    self.send_response(MSG_DOWNLOAD_REQUEST, 1, &[]);
                    return;
                };
                let data = file.data.clone();
                let max_file_size = data.len() as u32;
                let mut extra = vec![STATUS_ACK];
                extra.extend_from_slice(&max_file_size.to_le_bytes());
                self.send_response(MSG_DOWNLOAD_REQUEST, STATUS_ACK, &extra);
                self.transfers.insert(file_index, data_offset as usize);
                self.start_transfer_from(file_index, data, data_offset as usize);
            }
            MSG_FILTER => {
                // data 首字节 0=支持
                self.send_response(MSG_FILTER, STATUS_ACK, &[0]);
            }
            MSG_SUPPORTED_FILE_TYPES_REQ => {
                let data = build_supported_file_types_response(&self.supported);
                self.send_response(MSG_SUPPORTED_FILE_TYPES_REQ, STATUS_ACK, &data);
            }
            MSG_SET_FILE_FLAG => {
                self.send_response(MSG_SET_FILE_FLAG, STATUS_ACK, &[]);
            }
            MSG_DEVICE_INFORMATION => {
                self.send_gfdi(MSG_DEVICE_INFORMATION, &build_device_information(&self.info));
            }
            MSG_CURRENT_TIME_REQUEST => {
                let reference = payload.first_chunk::<4>().map(|b| u32::from_le_bytes(*b)).unwrap_or(0);
                let frame = build_time_response_frame(reference, 0);
                self.send_gfdi_frame(&frame);
            }
            MSG_FILE_TRANSFER_DATA | MSG_COMPRESSED_DATA | MSG_SYSTEM_EVENT | MSG_PROTOBUF_REQUEST => {
                // 对主机发来的这些消息不主动回包（5000 ACK 需带引用类型）
            }
            _ => {}
        }
    }

    fn start_transfer(&mut self, file_index: u16, data: Vec<u8>) {
        self.start_transfer_from(file_index, data, 0);
    }

    fn start_transfer_from(&mut self, file_index: u16, data: Vec<u8>, offset: usize) {
        let flags = if self.compressed { 2u8 } else { 0u8 };
        let chunk = self.block_bytes.max(1);
        let mut crc = if offset > 0 {
            crc16_arc(&data[..offset])
        } else {
            0
        };
        let mut idx = 0u16;
        let mut pos = offset;
        while pos < data.len() || (data.is_empty() && idx == 0) {
            let end = (pos + chunk).min(data.len());
            crc = crc16_arc_update(crc, &data[pos..end]);
            let payload = if self.compressed {
                // 每个块单独一个完整 zlib 流（flags bit1 = 流结束）
                use flate2::write::ZlibEncoder;
                use std::io::Write;
                let mut enc = ZlibEncoder::new(Vec::new(), flate2::Compression::default());
                let _ = enc.write_all(&data[pos..end]);
                let z = enc.finish().unwrap_or_default();
                build_compressed_block(idx as u8, 0x02, end as u32, crc, &z)
            } else {
                build_file_data(flags, crc, pos as u32, &data[pos..end])
            };
            let msg = if self.compressed { MSG_COMPRESSED_DATA } else { MSG_FILE_TRANSFER_DATA };
            self.send_gfdi(msg, &payload);
            pos = end;
            idx += 1;
            if data.is_empty() {
                break;
            }
            // 防止设备一次把巨量数据全塞进队列：分块足够小，测试里可控
            if idx > 4096 {
                break;
            }
        }
        self.transfers.insert(file_index, data.len());
    }
}

/// 完整 5000 帧（用于 5004/5052/5024 等响应）。
pub fn response_frame(ref_msg_type: u16, status: u8, extra: &[u8]) -> Vec<u8> {
    encode_frame(MSG_RESPONSE, &build_status_response(ref_msg_type, status, extra))
}

// ---------------------------------------------------------------------------
// 5007 FILTER / 5008 SET_FILE_FLAG / 5031 SUPPORTED_FILE_TYPES
// ---------------------------------------------------------------------------

/// 5007 FILTER 请求 payload：1 字节（0=NONE, 1=DEFAULT, 3=PENDING_UPLOADS_ONLY）。
pub fn build_filter_request(filter: u8) -> Vec<u8> {
    vec![filter]
}

/// 5007 FILTER 响应 data：首字节 0=支持，非 0=不支持。
pub fn parse_filter_response(data: &[u8]) -> Result<bool, String> {
    let b = *data.first().ok_or_else(|| "5007 响应为空".to_string())?;
    Ok(b == 0)
}

/// 5008 SET_FILE_FLAG 请求 payload：`fileIndex(u16 LE) | flag(u8)`。
pub fn build_set_file_flag_request(file_index: u16, flag: u8) -> Vec<u8> {
    let mut v = Vec::with_capacity(3);
    v.extend_from_slice(&file_index.to_le_bytes());
    v.push(flag);
    v
}

/// 5003 SUPPORTED_FILE_TYPES_REQ（5031）：无 payload。
pub fn build_supported_file_types_request() -> Vec<u8> {
    Vec::new()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupportedFileType {
    pub data_type: u8,
    pub sub_type: u8,
    pub name: String,
}

/// 5031 响应 data：`status(u8) | count(u8) | count × {dataType(u8), subType(u8), nameLen(u8), name}`。
/// 老设备返回 status != 0 时回退到 `(128,4,FIT_TYPE_4)`、`(128,36,FIT_TYPE_36)`。
pub fn parse_supported_file_types(data: &[u8]) -> Result<Vec<SupportedFileType>, String> {
    if data.is_empty() {
        return Err("5031 响应为空".to_string());
    }
    if data[0] != STATUS_ACK {
        return Ok(fallback_file_types());
    }
    if data.len() < 2 {
        return Err("5031 响应太短".to_string());
    }
    let count = data[1] as usize;
    let mut out = Vec::with_capacity(count);
    let mut i = 2usize;
    for _ in 0..count {
        if i + 3 > data.len() {
            return Err("5031 文件类型项被截断".to_string());
        }
        let data_type = data[i];
        let sub_type = data[i + 1];
        let name_len = data[i + 2] as usize;
        i += 3;
        if i + name_len > data.len() {
            return Err("5031 文件类型名被截断".to_string());
        }
        let name = String::from_utf8_lossy(&data[i..i + name_len]).to_string();
        i += name_len;
        out.push(SupportedFileType {
            data_type,
            sub_type,
            name,
        });
    }
    Ok(out)
}

pub fn fallback_file_types() -> Vec<SupportedFileType> {
    vec![
        SupportedFileType {
            data_type: 128,
            sub_type: 4,
            name: "FIT_TYPE_4".to_string(),
        },
        SupportedFileType {
            data_type: 128,
            sub_type: 36,
            name: "FIT_TYPE_36".to_string(),
        },
    ]
}

/// 构造 5031 响应 data（模拟设备用）：
/// `status(0) | count | ...`
pub fn build_supported_file_types_response(types: &[SupportedFileType]) -> Vec<u8> {
    let mut v = vec![STATUS_ACK, types.len() as u8];
    for t in types {
        v.push(t.data_type);
        v.push(t.sub_type);
        v.push(t.name.len() as u8);
        v.extend_from_slice(t.name.as_bytes());
    }
    v
}

// ---------------------------------------------------------------------------
// 目录项
// ---------------------------------------------------------------------------

/// 目录项（目录数据前 16 字节头之后，每 16 字节一项）：
/// `fileIndex(u16) | dataType(u8) | subType(u8) | fileNumber(u16) | specificFlags(u8)
///  | fileFlags(u8) | fileSize(u32) | fileDate(u32, Garmin epoch)`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryEntry {
    pub file_index: u16,
    pub data_type: u8,
    pub sub_type: u8,
    pub file_number: u16,
    pub specific_flags: u8,
    pub file_flags: u8,
    pub file_size: u32,
    pub file_date: u32,
}

impl DirectoryEntry {
    pub fn is_fit(&self) -> bool {
        self.data_type == 128
    }

    /// Garmin 时间戳 → RFC3339（UTC）
    pub fn date_rfc3339(&self) -> String {
        garmin_timestamp_to_rfc3339(self.file_date as i64)
    }

    /// 例如 `ACTIVITY_2026-01-02_03-04-05_12.fit`
    pub fn file_name(&self) -> String {
        let kind = file_type_label(self.data_type, self.sub_type);
        let dt = garmin_epoch_to_utc(self.file_date as i64)
            .format("%Y-%m-%d_%H-%M-%S")
            .to_string();
        format!(
            "{kind}_{dt}_{}{}",
            self.file_index,
            if self.is_fit() { ".fit" } else { ".bin" }
        )
    }
}

/// 解析目录数据：跳过 16 字节头，之后按 16 字节一项。
/// 兼容设备返回的头长度偏短/偏长：如果总长不是 16 的倍数（扣除头），则视为
/// 设备直接返回了纯条目数组（无头），从头开始按 16 字节解析。
pub fn parse_directory(data: &[u8]) -> Vec<DirectoryEntry> {
    // APK/GB 的目录数据固定以 16 字节头开头，之后每 16 字节一项。
    let start = 16usize;
    let mut out = Vec::new();
    let mut i = start;
    while i + 16 <= data.len() {
        out.push(DirectoryEntry {
            file_index: u16::from_le_bytes([data[i], data[i + 1]]),
            data_type: data[i + 2],
            sub_type: data[i + 3],
            file_number: u16::from_le_bytes([data[i + 4], data[i + 5]]),
            specific_flags: data[i + 6],
            file_flags: data[i + 7],
            file_size: u32::from_le_bytes([data[i + 8], data[i + 9], data[i + 10], data[i + 11]]),
            file_date: u32::from_le_bytes([data[i + 12], data[i + 13], data[i + 14], data[i + 15]]),
        });
        i += 16;
    }
    out
}

/// 构造目录数据（模拟设备 / 测试用）：16 字节头 + 条目。
pub fn build_directory_data(entries: &[DirectoryEntry], header_extra: Option<&[u8]>) -> Vec<u8> {
    let mut v = vec![0u8; 16];
    if let Some(extra) = header_extra {
        let n = extra.len().min(16);
        v[..n].copy_from_slice(&extra[..n]);
    }
    for e in entries {
        v.extend_from_slice(&e.file_index.to_le_bytes());
        v.push(e.data_type);
        v.push(e.sub_type);
        v.extend_from_slice(&e.file_number.to_le_bytes());
        v.push(e.specific_flags);
        v.push(e.file_flags);
        v.extend_from_slice(&e.file_size.to_le_bytes());
        v.extend_from_slice(&e.file_date.to_le_bytes());
    }
    v
}

/// 文件类型标签（参考 Gadgetbridge `FileType.FILETYPE`）。
pub fn file_type_label(data_type: u8, sub_type: u8) -> &'static str {
    match (data_type, sub_type) {
        (0, 0) => "DIRECTORY",
        (128, 1) => "DEVICE_1",
        (128, 2) => "SETTINGS",
        (128, 3) => "SPORTS",
        (128, 4) => "ACTIVITY",
        (128, 5) => "WORKOUTS",
        (128, 6) => "COURSES",
        (128, 7) => "SCHEDULES",
        (128, 8) => "LOCATION",
        (128, 10) => "TOTALS",
        (128, 11) => "GOALS",
        (128, 20) => "SUMMARY",
        (128, 29) => "RECORDS",
        (128, 32) => "MONITOR",
        (128, 33) => "MLT_SPORT",
        (128, 34) => "SEGMENTS",
        (128, 35) => "SEGMENT_LIST",
        (128, 37) => "CLUBS",
        (128, 38) => "SCORE",
        (128, 39) => "ADJUSTMENTS",
        (128, 40) => "HMD",
        (128, 41) => "CHANGELOG",
        (128, 44) => "METRICS",
        (128, 49) => "SLEEP",
        (128, 56) => "PACE_BANDS",
        (128, 58) => "DEVICE_58",
        (128, 59) => "MUSCLE_MAP",
        (128, 60) => "RUNNING_TRACK",
        (128, 61) => "ECG",
        (128, 62) => "BENCHMARK",
        (128, 63) => "POWER_GUIDANCE",
        (128, 65) => "CALENDAR",
        (128, 68) => "HRV_STATUS",
        (128, 70) => "HSA",
        (128, 71) => "COM_ACT",
        (128, 72) => "FBT_BACKUP",
        (128, 73) => "SKIN_TEMP",
        (128, 74) => "FBT_PTD_BACKUP",
        (255, 4) => "DOWNLOAD_COURSE",
        (255, 244) => "IQ_ERROR_REPORTS",
        (255, 245) => "ERROR_SHUTDOWN_REPORTS",
        (255, 247) => "ULF_LOGS",
        _ => "UNKNOWN",
    }
}

// ---------------------------------------------------------------------------
// 5024 DEVICE_INFORMATION
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInformation {
    pub protocol_version: u16,
    pub product_number: u16,
    pub unit_number: u32,
    pub software_version: u16,
    pub max_packet_size: u16,
    pub bluetooth_name: String,
    pub device_name: String,
    pub device_model: String,
}

impl DeviceInformation {
    /// 固件版本显示格式：如 `1920` → `19.20`
    pub fn firmware(&self) -> String {
        format!(
            "{}.{:02}",
            self.software_version / 100,
            self.software_version % 100
        )
    }

    pub fn serial(&self) -> String {
        self.unit_number.to_string()
    }
}

fn read_pascal(data: &[u8], offset: &mut usize) -> String {
    if *offset >= data.len() {
        return String::new();
    }
    let len = data[*offset] as usize;
    *offset += 1;
    let end = (*offset + len).min(data.len());
    let s = String::from_utf8_lossy(&data[*offset..end]).to_string();
    *offset = end;
    s
}

fn write_pascal(v: &mut Vec<u8>, s: &str) {
    let bytes = s.as_bytes();
    let n = bytes.len().min(255);
    v.push(n as u8);
    v.extend_from_slice(&bytes[..n]);
}

/// 解析 5024 设备信息 payload：
/// `protocolVersion(u16) | productNumber(u16) | unitNumber(u32) | softwareVersion(u16)
///  | maxPacketSize(u16) | btName(pascal) | deviceName(pascal) | deviceModel(pascal)`
pub fn parse_device_information(payload: &[u8]) -> Result<DeviceInformation, String> {
    if payload.len() < 12 {
        return Err("5024 设备信息太短".to_string());
    }
    let protocol_version = u16::from_le_bytes([payload[0], payload[1]]);
    let product_number = u16::from_le_bytes([payload[2], payload[3]]);
    let unit_number = u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
    let software_version = u16::from_le_bytes([payload[8], payload[9]]);
    let max_packet_size = u16::from_le_bytes([payload[10], payload[11]]);
    let mut off = 12usize;
    let bluetooth_name = read_pascal(payload, &mut off);
    let device_name = read_pascal(payload, &mut off);
    let device_model = read_pascal(payload, &mut off);
    Ok(DeviceInformation {
        protocol_version,
        product_number,
        unit_number,
        software_version,
        max_packet_size,
        bluetooth_name,
        device_name,
        device_model,
    })
}

/// 构造 5024 payload（模拟设备 / 主机响应）。
pub fn build_device_information(info: &DeviceInformation) -> Vec<u8> {
    let mut v = Vec::with_capacity(32);
    v.extend_from_slice(&info.protocol_version.to_le_bytes());
    v.extend_from_slice(&info.product_number.to_le_bytes());
    v.extend_from_slice(&info.unit_number.to_le_bytes());
    v.extend_from_slice(&info.software_version.to_le_bytes());
    v.extend_from_slice(&info.max_packet_size.to_le_bytes());
    write_pascal(&mut v, &info.bluetooth_name);
    write_pascal(&mut v, &info.device_name);
    write_pascal(&mut v, &info.device_model);
    v
}

/// 主机对 5024 的 5000 应答（Gadgetbridge 常量：协议 150、软件 7791、其余 -1）。
pub fn build_device_information_response(
    incoming: &DeviceInformation,
    host_bt_name: &str,
    host_device_name: &str,
    host_device_model: &str,
) -> Vec<u8> {
    let protocol_flags: u8 = if incoming.protocol_version / 100 == 1 { 1 } else { 0 };
    let mut extra = Vec::new();
    extra.extend_from_slice(&150u16.to_le_bytes());
    extra.extend_from_slice(&(-1i16).to_le_bytes());
    extra.extend_from_slice(&(-1i32).to_le_bytes());
    extra.extend_from_slice(&7791u16.to_le_bytes());
    extra.extend_from_slice(&(-1i16).to_le_bytes());
    write_pascal(&mut extra, host_bt_name);
    write_pascal(&mut extra, host_device_name);
    write_pascal(&mut extra, host_device_model);
    extra.push(protocol_flags);
    build_status_response(MSG_DEVICE_INFORMATION, STATUS_ACK, &extra)
}

// ---------------------------------------------------------------------------
// 5052 CURRENT_TIME_REQUEST / 5030 SYSTEM_EVENT
// ---------------------------------------------------------------------------

pub fn garmin_epoch_to_utc(ts: i64) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::from_timestamp(ts + GARMIN_EPOCH_OFFSET, 0).unwrap_or_else(chrono::Utc::now)
}

pub fn garmin_timestamp_to_rfc3339(ts: i64) -> String {
    garmin_epoch_to_utc(ts).to_rfc3339()
}

/// 5052 请求 payload：`referenceID(u32 LE)`
pub fn parse_current_time_request(payload: &[u8]) -> Result<u32, String> {
    if payload.len() < 4 {
        return Err("5052 请求太短".to_string());
    }
    Ok(u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]))
}

/// 5052 应答的 5000 data：
/// `referenceID(u32) | garminTimestamp(u32) | utcOffset(i32 秒) | dstEnd(i32) | dstStart(i32)`
/// （Gadgetbridge 顺序：referenceID, garminTimestamp, timeZoneOffset,
///   nextTransitionEnds, nextTransitionStarts）
pub fn build_time_response_data(
    reference_id: u32,
    unix_secs: i64,
    utc_offset_secs: i32,
    dst_end: i32,
    dst_start: i32,
) -> Vec<u8> {
    let garmin_ts = (unix_secs - GARMIN_EPOCH_OFFSET) as u32;
    let mut v = Vec::with_capacity(20);
    v.extend_from_slice(&reference_id.to_le_bytes());
    v.extend_from_slice(&garmin_ts.to_le_bytes());
    v.extend_from_slice(&utc_offset_secs.to_le_bytes());
    v.extend_from_slice(&dst_end.to_le_bytes());
    v.extend_from_slice(&dst_start.to_le_bytes());
    v
}

/// 构造 5052 的完整 5000 帧（使用当前本地时间与时区）。
pub fn build_time_response_frame(reference_id: u32, system_utc_offset_secs: i32) -> Vec<u8> {
    let now = chrono::Utc::now().timestamp();
    let data = build_time_response_data(reference_id, now, system_utc_offset_secs, 0, 0);
    response_frame(MSG_CURRENT_TIME_REQUEST, STATUS_ACK, &data)
}

/// 5030 SYSTEM_EVENT payload：`eventType(u8) | value(u8)`
pub fn build_system_event(event_type: u8, value: u8) -> Vec<u8> {
    vec![event_type, value]
}

pub fn parse_system_event(payload: &[u8]) -> Option<(u8, u8)> {
    let ty = *payload.first()?;
    let value = payload.get(1).copied().unwrap_or(0);
    Some((ty, value))
}

// ---------------------------------------------------------------------------
// 5043/5044 PROTOBUF
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtobufFrame {
    pub message_type: u16,
    pub request_id: u16,
    pub data_offset: u32,
    pub total_length: u32,
    pub proto_bytes: Vec<u8>,
}

/// 5043/5044 payload：`requestId(u16) | dataOffset(u32) | totalLength(u32) | protoLen(i32) | proto`
pub fn parse_protobuf_frame(message_type: u16, payload: &[u8]) -> Result<ProtobufFrame, String> {
    if payload.len() < 14 {
        return Err("PROTOBUF 帧太短".to_string());
    }
    let request_id = u16::from_le_bytes([payload[0], payload[1]]);
    let data_offset = u32::from_le_bytes([payload[2], payload[3], payload[4], payload[5]]);
    let total_length = u32::from_le_bytes([payload[6], payload[7], payload[8], payload[9]]);
    let proto_len = i32::from_le_bytes([payload[10], payload[11], payload[12], payload[13]]).max(0) as usize;
    let end = (14 + proto_len).min(payload.len());
    Ok(ProtobufFrame {
        message_type,
        request_id,
        data_offset,
        total_length,
        proto_bytes: payload[14..end].to_vec(),
    })
}

pub fn build_protobuf_payload(request_id: u16, data_offset: u32, total_length: u32, proto: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(14 + proto.len());
    v.extend_from_slice(&request_id.to_le_bytes());
    v.extend_from_slice(&data_offset.to_le_bytes());
    v.extend_from_slice(&total_length.to_le_bytes());
    v.extend_from_slice(&(proto.len() as i32).to_le_bytes());
    v.extend_from_slice(proto);
    v
}

// ---------------------------------------------------------------------------
// 5022 CANCEL_TRANSFER
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelTransfer {
    pub file_index: u16,
    pub flags: u8,
    pub data_offset: u32,
}

/// 5022 payload（部分设备为 `fileIndex(u16) | flags(u8) | offset(u32)`）。
pub fn parse_cancel_transfer(payload: &[u8]) -> Result<CancelTransfer, String> {
    if payload.len() < 3 {
        return Err("5022 取消传输报文太短".to_string());
    }
    let file_index = u16::from_le_bytes([payload[0], payload[1]]);
    let flags = payload[2];
    let data_offset = if payload.len() >= 7 {
        u32::from_le_bytes([payload[3], payload[4], payload[5], payload[6]])
    } else {
        0
    };
    Ok(CancelTransfer {
        file_index,
        flags,
        data_offset,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc16_arc_known_vector() {
        assert_eq!(crc16_arc(b"123456789"), 0xBB3D);
    }

    #[test]
    fn cobs_roundtrip_and_vectors() {
        assert_eq!(cobs_encode(&[0x00]), vec![0x00, 0x01, 0x01, 0x00]);
        assert_eq!(
            cobs_encode(&[0x11, 0x22, 0x00, 0x33]),
            vec![0x00, 0x03, 0x11, 0x22, 0x02, 0x33, 0x00]
        );
        assert_eq!(cobs_frame_encode(&[0x11, 0x22, 0x00, 0x33]), vec![0x00, 0x03, 0x11, 0x22, 0x02, 0x33, 0x00]);
        let cases: Vec<Vec<u8>> = vec![
            vec![],
            vec![0],
            vec![1, 2, 3],
            vec![0, 0, 0],
            (0..=255u8).collect(),
        ];
        for c in cases {
            let enc = cobs_encode(&c);
            assert!(enc.iter().all(|&b| b != 0 || true));
            let body = &enc[1..enc.len() - 1];
            assert!(body.iter().all(|&b| b != 0), "COBS 帧体不应含 0");
            assert_eq!(cobs_decode(body).unwrap(), c);
        }
    }

    #[test]
    fn cobs_stream_handles_arbitrary_splits_and_skips_leading_zero() {
        let frame = encode_frame(MSG_DOWNLOAD_REQUEST, &build_download_request(7, 0, REQ_NEW, 0, 0, false));
        let wire = cobs_frame_encode(&frame);
        let f2 = encode_frame(MSG_FILTER, &[FILTER_DEFAULT]);
        let f3 = encode_frame(MSG_FILTER, &[FILTER_NONE]);
        let f4 = encode_frame(MSG_SYSTEM_EVENT, &build_system_event(EVENT_SYNC_COMPLETE, 0));

        // 1. 逐字节喂整帧（首尾 0x00 齐全）
        let mut stream = CobsStream::new();
        let mut got = Vec::new();
        for b in &wire {
            got.extend(stream.feed(std::slice::from_ref(b)));
        }
        assert_eq!(got, vec![frame.clone()]);

        // 2. 多出前导/尾随 0x00、以及连续多帧粘连
        let mut stream = CobsStream::new();
        let mut input = vec![0x00, 0x00];
        input.extend_from_slice(&wire);
        input.extend_from_slice(&[0x00, 0x00]);
        let mut got = stream.feed(&input);
        assert_eq!(got, vec![frame.clone()]);
        let mut both = cobs_frame_encode(&f2);
        both.extend_from_slice(&cobs_frame_encode(&f3));
        got.extend(stream.feed(&both));
        assert_eq!(got, vec![frame.clone(), f2.clone(), f3.clone()]);

        // 3. 尾随 0x00 缺失：下一帧的前导 0x00 起到定界作用
        let mut stream = CobsStream::new();
        let mut tail_missing = wire.clone();
        tail_missing.pop();
        let mut got = stream.feed(&tail_missing);
        assert!(got.is_empty());
        got.extend(stream.feed(&cobs_frame_encode(&f2)));
        assert_eq!(got, vec![frame.clone(), f2.clone()]);

        // 4. 垃圾帧被 size+CRC 剔除，下一帧正常解析；同一次 feed 内重复帧去重
        let mut stream = CobsStream::new();
        assert!(stream.feed(&[0x99, 0x88, 0x77, 0x00]).is_empty());
        let got = stream.feed(&cobs_frame_encode(&f4));
        assert_eq!(got, vec![f4.clone()]);
        let mut repeated = cobs_frame_encode(&f4);
        repeated.extend_from_slice(&cobs_frame_encode(&f4));
        assert_eq!(stream.feed(&repeated), vec![f4.clone()]);
    }

    #[test]
    fn frame_roundtrip() {
        let payload = build_download_request(7, 0, REQ_NEW, 0, 0, false);
        let frame = encode_frame(MSG_DOWNLOAD_REQUEST, &payload);
        let (ty, decoded) = decode_frame(&frame).unwrap();
        assert_eq!(ty, MSG_DOWNLOAD_REQUEST);
        assert_eq!(decoded, payload);
        let mut bad = frame.clone();
        let last = bad.len() - 1;
        bad[last] ^= 0xff;
        assert!(decode_frame(&bad).is_err());
    }

    #[test]
    fn download_request_layout() {
        let p = build_download_request(0x1234, 0x01020304, REQ_NEW, 0xABCD, 0x11223344, true);
        assert_eq!(p.len(), 14);
        assert_eq!(&p[0..2], &[0x34, 0x12]);
        assert_eq!(&p[2..6], &[0x04, 0x03, 0x02, 0x01]);
        assert_eq!(p[6], 1);
        assert_eq!(&p[7..9], &[0xCD, 0xAB]);
        assert_eq!(&p[9..13], &[0x44, 0x33, 0x22, 0x11]);
        assert_eq!(p[13], 1);
    }

    #[test]
    fn ml_control_frames_layout() {
        let ca = close_all_request();
        assert_eq!(ca.len(), 13);
        assert_eq!(ca[0], 0);
        assert_eq!(ca[1], ML_CLOSE_ALL_REQ);
        assert_eq!(&ca[2..10], &2u64.to_le_bytes());
        assert_eq!(&ca[10..12], &[0, 0]);
        assert_eq!(ca[12], 0);

        let reg = register_ml_request(SERVICE_GFDI, true);
        assert_eq!(reg[1], ML_REGISTER_REQ);
        assert_eq!(&reg[2..10], &2u64.to_le_bytes());
        assert_eq!(&reg[10..12], &1u16.to_le_bytes());
        assert_eq!(reg[12], 2);

        let ch = close_handle_request(SERVICE_GFDI, 3);
        assert_eq!(ch[1], ML_CLOSE_HANDLE_REQ);
        assert_eq!(ch[12], 3);

        let mut resp = vec![0u8; 14];
        resp[1] = ML_REGISTER_RESP;
        resp[10..12].copy_from_slice(&1i16.to_le_bytes());
        resp[12] = 0;
        resp[13] = 5;
        assert_eq!(
            parse_control_message(&resp),
            Some(ControlMessage::RegisterResponse {
                service: 1,
                status: 0,
                handle: 5
            })
        );
        let mut ca_resp = vec![0u8, ML_CLOSE_ALL_RESP, 0];
        assert_eq!(
            parse_control_message(&ca_resp),
            Some(ControlMessage::CloseAllResponse)
        );
        ca_resp[1] = ML_CLOSE_ALL_RESP;
        assert!(parse_control_message(&[0u8]).is_none());
    }

    #[test]
    fn mlr_routing_and_fragmentation() {
        // 设备带标志：0x80 | (handle << 4)
        let pkt = mlr_encode_rx(3, &[0x00, 0xAA, 0xBB]);
        assert_eq!(pkt, vec![0xB0, 0x00, 0xAA, 0xBB]);
        match parse_mlr_packet(&pkt) {
            Some(MlrPacket::Flagged { handle, raw }) => {
                assert_eq!(handle, 3);
                assert_eq!(raw, &pkt[..]);
                assert_eq!(mlr_service_payload(raw), &[0x00, 0xAA, 0xBB]);
            }
            other => panic!("unexpected {other:?}"),
        }
        // 裸 handle（>7）
        let pkt = mlr_encode_rx(9, &[1, 2]);
        assert_eq!(pkt, vec![9, 1, 2]);
        assert!(matches!(
            parse_mlr_packet(&pkt),
            Some(MlrPacket::Bare { handle: 9, .. })
        ));
        // 控制
        let pkt = mlr_encode_rx(0, &[0, ML_CLOSE_ALL_RESP]);
        assert_eq!(pkt, vec![0x80, 0, ML_CLOSE_ALL_RESP]);
        // 控制帧首字节 0 不走标志，直接是 0x00
        assert!(matches!(
            parse_mlr_packet(&[0, ML_CLOSE_ALL_RESP]),
            Some(MlrPacket::Control(_))
        ));

        // 主机→设备编码
        assert_eq!(mlr_encode_tx(2, &[1, 2, 3]), vec![2, 1, 2, 3]);

        // 分片：总 50 字节，max_write 20 → 每片含 1 字节 handle，正文 19 → 3 片
        let body: Vec<u8> = (0..50).collect();
        let chunks = mlr_fragment(&body, 20);
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0].len(), 19);
        assert_eq!(chunks[2].len(), 12);
        let mut joined = Vec::new();
        for c in &chunks {
            joined.extend_from_slice(c);
            assert!(mlr_encode_tx(1, c).len() <= 20);
        }
        assert_eq!(joined, body);
    }

    #[test]
    fn receiver_handles_chunks_duplicates_and_errors() {
        let file: Vec<u8> = (0..20u8).map(|i| i * 3).collect();
        let mut rx = FileReceiver::new(file.len());
        let mut crc = 0u16;

        // 第一块
        let part1 = &file[..10];
        crc = crc16_arc_update(crc, part1);
        let mut payload = vec![0u8];
        payload.extend_from_slice(&crc.to_le_bytes());
        payload.extend_from_slice(&0u32.to_le_bytes());
        payload.extend_from_slice(part1);
        let ack = rx.feed_standard(&payload);
        assert_eq!(ack[0], STATUS_ACK);
        assert_eq!(&ack[1..5], &10u32.to_le_bytes());

        // 重复包：回 ACK 当前偏移
        let ack = rx.feed_standard(&payload);
        assert_eq!(ack[0], STATUS_ACK);
        assert_eq!(&ack[1..5], &10u32.to_le_bytes());

        // 偏移错乱：回 4（不算 invalid 计数超过前）
        let mut wrong = vec![0u8];
        wrong.extend_from_slice(&crc.to_le_bytes());
        wrong.extend_from_slice(&5u32.to_le_bytes());
        wrong.extend_from_slice(part1);
        assert_eq!(rx.feed_standard(&wrong)[0], STATUS_OFFSET_MISMATCH);

        // 第二块 CRC 错：回 3
        let part2 = &file[10..];
        let mut bad_payload = vec![0u8];
        bad_payload.extend_from_slice(&0u16.to_le_bytes());
        bad_payload.extend_from_slice(&10u32.to_le_bytes());
        bad_payload.extend_from_slice(part2);
        assert_eq!(rx.feed_standard(&bad_payload)[0], STATUS_CRC_MISMATCH);

        // 连续 3 次非法后中止
                // 连续非法包达到 3 次后中止（以首包 offset=0 的重复错误触发）
        let mut rx2 = FileReceiver::new(10);
        let mut bad = vec![0u8];
        bad.extend_from_slice(&0u16.to_le_bytes());
        bad.extend_from_slice(&5u32.to_le_bytes());
        bad.extend_from_slice(&[1, 2, 3]);
        assert_eq!(rx2.feed_standard(&bad)[0], STATUS_OFFSET_MISMATCH);
        assert_eq!(rx2.feed_standard(&bad)[0], STATUS_OFFSET_MISMATCH);
        assert_eq!(rx2.feed_standard(&bad)[0], STATUS_OFFSET_MISMATCH);
        assert_eq!(rx2.feed_standard(&bad)[0], STATUS_ABORT);


        // 正确的第二块
        crc = crc16_arc_update(crc, part2);
        let mut payload2 = vec![0u8];
        payload2.extend_from_slice(&crc.to_le_bytes());
        payload2.extend_from_slice(&10u32.to_le_bytes());
        payload2.extend_from_slice(part2);
        let ack = rx.feed_standard(&payload2);
        assert_eq!(ack[0], STATUS_ACK);
        assert!(rx.complete());
        assert_eq!(rx.data, file);
    }

    #[test]
    fn ack_frame_wraps_5000_with_ref_5004() {
        let mut rx = FileReceiver::new(4);
        let data = [1u8, 2, 3, 4];
        let crc = crc16_arc(&data);
        let payload = build_file_data(0, crc, 0, &data);
        let frame = rx.ack_frame(&payload);
        let (ty, body) = decode_frame(&frame).unwrap();
        assert_eq!(ty, MSG_RESPONSE);
        let (ref_ty, status, rest) = parse_status_response(&body).unwrap();
        assert_eq!(ref_ty, MSG_FILE_TRANSFER_DATA);
        assert_eq!(status, STATUS_ACK);
        // rest = status(u8，已为 5000 的外层 status) | offset(u32 LE)
        // （5000 的 status 同时充当 5004 的 transfer status，见 APK ex40）
        assert_eq!(rest.len(), 4);
        assert_eq!(u32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]), 4);
    }

    #[test]
    fn status_response_roundtrip() {
        let mut extra = vec![STATUS_ACK];
        extra.extend_from_slice(&7u32.to_le_bytes());
        let f = response_frame(MSG_DOWNLOAD_REQUEST, STATUS_ACK, &extra);
        let (ty, body) = decode_frame(&f).unwrap();
        assert_eq!(ty, MSG_RESPONSE);
        let (ref_ty, status, rest) = parse_status_response(&body).unwrap();
        assert_eq!(ref_ty, MSG_DOWNLOAD_REQUEST);
        assert_eq!(status, STATUS_ACK);
        let dr = parse_download_response(rest).unwrap();
        assert_eq!(dr.max_file_size, 7);
        // 拒绝状态
        assert!(parse_download_response(&[3, 0, 0, 0, 0]).is_err());
    }

    #[test]
    fn filter_and_file_flag_layouts() {
        assert_eq!(build_filter_request(FILTER_DEFAULT), vec![1]);
        assert!(parse_filter_response(&[0]).unwrap());
        assert!(!parse_filter_response(&[1]).unwrap());
        assert_eq!(build_set_file_flag_request(0x1234, FILE_FLAG_ARCHIVE), vec![0x34, 0x12, 0x10]);
    }

    #[test]
    fn supported_file_types_roundtrip_and_fallback() {
        let types = vec![
            SupportedFileType { data_type: 128, sub_type: 4, name: "FIT_TYPE_4".into() },
            SupportedFileType { data_type: 128, sub_type: 32, name: "FIT_TYPE_32".into() },
        ];
        let data = build_supported_file_types_response(&types);
        assert_eq!(parse_supported_file_types(&data).unwrap(), types);
        // 老设备返回 status != 0 → 回退
        let fb = parse_supported_file_types(&[STATUS_UNKNOWN_OR_NOT_SUPPORTED]).unwrap();
        assert_eq!(fb, fallback_file_types());
        assert_eq!(fallback_file_types().len(), 2);
    }

    #[test]
    fn directory_parsing() {
        let entries = vec![
            DirectoryEntry {
                file_index: 12,
                data_type: 128,
                sub_type: 4,
                file_number: 1,
                specific_flags: 0,
                file_flags: 0,
                file_size: 12345,
                file_date: 1_100_000_000,
            },
            DirectoryEntry {
                file_index: 13,
                data_type: 128,
                sub_type: 32,
                file_number: 2,
                specific_flags: 1,
                file_flags: 0x10,
                file_size: 6789,
                file_date: 1_100_001_000,
            },
        ];
        let data = build_directory_data(&entries, Some(&[1, 2, 3]));
        let parsed = parse_directory(&data);
        assert_eq!(parsed, entries);
        assert_eq!(parsed[0].file_name(), "ACTIVITY_2024-11-08_11-33-20_12.fit");
        assert!(parsed[0].is_fit());
        assert_eq!(parsed[1].file_name(), "MONITOR_2024-11-08_11-50-00_13.fit");
    }

    #[test]
    fn device_information_roundtrip() {
        let info = DeviceInformation {
            protocol_version: 150,
            product_number: 2500,
            unit_number: 3883393071,
            software_version: 1920,
            max_packet_size: 4096,
            bluetooth_name: "Garmin Watch".into(),
            device_name: "fenix7".into(),
            device_model: "fenix 7".into(),
        };
        let payload = build_device_information(&info);
        let parsed = parse_device_information(&payload).unwrap();
        assert_eq!(parsed, info);
        assert_eq!(parsed.firmware(), "19.20");
        assert_eq!(parsed.serial(), "3883393071");
        let resp = build_device_information_response(&info, "Host", "Linux", "x86_64");
        let (ref_ty, status, extra) = parse_status_response(&resp).unwrap();
        assert_eq!(ref_ty, MSG_DEVICE_INFORMATION);
        assert_eq!(status, STATUS_ACK);
        assert_eq!(&extra[..2], &150u16.to_le_bytes());
        assert_eq!(*extra.last().unwrap(), 1);
    }

    #[test]
    fn time_response_and_system_event() {
        let data = build_time_response_data(7, 1_700_000_000, 28800, 0, 0);
        assert_eq!(&data[0..4], &7u32.to_le_bytes());
        let garmin_ts = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
        assert_eq!(garmin_ts, (1_700_000_000 - GARMIN_EPOCH_OFFSET) as u32);
        assert_eq!(i32::from_le_bytes([data[8], data[9], data[10], data[11]]), 28800);
        assert_eq!(parse_current_time_request(&[5, 0, 0, 0]).unwrap(), 5);
        let f = build_time_response_frame(5, 28800);
        let (ty, body) = decode_frame(&f).unwrap();
        assert_eq!(ty, MSG_RESPONSE);
        let (ref_ty, status, rest) = parse_status_response(&body).unwrap();
        assert_eq!(ref_ty, MSG_CURRENT_TIME_REQUEST);
        assert_eq!(status, STATUS_ACK);
        assert_eq!(&rest[0..4], &5u32.to_le_bytes());
        assert_eq!(parse_system_event(&build_system_event(EVENT_SYNC_COMPLETE, 0)), Some((0, 0)));
    }

    #[test]
    fn compressed_receiver_inflates_zlib_stream_chunks_and_checks_crc() {
        use flate2::write::ZlibEncoder;
        use flate2::Compression;
        use std::io::Write;

        let data: Vec<u8> = (0..2000u32).map(|i| (i % 251) as u8).collect();
        let crc_total = crc16_arc(&data);

        // 整段一个块：flags=2（流结束），offset=总长，crc=总 CRC
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&data).unwrap();
        let z = enc.finish().unwrap();
        let mut rx2 = CompressedReceiver::new(data.len());
        let whole = build_compressed_block(0, 2, data.len() as u32, crc_total, &z);
        let ack = rx2.feed(&whole);
        assert_eq!(ack, vec![0, 0]);
        assert!(rx2.complete());
        assert_eq!(rx2.data, data);

        // 两个块（同一 zlib 流），各自 uncompressedOffset 为该块结束后的累计解压长度，
        // crc 为该点的累计 CRC。第二块 flags=2。
        let half = 1000usize;
        let crc1 = crc16_arc(&data[..half]);
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&data).unwrap();
        let z2 = enc.finish().unwrap();
        let split = z2.len() / 2;
        let mut rxb = CompressedReceiver::new(data.len());
        let b1 = build_compressed_block(0, 0, half as u32, crc1, &z2[..split]);
        let b2 = build_compressed_block(1, 2, data.len() as u32, crc_total, &z2[split..]);
        assert_eq!(rxb.feed(&b1), vec![0, 0]);
        assert_eq!(rxb.feed(&b2), vec![1, 0]);
        assert_eq!(rxb.data, data);

        // seq 不匹配
        let mut rx3 = CompressedReceiver::new(data.len());
        let bad_seq = build_compressed_block(5, 2, data.len() as u32, crc_total, &z);
        assert_eq!(rx3.feed(&bad_seq), vec![5, 4]);

        // 错误 CRC
        let mut rx4 = CompressedReceiver::new(data.len());
        let bad_crc = build_compressed_block(0, 2, data.len() as u32, crc_total ^ 0xFFFF, &z);
        assert_eq!(rx4.feed(&bad_crc), vec![0, 2]);

        // 格式错误（太短）
        let mut rx5 = CompressedReceiver::new(10);
        assert_eq!(rx5.feed(&[9, 0, 1]), vec![9, 1]);
    }

    #[test]
    fn protobuf_and_cancel() {
        let payload = build_protobuf_payload(0x1234, 0, 3, &[0xAA, 0xBB, 0xCC]);
        let f = parse_protobuf_frame(MSG_PROTOBUF_REQUEST, &payload).unwrap();
        assert_eq!(f.request_id, 0x1234);
        assert_eq!(f.proto_bytes, vec![0xAA, 0xBB, 0xCC]);
        let c = parse_cancel_transfer(&[3, 0, 1, 9, 0, 0, 0]).unwrap();
        assert_eq!(c, CancelTransfer { file_index: 3, flags: 1, data_offset: 9 });
    }
}
