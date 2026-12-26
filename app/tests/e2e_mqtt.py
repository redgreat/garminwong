#!/usr/bin/env python3
"""端到端联调：启动最小 MQTT broker，跑 garminwong 的 check/ble-sync/sync，
校验收到的 MQTT 消息（原始 FIT 分片 + 归一化 JSON + 状态 retained）。

用法：python3 tests/e2e_mqtt.py [garminwong 可执行文件路径]
"""

import base64
import hashlib
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BIN = Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT / "target/debug/garminwong"
BROKER = ROOT / "tests/mini_broker.py"


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


def wait_for(pred, timeout=20, interval=0.1):
    end = time.time() + timeout
    while time.time() < end:
        if pred():
            return True
        time.sleep(interval)
    return False


def read_log(log_path, offset=0):
    if not log_path.exists():
        return []
    with log_path.open("r", encoding="utf-8") as f:
        f.seek(offset)
        text = f.read()
    out = []
    for line in text.splitlines():
        try:
            out.append(json.loads(line))
        except ValueError:
            pass
    return out


def messages_of(records, msg_type=None):
    out = []
    for r in records:
        try:
            obj = json.loads(r["payload"])
        except ValueError:
            continue
        if obj.get("schema") != "gw.device.v1":
            continue
        if obj.get("type") is not None and (msg_type is None or obj.get("type") == msg_type):
            out.append((r, obj))
    return out


def main():
    assert BIN.exists(), f"可执行文件不存在: {BIN}"
    tmp = Path(tempfile.mkdtemp(prefix="gw-e2e-"))
    port = free_port()
    log = tmp / "broker.jsonl"
    ready = tmp / "broker.ready"
    broker = subprocess.Popen(
        [sys.executable, str(BROKER), "--port", str(port), "--log", str(log), "--ready", str(ready)],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
    )
    try:
        assert wait_for(lambda: ready.exists(), timeout=10), "broker 未就绪"
        print(f"[1/6] broker 就绪 127.0.0.1:{port}")

        def write_cfg(name, mode, extra=None):
            cfg = {
                "mqtt": {
                    "broker": "127.0.0.1",
                    "port": port,
                    "topic_prefix": "garmin",
                    "client_id": "garminwong-e2e",
                },
                "source": {
                    "usb": False,
                    "express_cache": False,
                    "ble": True,
                    "ble_archive": True,
                },
                "sync": {
                    "publish_mode": mode,
                    "chunk_bytes": 5120,
                    "max_packet_bytes": 10240,
                    "state_dir": str(tmp / f"state-{name}"),
                },
                "gui": {"close_to_tray": True},
            }
            if extra:
                cfg.update(extra)
            path = tmp / f"config-{name}.json"
            path.write_text(json.dumps(cfg, ensure_ascii=False, indent=2), encoding="utf-8")
            return path

        def run(cmd, expect_ok=True):
            p = subprocess.run(cmd, capture_output=True, text=True, timeout=90)
            if expect_ok and p.returncode != 0:
                raise AssertionError(f"命令失败 {cmd}\nstdout: {p.stdout}\nstderr: {p.stderr}")
            return p

        cfg_both = write_cfg("both", "both")
        offset = 0
        run([str(BIN), "--config", str(cfg_both), "check"])
        print("[2/6] check 通过（MQTT 连接成功）")

        run([str(BIN), "--config", str(cfg_both), "ble-sync", "--mock"])
        assert wait_for(lambda: len(messages_of(read_log(log, offset), "fit.end")) >= 1, timeout=10)
        records = read_log(log, offset)
        types = {obj["type"] for _, obj in messages_of(records)}
        # 模拟设备返回的是最小 FIT 头（无业务记录），归一化至少产出 fit.index + activity.summary
        expected = {"fit.begin", "fit.chunk", "fit.end", "fit.index", "activity.summary"}
        assert expected.issubset(types), f"缺少消息类型: {expected - types}（实际 {types}）"
        # 校验原始 FIT 分片可还原且哈希一致
        begins = messages_of(records, "fit.begin")
        chunks = messages_of(records, "fit.chunk")
        ends = messages_of(records, "fit.end")
        assert len(begins) == len(ends) == 1
        key = begins[0][1]["file_key"]
        key_chunks = [obj for _, obj in chunks if obj["file_key"] == key]
        assert len(key_chunks) == begins[0][1]["payload"]["chunk_count"]
        rebuilt = b"".join(base64.b64decode(c["payload"]["data"]) for c in sorted(key_chunks, key=lambda x: x["payload"]["index"]))
        assert hashlib.sha256(rebuilt).hexdigest() == begins[0][1]["payload"]["sha256"]
        assert rebuilt[8:12] == b".FIT"
        # 校验状态主题
        statuses = [r for r in records if r["topic"].endswith("/status")]
        assert any(json.loads(r["payload"])["status"] == "online" for r in statuses)
        assert any(json.loads(r["payload"])["status"] == "offline" for r in statuses)
        assert all(r["retained"] for r in statuses)
        print(f"[3/6] ble-sync --mock 通过：{len(records)} 条消息，FIT {len(rebuilt)} 字节哈希一致")

        # raw 模式
        offset = log.stat().st_size if log.exists() else 0
        cfg_raw = write_cfg("raw", "raw")
        run([str(BIN), "--config", str(cfg_raw), "ble-sync", "--mock"])
        assert wait_for(lambda: len(messages_of(read_log(log, offset), "fit.end")) >= 1, timeout=10)
        types = {obj["type"] for _, obj in messages_of(read_log(log, offset))}
        assert "fit.chunk" in types and "activity.summary" not in types and "fit.index" not in types
        print("[4/6] publish_mode=raw 通过（仅 fit.* 原始字节）")

        # normalized 模式
        offset = log.stat().st_size if log.exists() else 0
        cfg_norm = write_cfg("norm", "normalized")
        run([str(BIN), "--config", str(cfg_norm), "ble-sync", "--mock"])
        assert wait_for(lambda: len(messages_of(read_log(log, offset), "activity.summary")) >= 1, timeout=10)
        types = {obj["type"] for _, obj in messages_of(read_log(log, offset))}
        assert "fit.index" in types and "activity.summary" in types and "fit.chunk" not in types
        print("[5/6] publish_mode=normalized 通过（仅归一化 JSON）")

        # 真实 Express 缓存文件
        cache_dir = tmp / "cache"
        cache_dir.mkdir()
        express = Path.home() / "Library/Application Support/Garmin/GarminConnect"
        sample = next(express.rglob("*.fit"), None) if express.exists() else None
        if sample:
            target = cache_dir / "Forerunner 910XT-3867018309" / "Upload" / "FIT_TYPE_4"
            target.mkdir(parents=True, exist_ok=True)
            shutil.copy2(sample, target / "sample.fit")
            offset = log.stat().st_size if log.exists() else 0
            cfg_cache = write_cfg("cache", "both", {"source": {
                "usb": False, "express_cache": True,
                "express_cache_dir": str(cache_dir), "ble": False,
            }})
            run([str(BIN), "--config", str(cfg_cache), "sync"])
            assert wait_for(lambda: len(messages_of(read_log(log, offset), "fit.end")) >= 1, timeout=10)
            types = {obj["type"] for _, obj in messages_of(read_log(log, offset))}
            assert {"fit.begin", "fit.chunk", "fit.end", "fit.index", "activity.summary"}.issubset(types), types
            assert "activity.track" in types or "monitor.samples" in types, f"归一化未解析出业务记录: {types}"
            print(f"[6/6] 真实缓存 FIT 同步通过：{sample.name} -> {sorted(types)}")
        else:
            print("[6/6] 未找到本机 Express 缓存 FIT，跳过真实文件同步")

        print("\nE2E 全部通过 ✅")
        return 0
    finally:
        broker.terminate()
        try:
            broker.wait(timeout=5)
        except subprocess.TimeoutExpired:
            broker.kill()
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
