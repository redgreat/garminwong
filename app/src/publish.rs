use crate::model::DeviceInfo;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};

pub const SCHEMA: &str = "gw.device.v1";

pub fn data_topic(prefix: &str, serial: &str) -> String {
    format!("{}/{}/data", prefix.trim_end_matches('/'), serial)
}

pub fn status_topic(prefix: &str, serial: &str) -> String {
    format!("{}/{}/status", prefix.trim_end_matches('/'), serial)
}

pub fn envelope(
    device: &DeviceInfo,
    msg_type: &str,
    file_key: &str,
    payload: Value,
) -> Value {
    json!({
        "schema": SCHEMA,
        "msg_id": uuid::Uuid::new_v4().to_string(),
        "device": {
            "serial": device.serial,
            "model": device.model,
            "firmware": device.firmware,
            "source": device.source,
        },
        "type": msg_type,
        "file_key": file_key,
        "synced_at": chrono::Local::now().to_rfc3339(),
        "payload": payload,
    })
}

/// 把一个 FIT 文件规划成 fit.begin / fit.chunk... / fit.end 的消息序列。
pub fn plan_fit_messages(
    device: &DeviceInfo,
    file_name: &str,
    fit_type: &str,
    data_type: &str,
    data: &[u8],
    chunk_bytes: usize,
    max_packet_bytes: usize,
) -> Result<(String, Vec<Value>), String> {
    crate::fit::validate_header(data)?;
    let chunk_bytes = chunk_bytes.max(1);
    let sha256 = crate::fit::sha256_hex(data);
    let file_key = sha256.clone();
    let chunks: Vec<&[u8]> = data.chunks(chunk_bytes).collect();
    let chunk_count = chunks.len();
    let mut messages = Vec::with_capacity(chunk_count + 2);

    messages.push(envelope(
        device,
        "fit.begin",
        &file_key,
        json!({
            "file_key": file_key,
            "file_name": file_name,
            "fit_type": fit_type,
            "data_type": data_type,
            "size": data.len(),
            "sha256": sha256,
            "chunk_count": chunk_count,
            "chunk_bytes": chunk_bytes,
            "device_time_created": Value::Null,
        }),
    ));

    for (index, chunk) in chunks.iter().enumerate() {
        messages.push(envelope(
            device,
            "fit.chunk",
            &file_key,
            json!({
                "file_key": file_key,
                "index": index,
                "total": chunk_count,
                "data": STANDARD.encode(chunk),
            }),
        ));
    }

    messages.push(envelope(
        device,
        "fit.end",
        &file_key,
        json!({
            "file_key": file_key,
            "sha256": sha256,
            "chunk_count": chunk_count,
        }),
    ));

    for msg in &messages {
        let size = serde_json::to_vec(msg).map_err(|e| e.to_string())?.len();
        if size > max_packet_bytes {
            return Err(format!(
                "消息大小 {size} 超过 max_packet_bytes={max_packet_bytes}，请调小 chunk_bytes"
            ));
        }
    }

    Ok((file_key, messages))
}

/// 把一个 FIT 文件解析并规划成归一化 JSON 消息序列（activity.summary / activity.track /
/// monitor.samples / sleep.summary / sleep.stages / hrv.summary / fit.meta）。
///
/// 单条消息若超过 `max_packet_bytes`，会把 payload 中的数组字段分批，保证不超限。
pub fn plan_normalized_messages(
    device: &DeviceInfo,
    file_name: &str,
    fit_type: &str,
    data_type: &str,
    data: &[u8],
    max_packet_bytes: usize,
) -> Result<(String, Vec<Value>), String> {
    let file_key = crate::fit::sha256_hex(data);
    let parsed = crate::fit::parse(data)?;
    let mut messages = Vec::new();
    messages.push(envelope(
        device,
        "fit.index",
        &file_key,
        json!({
            "file_key": file_key,
            "file_name": file_name,
            "fit_type": fit_type,
            "data_type": data_type,
            "size": data.len(),
            "sha256": file_key,
            "records": parsed.records.len(),
        }),
    ));
    for (msg_type, payload) in crate::fit::normalize(&file_key, &parsed) {
        for batch in split_payload(payload, (max_packet_bytes / 2).max(512)) {
            messages.push(envelope(device, &msg_type, &file_key, batch));
        }
    }

    for msg in &messages {
        let size = serde_json::to_vec(msg).map_err(|e| e.to_string())?.len();
        if size > max_packet_bytes {
            return Err(format!(
                "归一化消息 {size} 字节超过 max_packet_bytes={max_packet_bytes}"
            ));
        }
    }
    Ok((file_key, messages))
}

/// payload 中的数组字段超过阈值时按元素分批，其余字段保留在每批中。
fn split_payload(payload: Value, max_array_bytes: usize) -> Vec<Value> {
    let Value::Object(mut map) = payload else {
        return vec![payload];
    };
    let arrays: Vec<String> = map
        .iter()
        .filter(|(_, v)| v.is_array())
        .map(|(k, _)| k.clone())
        .collect();
    let mut batches = vec![Value::Null];
    for key in arrays {
        let Some(Value::Array(items)) = map.remove(&key) else {
            continue;
        };
        let mut chunks: Vec<Vec<Value>> = Vec::new();
        let mut cur: Vec<Value> = Vec::new();
        let mut cur_bytes = 0usize;
        for item in items {
            let n = serde_json::to_vec(&item).map(|v| v.len()).unwrap_or(128);
            if !cur.is_empty() && cur_bytes + n > max_array_bytes {
                chunks.push(std::mem::take(&mut cur));
                cur_bytes = 0;
            }
            cur_bytes += n;
            cur.push(item);
        }
        if !cur.is_empty() {
            chunks.push(cur);
        }
        if chunks.is_empty() {
            chunks.push(Vec::new());
        }
        if batches.len() < chunks.len() {
            while batches.len() < chunks.len() {
                batches.push(Value::Null);
            }
        }
        for (i, chunk) in chunks.into_iter().enumerate() {
            if let Some(Value::Object(obj)) = batches.get_mut(i) {
                obj.insert(key.clone(), Value::Array(chunk));
            } else {
                let mut obj = serde_json::Map::new();
                obj.insert(key.clone(), Value::Array(chunk));
                batches[i] = Value::Object(obj);
            }
        }
    }
    if batches.len() == 1 {
        let mut obj = batches.pop().unwrap_or(Value::Null);
        if let Value::Object(ref mut m) = obj {
            for (k, v) in map {
                m.insert(k, v);
            }
        }
        return vec![obj];
    }
    for batch in &mut batches {
        if let Value::Object(obj) = batch {
            for (k, v) in &map {
                obj.insert(k.clone(), v.clone());
            }
        }
    }
    batches
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device() -> DeviceInfo {
        DeviceInfo {
            serial: "3883393071".to_string(),
            model: "Forerunner 910XT".to_string(),
            firmware: "2.50".to_string(),
            source: "express_cache".to_string(),
        }
    }

    fn fake_fit(len: usize) -> Vec<u8> {
        let mut v = vec![0u8; 12 + len];
        v[0] = 12;
        v[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        v[8..12].copy_from_slice(b".FIT");
        for (i, b) in v[12..].iter_mut().enumerate() {
            *b = (i % 251) as u8;
        }
        v
    }

    #[test]
    fn plans_begin_chunks_end_and_respects_packet_limit() {
        let data = fake_fit(12000);
        let (key, msgs) =
            plan_fit_messages(&device(), "a.fit", "FIT_TYPE_4", "activity", &data, 5120, 10240)
                .unwrap();
        assert_eq!(msgs[0]["type"], "fit.begin");
        assert_eq!(msgs.last().unwrap()["type"], "fit.end");
        assert_eq!(msgs.len(), 3 + 2); // begin + 3 chunks + end
        assert_eq!(msgs[0]["payload"]["chunk_count"], 3);
        assert_eq!(msgs[0]["file_key"], key);

        let mut rebuilt = Vec::new();
        for msg in &msgs {
            assert!(serde_json::to_vec(msg).unwrap().len() <= 10240);
            if msg["type"] == "fit.chunk" {
                let b64 = msg["payload"]["data"].as_str().unwrap();
                rebuilt.extend(STANDARD.decode(b64).unwrap());
            }
        }
        assert_eq!(rebuilt, data);
    }

    #[test]
    fn rejects_non_fit_data() {
        let err = plan_fit_messages(&device(), "bad.fit", "FIT_TYPE_4", "activity", b"hello", 5120, 10240);
        assert!(err.is_err());
    }

    #[test]
    fn builds_topics() {
        assert_eq!(data_topic("garmin/", "123"), "garmin/123/data");
        assert_eq!(status_topic("garmin", "123"), "garmin/123/status");
    }

    #[test]
    fn plans_normalized_messages_and_splits_large_tracks() {
        let data = crate::fit::tests::sample_activity_fit_for_test();
        let (key, msgs) = plan_normalized_messages(
            &device(),
            "a.fit",
            "FIT_TYPE_4",
            "activity",
            &data,
            2048,
        )
        .unwrap();
        assert_eq!(key, crate::fit::sha256_hex(&data));
        assert_eq!(msgs[0]["type"], "fit.index");
        assert!(msgs.iter().any(|m| m["type"] == "activity.summary"));
        assert!(msgs.iter().any(|m| m["type"] == "activity.track"));
        assert!(msgs.iter().any(|m| m["type"] == "monitor.samples"));
        assert!(msgs.iter().any(|m| m["type"] == "sleep.stages"));
        for m in &msgs {
            assert!(serde_json::to_vec(m).unwrap().len() <= 2048);
            assert_eq!(m["file_key"], key);
        }
    }
}
