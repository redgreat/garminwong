//! FIT 二进制解析与归一化。
//!
//! - 校验 FIT header（12/14 字节，`.FIT` 魔数，data_size）
//! - 逐条解析 definition / data / compressed timestamp 记录，支持小端与大端
//! - 按 FIT 基础类型解码字段值并过滤 invalid 值
//! - 从 record / session / activity / event / monitoring / stress / spo2 / respiration
//!   等消息归一化出消费端可直接入库的 JSON
//!
//! FIT 时间戳以 1989-12-31T00:00:00Z 为纪元（与 Garmin 设备时间偏移 631065600 一致）。

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// FIT 纪元相对 Unix 纪元的秒数（1989-12-31T00:00:00Z）。
pub const FIT_EPOCH_OFFSET: i64 = 631_065_600;

pub fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    let out = hasher.finalize();
    let mut s = String::with_capacity(out.len() * 2);
    for b in out {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// FIT header: byte 0 = header size (12/14), bytes 4..8 = data size (LE), bytes 8..12 = ".FIT"。
pub fn validate_header(data: &[u8]) -> Result<(), String> {
    if data.len() < 12 {
        return Err(format!("FIT 文件太短: {} 字节", data.len()));
    }
    let header_size = data[0] as usize;
    if header_size < 12 || header_size > 14 {
        return Err(format!("FIT header size 非法: {header_size}"));
    }
    if &data[8..12] != b".FIT" {
        return Err("缺少 .FIT 魔数".to_string());
    }
    if data.len() < header_size {
        return Err("FIT 文件头不完整".to_string());
    }
    let data_size = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
    let expected = header_size
        .checked_add(data_size)
        .ok_or_else(|| "FIT data size 溢出".to_string())?;
    if data.len() < expected {
        return Err(format!(
            "FIT 数据不完整: 需要至少 {expected} 字节，实际 {} 字节",
            data.len()
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 基础类型
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum FitValue {
    Number(f64),
    Text(String),
    Bytes(Vec<u8>),
}

impl FitValue {
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            FitValue::Number(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            FitValue::Text(s) => Some(s),
            _ => None,
        }
    }
}

/// 解码 FIT 基础类型；返回 None 表示 invalid 或不支持的类型。
fn decode_base_type(base_type: u8, raw: &[u8], little_endian: bool) -> Option<FitValue> {
    let get_u16 = |b: &[u8]| {
        if little_endian {
            u16::from_le_bytes([b[0], b[1]])
        } else {
            u16::from_be_bytes([b[0], b[1]])
        }
    };
    let get_u32 = |b: &[u8]| {
        if little_endian {
            u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        } else {
            u32::from_be_bytes([b[0], b[1], b[2], b[3]])
        }
    };
    let get_u64 = |b: &[u8]| {
        let mut a = [0u8; 8];
        if little_endian {
            a.copy_from_slice(&b[..8]);
        } else {
            for i in 0..8 {
                a[i] = b[7 - i];
            }
        }
        u64::from_le_bytes(a)
    };
    match base_type & 0x7f {
        0x00 | 0x02 => {
            // enum / uint8
            if raw.len() >= 1 && raw[0] != 0xff {
                Some(FitValue::Number(raw[0] as f64))
            } else {
                None
            }
        }
        0x01 => {
            // sint8
            if raw.len() >= 1 && raw[0] != 0x7f {
                Some(FitValue::Number((raw[0] as i8) as f64))
            } else {
                None
            }
        }
        0x03 => {
            // sint16
            if raw.len() >= 2 {
                let v = get_u16(raw) as i16;
                if v != i16::MAX {
                    return Some(FitValue::Number(v as f64));
                }
            }
            None
        }
        0x04 => {
            // uint16
            if raw.len() >= 2 {
                let v = get_u16(raw);
                if v != u16::MAX {
                    return Some(FitValue::Number(v as f64));
                }
            }
            None
        }
        0x05 => {
            // sint32
            if raw.len() >= 4 {
                let v = get_u32(raw) as i32;
                if v != i32::MAX {
                    return Some(FitValue::Number(v as f64));
                }
            }
            None
        }
        0x06 => {
            // uint32
            if raw.len() >= 4 {
                let v = get_u32(raw);
                if v != u32::MAX {
                    return Some(FitValue::Number(v as f64));
                }
            }
            None
        }
        0x07 => {
            // string (null-terminated)
            let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
            Some(FitValue::Text(
                String::from_utf8_lossy(&raw[..end]).trim().to_string(),
            ))
        }
        0x08 => {
            // float32
            if raw.len() >= 4 {
                let v = f32::from_bits(get_u32(raw));
                if v.is_finite() {
                    return Some(FitValue::Number(v as f64));
                }
            }
            None
        }
        0x09 => {
            // float64
            if raw.len() >= 8 {
                let v = f64::from_bits(get_u64(raw));
                if v.is_finite() {
                    return Some(FitValue::Number(v));
                }
            }
            None
        }
        0x0a => {
            // uint8z
            if raw.len() >= 1 && raw[0] != 0 {
                Some(FitValue::Number(raw[0] as f64))
            } else {
                None
            }
        }
        0x0b => {
            // uint16z
            if raw.len() >= 2 {
                let v = get_u16(raw);
                if v != 0 {
                    return Some(FitValue::Number(v as f64));
                }
            }
            None
        }
        0x0c => {
            // uint32z
            if raw.len() >= 4 {
                let v = get_u32(raw);
                if v != 0 {
                    return Some(FitValue::Number(v as f64));
                }
            }
            None
        }
        0x0d => Some(FitValue::Bytes(raw.to_vec())), // byte
        0x0e => {
            // sint64
            if raw.len() >= 8 {
                let v = get_u64(raw) as i64;
                if v != i64::MAX {
                    return Some(FitValue::Number(v as f64));
                }
            }
            None
        }
        0x0f | 0x10 => {
            // uint64 / uint64z
            if raw.len() >= 8 {
                let v = get_u64(raw);
                if v != u64::MAX && (base_type != 0x10 || v != 0) {
                    return Some(FitValue::Number(v as f64));
                }
            }
            None
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// 记录解析
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct FieldDef {
    field_num: u8,
    size: u8,
    base_type: u8,
}

#[derive(Debug, Clone)]
struct Definition {
    global_num: u16,
    little_endian: bool,
    fields: Vec<FieldDef>,
}

#[derive(Debug, Clone)]
pub struct FitRecord {
    pub global_num: u16,
    pub local_num: u8,
    pub fields: BTreeMap<u8, FitValue>,
}

impl FitRecord {
    pub fn num(&self, field: u8) -> Option<f64> {
        self.fields.get(&field).and_then(|v| v.as_f64())
    }

    pub fn text(&self, field: u8) -> Option<&str> {
        self.fields.get(&field).and_then(|v| v.as_str())
    }
}

#[derive(Debug, Clone, Default)]
pub struct FitData {
    pub records: Vec<FitRecord>,
    pub crc: Option<u16>,
}

/// FIT 时间戳 → RFC3339（UTC）。
pub fn fit_time_rfc3339(fit_ts: f64) -> String {
    let secs = (fit_ts as i64) + FIT_EPOCH_OFFSET;
    chrono::DateTime::<chrono::Utc>::from_timestamp(secs, 0)
        .map(|d| d.to_rfc3339())
        .unwrap_or_default()
}

/// FIT 时间戳 → Unix 秒。
pub fn fit_time_unix(fit_ts: f64) -> i64 {
    (fit_ts as i64) + FIT_EPOCH_OFFSET
}

/// 半圆（semicircles）→ 十进制度。
pub fn semicircles_to_degrees(v: f64) -> f64 {
    v * 180.0 / (1u64 << 31) as f64
}

/// 解析完整 FIT 文件（含 header 与定义/数据记录）。
pub fn parse(data: &[u8]) -> Result<FitData, String> {
    validate_header(data)?;
    let header_size = data[0] as usize;
    let data_size = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
    let body_end = header_size + data_size;
    let crc = if data.len() >= body_end + 2 {
        Some(u16::from_le_bytes([data[body_end], data[body_end + 1]]))
    } else {
        None
    };

    let mut pos = header_size;
    let mut defs: BTreeMap<u8, Definition> = BTreeMap::new();
    // 压缩时间戳状态：每个 local 消息类型保存 (base_timestamp, prev_offset)
    let mut compressed: BTreeMap<u8, (u32, u8)> = BTreeMap::new();
    let mut out = FitData { records: Vec::new(), crc };

    while pos < body_end {
        let header = data[pos];
        pos += 1;
        let compressed_ts = (header & 0x80) != 0;
        let is_definition = (header & 0x40) != 0;
        let is_developer = (header & 0x20) != 0;
        let local_num = if compressed_ts {
            (header >> 5) & 0x03
        } else {
            header & 0x0f
        };

        if compressed_ts {
            let offset = header & 0x1f;
            let Some(def) = defs.get(&local_num) else {
                return Err(format!("压缩时间戳引用未定义的 local 消息 {local_num}"));
            };
            let base = compressed.entry(local_num).or_insert((0, offset));
            let delta = offset.wrapping_sub(base.1) & 0x1f;
            base.0 = base.0.wrapping_add(delta as u32);
            base.1 = offset;
            let mut fields = BTreeMap::new();
            fields.insert(253, FitValue::Number(base.0 as f64));
            out.records.push(FitRecord {
                global_num: def.global_num,
                local_num,
                fields,
            });
            // 压缩时间戳替代了 field 253（timestamp），其余字段按 definition 读取
            let field_bytes = read_definition_fields_skip_timestamp(data, &mut pos, def)?;
            if let Some(last) = out.records.last_mut() {
                last.fields.extend(field_bytes);
            }
            continue;
        }

        if is_definition {
            if pos + 5 > body_end {
                return Err("FIT definition 记录被截断".to_string());
            }
            let reserved = data[pos];
            let arch = data[pos + 1];
            let global_num = if arch == 0 {
                u16::from_le_bytes([data[pos + 2], data[pos + 3]])
            } else {
                u16::from_be_bytes([data[pos + 2], data[pos + 3]])
            };
            let n_fields = data[pos + 4] as usize;
            pos += 5;
            let mut fields = Vec::with_capacity(n_fields);
            for _ in 0..n_fields {
                if pos + 3 > body_end {
                    return Err("FIT definition 字段被截断".to_string());
                }
                fields.push(FieldDef {
                    field_num: data[pos],
                    size: data[pos + 1],
                    base_type: data[pos + 2],
                });
                pos += 3;
            }
            // 开发者字段（按规范在普通字段之后）
            if (reserved & 0x80) != 0 || is_developer {
                if pos >= body_end {
                    return Err("FIT definition 缺少开发者字段数量".to_string());
                }
                let n_dev = data[pos] as usize;
                pos += 1;
                pos += n_dev.saturating_mul(3).min(body_end - pos);
            }
            defs.insert(local_num, Definition {
                global_num,
                little_endian: arch == 0,
                fields,
            });
            compressed.remove(&local_num);
            continue;
        }

        let Some(def) = defs.get(&local_num) else {
            return Err(format!("FIT data 引用未定义的 local 消息 {local_num}"));
        };
        let fields = read_definition_fields(data, &mut pos, def)?;
        // 记录该 local 消息最近一次绝对时间戳，供后续压缩时间戳作为基准
        if let Some(ts) = fields.get(&253).and_then(|v| v.as_f64()) {
            let ts = ts as u32;
            if ts > 0 {
                compressed.insert(local_num, (ts, (ts & 0x1f) as u8));
            }
        }
        out.records.push(FitRecord {
            global_num: def.global_num,
            local_num,
            fields,
        });
    }
    Ok(out)
}

fn read_definition_fields_skip_timestamp(
    data: &[u8],
    pos: &mut usize,
    def: &Definition,
) -> Result<BTreeMap<u8, FitValue>, String> {
    let mut out = BTreeMap::new();
    for f in &def.fields {
        // 压缩时间戳已替代 field 253：字节流中不再有该字段，直接跳过（不推进 pos）
        if f.field_num == 253 {
            continue;
        }
        let size = f.size as usize;
        if *pos + size > data.len() {
            return Err(format!("FIT 字段 {} 越界", f.field_num));
        }
        if let Some(v) = decode_base_type(f.base_type, &data[*pos..*pos + size], def.little_endian) {
            out.insert(f.field_num, v);
        }
        *pos += size;
    }
    Ok(out)
}

fn read_definition_fields(
    data: &[u8],
    pos: &mut usize,
    def: &Definition,
) -> Result<BTreeMap<u8, FitValue>, String> {
    let mut out = BTreeMap::new();
    for f in &def.fields {
        let size = f.size as usize;
        if *pos + size > data.len() {
            return Err(format!("FIT 字段 {} 越界", f.field_num));
        }
        let raw = &data[*pos..*pos + size];
        *pos += size;
        if let Some(v) = decode_base_type(f.base_type, raw, def.little_endian) {
            out.insert(f.field_num, v);
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// 归一化消息
// ---------------------------------------------------------------------------

/// 把一个 FIT 文件的parse结果归一化成消费端可直接使用的 payload 列表。
/// 返回 `Vec<(msg_type, payload)>`，每个 payload 自带 `file_key` 与 `synced_at` 由上层信封补齐。
pub fn normalize(file_key: &str, fit: &FitData) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    let mut count = 0usize;
    let mut first_ts: Option<f64> = None;
    let mut last_ts: Option<f64> = None;

    // activity.summary：优先取 session(18)，其次 activity(34)
    let mut summary: Option<Value> = None;
    for rec in &fit.records {
        if let Some(ts) = rec.num(253).or_else(|| rec.num(0)) {
            if first_ts.is_none() || ts < first_ts.unwrap() {
                first_ts = Some(ts);
            }
            if last_ts.is_none() || ts > last_ts.unwrap() {
                last_ts = Some(ts);
            }
        }
        if rec.global_num == 18 {
            let mut obj = base_summary(rec, "session");
            if let Some(sport) = rec.num(6) {
                obj["sport"] = json!(sport);
            }
            if let Some(laps) = rec.num(27) {
                obj["num_laps"] = json!(laps);
            }
            summary = Some(obj);
        } else if rec.global_num == 34 && summary.is_none() {
            summary = Some(base_summary(rec, "activity"));
        }
    }
    let summary = summary.unwrap_or_else(|| {
        json!({
            "kind": "activity",
            "start_time": first_ts.map(fit_time_rfc3339),
            "end_time": last_ts.map(fit_time_rfc3339),
        })
    });
    out.push(("activity.summary".to_string(), with_file_key(file_key, summary)));
    count += 1;

    // activity.track：record(20) 的 GPS/心率/速度/踏频/功率/高度
    let mut track = Vec::new();
    for rec in &fit.records {
        if rec.global_num != 20 {
            continue;
        }
        let Some(ts) = rec.num(253).or_else(|| rec.num(0)) else {
            continue;
        };
        let mut pt = serde_json::Map::new();
        pt.insert("t".to_string(), json!(fit_time_rfc3339(ts)));
        pt.insert("ts".to_string(), json!(fit_time_unix(ts)));
        if let Some(v) = rec.num(1) {
            pt.insert("lat".to_string(), json!(round6(semicircles_to_degrees(v))));
        }
        if let Some(v) = rec.num(2) {
            pt.insert("lon".to_string(), json!(round6(semicircles_to_degrees(v))));
        }
        if let Some(v) = rec.num(73).or_else(|| rec.num(78)) {
            pt.insert("ele".to_string(), json!(round3(v / 1000.0)));
        }
        if let Some(v) = rec.num(4) {
            pt.insert("hr".to_string(), json!(v));
        }
        if let Some(v) = rec.num(78).or_else(|| rec.num(13)) {
            pt.insert("speed".to_string(), json!(round3(v / 1000.0)));
        }
        if let Some(v) = rec.num(5) {
            pt.insert("cadence".to_string(), json!(v));
        }
        if let Some(v) = rec.num(6) {
            pt.insert("power".to_string(), json!(v));
        }
        if let Some(v) = rec.num(12) {
            pt.insert("temp".to_string(), json!(v));
        }
        track.push(Value::Object(pt));
    }
    if !track.is_empty() {
        out.push((
            "activity.track".to_string(),
            with_file_key(file_key, json!({ "points": track, "count": track.len() })),
        ));
        count += 1;
    }

    // monitor.samples：monitoring(103)/monitoring_info(104)/stress_level(275)/spo2(269)/respiration(297)
    let mut samples = Vec::new();
    for rec in &fit.records {
        match rec.global_num {
            103 | 104 | 275 | 269 | 297 => {
                let Some(ts) = rec.num(253).or_else(|| rec.num(0)) else {
                    continue;
                };
                let mut s = serde_json::Map::new();
                s.insert("t".to_string(), json!(fit_time_rfc3339(ts)));
                s.insert("ts".to_string(), json!(fit_time_unix(ts)));
                match rec.global_num {
                    104 => {
                        s.insert("source".to_string(), json!("monitoring_info"));
                        if let Some(v) = rec.num(5) { s.insert("distance".to_string(), json!(round3(v))); }
                        if let Some(v) = rec.num(6) { s.insert("steps".to_string(), json!(v)); }
                        if let Some(v) = rec.num(7) { s.insert("active_time".to_string(), json!(v)); }
                        if let Some(v) = rec.num(8) { s.insert("calories".to_string(), json!(v)); }
                    }
                    275 => {
                        s.insert("source".to_string(), json!("stress"));
                        if let Some(v) = rec.num(1) { s.insert("stress".to_string(), json!(v)); }
                    }
                    269 => {
                        s.insert("source".to_string(), json!("spo2"));
                        if let Some(v) = rec.num(1) { s.insert("spo2".to_string(), json!(v)); }
                        if let Some(v) = rec.num(2) { s.insert("hr".to_string(), json!(v)); }
                    }
                    297 => {
                        s.insert("source".to_string(), json!("respiration"));
                        if let Some(v) = rec.num(1) { s.insert("respiration".to_string(), json!(round3(v / 100.0))); }
                    }
                    _ => {
                        s.insert("source".to_string(), json!("monitoring"));
                        if let Some(v) = rec.num(1) { s.insert("event_type".to_string(), json!(v)); }
                        if let Some(v) = rec.num(3) { s.insert("value".to_string(), json!(v)); }
                    }
                }
                samples.push(Value::Object(s));
            }
            _ => {}
        }
    }
    if !samples.is_empty() {
        out.push((
            "monitor.samples".to_string(),
            with_file_key(file_key, json!({ "samples": samples, "count": samples.len() })),
        ));
        count += 1;
    }

    // sleep.stages / sleep.summary：event(21) 中 event=74(SLEEP)，data(4) = 阶段
    let mut stages = Vec::new();
    for rec in &fit.records {
        if rec.global_num != 21 || rec.num(1) != Some(74.0) {
            continue;
        }
        let Some(ts) = rec.num(253).or_else(|| rec.num(0)) else {
            continue;
        };
        let stage = rec.num(4).unwrap_or(0.0);
        stages.push(json!({
            "t": fit_time_rfc3339(ts),
            "ts": fit_time_unix(ts),
            "stage": sleep_stage_name(stage),
            "stage_code": stage,
        }));
    }
    if !stages.is_empty() {
        let mut total = 0i64;
        for w in stages.windows(2) {
            total += (w[1]["ts"].as_i64().unwrap_or(0) - w[0]["ts"].as_i64().unwrap_or(0)).max(0);
        }
        out.push((
            "sleep.stages".to_string(),
            with_file_key(file_key, json!({ "stages": stages, "count": stages.len() })),
        ));
        out.push((
            "sleep.summary".to_string(),
            with_file_key(file_key, json!({
                "start_time": stages[0]["t"],
                "end_time": stages.last().unwrap()["t"],
                "duration_sec": total,
                "stage_count": stages.len(),
            })),
        ));
        count += 2;
    }

    // hrv.summary：HRV 消息（344 hrv_value / 362 hrv_summary / 其他带 field 1 的 hrv_*）
    let mut hrv = Vec::new();
    for rec in &fit.records {
        let is_hrv = matches!(rec.global_num, 344 | 362)
            || rec.text(0).map(|s| s.to_lowercase().contains("hrv")).unwrap_or(false);
        if !is_hrv {
            continue;
        }
        let Some(ts) = rec.num(253).or_else(|| rec.num(0)) else {
            continue;
        };
        let value = rec.num(1).or_else(|| rec.num(2));
        if let Some(v) = value {
            hrv.push(json!({ "t": fit_time_rfc3339(ts), "ts": fit_time_unix(ts), "hrv_ms": v }));
        }
    }
    if !hrv.is_empty() {
        let avg = hrv.iter().filter_map(|x| x["hrv_ms"].as_f64()).sum::<f64>() / hrv.len() as f64;
        out.push((
            "hrv.summary".to_string(),
            with_file_key(file_key, json!({
                "count": hrv.len(),
                "avg_hrv_ms": round3(avg),
                "samples": hrv,
            })),
        ));
        count += 1;
    }

    // 兜底：文件里没识别出任何结构化数据，至少发一个文件摘要，避免消费端收不到任何消息
    if count == 0 {
        out.push((
            "fit.meta".to_string(),
            with_file_key(file_key, json!({
                "records": fit.records.len(),
                "first_time": first_ts.map(fit_time_rfc3339),
                "last_time": last_ts.map(fit_time_rfc3339),
            })),
        ));
    }
    out
}

fn with_file_key(file_key: &str, mut value: Value) -> Value {
    if let Some(map) = value.as_object_mut() {
        map.insert("file_key".to_string(), json!(file_key));
    }
    value
}

fn base_summary(rec: &FitRecord, kind: &str) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("kind".to_string(), json!(kind));
    if let Some(ts) = rec.num(253) {
        obj.insert("timestamp".to_string(), json!(fit_time_rfc3339(ts)));
    }
    if let Some(ts) = rec.num(3).or_else(|| rec.num(0)) {
        obj.insert("start_time".to_string(), json!(fit_time_rfc3339(ts)));
        obj.insert("start_ts".to_string(), json!(fit_time_unix(ts)));
    }
    if let Some(ts) = rec.num(9) {
        obj.insert("total_timer_time".to_string(), json!(round3(ts)));
    }
    if let Some(ts) = rec.num(8) {
        obj.insert("total_elapsed_time".to_string(), json!(round3(ts)));
    }
    if let Some(v) = rec.num(10) { obj.insert("total_distance".to_string(), json!(round3(v))); }
    if let Some(v) = rec.num(13) { obj.insert("total_calories".to_string(), json!(v)); }
    if let Some(v) = rec.num(15) { obj.insert("avg_speed".to_string(), json!(round3(v))); }
    if let Some(v) = rec.num(16) { obj.insert("max_speed".to_string(), json!(round3(v))); }
    if let Some(v) = rec.num(17) { obj.insert("avg_heart_rate".to_string(), json!(v)); }
    if let Some(v) = rec.num(18) { obj.insert("max_heart_rate".to_string(), json!(v)); }
    if let Some(v) = rec.num(23) { obj.insert("total_ascent".to_string(), json!(v)); }
    if let Some(v) = rec.num(24) { obj.insert("total_descent".to_string(), json!(v)); }
    Value::Object(obj)
}

fn sleep_stage_name(code: f64) -> &'static str {
    match code as i64 {
        0 => "awake",
        1 => "light",
        2 => "deep",
        3 => "rem",
        4 => "sleep",
        _ => "unknown",
    }
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn round6(v: f64) -> f64 {
    (v * 1_000_000.0).round() / 1_000_000.0
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn fake_fit(payload_len: usize) -> Vec<u8> {
        let mut v = vec![0u8; 12 + payload_len];
        v[0] = 12;
        v[4..8].copy_from_slice(&(payload_len as u32).to_le_bytes());
        v[8..12].copy_from_slice(b".FIT");
        v
    }

    pub(crate) fn sample_activity_fit_for_test() -> Vec<u8> {
        sample_activity_fit()
    }

    #[test]
    fn validates_good_header() {
        assert!(validate_header(&fake_fit(10)).is_ok());
    }

    #[test]
    fn rejects_bad_magic_and_truncation() {
        let mut v = fake_fit(10);
        v[8] = b'X';
        assert!(validate_header(&v).is_err());
        let v = fake_fit(10);
        assert!(validate_header(&v[..15]).is_err());
    }

    #[test]
    fn sha256_known_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    /// 构造带 session(18) + record(20) + event(21) + stress(275) 的 FIT 文件。
    fn sample_activity_fit() -> Vec<u8> {
        fn def(local: u8, global: u16, fields: &[(u8, u8, u8)]) -> Vec<u8> {
            let mut v = vec![0x40 | local, 0, 0, (global & 0xff) as u8, (global >> 8) as u8, fields.len() as u8];
            for &(num, size, base) in fields {
                v.extend_from_slice(&[num, size, base]);
            }
            v
        }
        let fit_ts = 1_100_000_000u32;
        let mut body = Vec::new();
        // session(18): start_time(3), total_distance(10), avg_heart_rate(17)
        body.extend_from_slice(&def(0, 18, &[(3, 4, 6), (10, 4, 6), (17, 1, 2)]));
        body.push(0x00);
        body.extend_from_slice(&fit_ts.to_le_bytes());
        body.extend_from_slice(&5420u32.to_le_bytes());
        body.push(142u8);
        // record(20): timestamp(253), lat(1), lon(2), hr(4), enhanced_speed(78)
        body.extend_from_slice(&def(1, 20, &[(253, 4, 6), (1, 4, 5), (2, 4, 5), (4, 1, 2), (78, 4, 6)]));
        body.push(0x01);
        body.extend_from_slice(&fit_ts.to_le_bytes());
        body.extend_from_slice(&229_000_000i32.to_le_bytes());
        body.extend_from_slice(&1_140_000_000i32.to_le_bytes());
        body.push(150u8);
        body.extend_from_slice(&3200u32.to_le_bytes());
        // compressed timestamp record for local 1, offset = 1
        body.push(0xA1);
        body.extend_from_slice(&229_100_000i32.to_le_bytes());
        body.extend_from_slice(&1_140_100_000i32.to_le_bytes());
        body.push(155u8);
        body.extend_from_slice(&3300u32.to_le_bytes());
        // event(21): timestamp(253), event(1), data(4)
        body.extend_from_slice(&def(2, 21, &[(253, 4, 6), (1, 1, 2), (4, 1, 2)]));
        body.push(0x02);
        body.extend_from_slice(&fit_ts.to_le_bytes());
        body.push(74); // SLEEP
        body.push(1); // light
        body.push(0xC2); // compressed local 2, offset 2
        body.push(74);
        body.push(2); // deep
        // stress_level(275)
        body.extend_from_slice(&def(3, 275, &[(253, 4, 6), (1, 1, 2)]));
        body.push(0x03);
        body.extend_from_slice(&fit_ts.to_le_bytes());
        body.push(35u8);

        let mut v = fake_fit(0);
        v.truncate(12);
        v[4..8].copy_from_slice(&(body.len() as u32).to_le_bytes());
        v.extend_from_slice(&body);
        v
    }

    #[test]
    fn parses_definitions_compressed_timestamps_and_normalizes() {
        let data = sample_activity_fit();
        let parsed = parse(&data).expect("parse FIT");
        assert_eq!(parsed.records.len(), 6);
        assert_eq!(parsed.records[1].num(4), Some(150.0));
        // 压缩时间戳 = fit_ts + 1
        assert_eq!(parsed.records[2].num(253), Some(1_100_000_001.0));
        assert_eq!(fit_time_unix(1_100_000_000.0), 1_731_065_600);

        let msgs = normalize("test-key", &parsed);
        let types: Vec<&str> = msgs.iter().map(|(t, _)| t.as_str()).collect();
        assert!(types.contains(&"activity.summary"));
        assert!(types.contains(&"activity.track"));
        assert!(types.contains(&"monitor.samples"));
        assert!(types.contains(&"sleep.stages"));
        assert!(types.contains(&"sleep.summary"));
        let track = msgs.iter().find(|(t, _)| t == "activity.track").unwrap().1.clone();
        assert_eq!(track["count"], 2);
        assert!((track["points"][0]["lat"].as_f64().unwrap() - 19.196).abs() < 0.01);
        assert_eq!(track["points"][0]["hr"].as_f64(), Some(150.0));
        assert_eq!(track["points"][1]["hr"].as_f64(), Some(155.0));
        let summary = msgs.iter().find(|(t, _)| t == "activity.summary").unwrap().1.clone();
        assert_eq!(summary["total_distance"].as_f64(), Some(5420.0));
        assert_eq!(summary["avg_heart_rate"].as_f64(), Some(142.0));
    }
}
