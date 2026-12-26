#!/usr/bin/env python3
"""最小 MQTT 3.1.1 broker（仅供端到端测试，非生产用途）。

支持 CONNECT/CONNACK、SUBSCRIBE/SUBACK、PUBLISH(QoS0/1)/PUBACK、
PINGREQ/PINGRESP、DISCONNECT、retained 消息和 +/-/# 通配符订阅。
把收到的消息按 JSON 行写入 --log 指定文件，便于测试校验。
"""

import argparse
import json
import socket
import struct
import threading
import time

CLIENTS_LOCK = threading.Lock()
CLIENTS = []  # list of (sock, subscriptions: list[str])
RETAINED = {}  # topic -> payload bytes
LOG_LOCK = threading.Lock()
LOG_FILE = None


def log_msg(topic, payload, qos, retained):
    if not LOG_FILE:
        return
    with LOG_LOCK:
        LOG_FILE.write(json.dumps({
            "topic": topic,
            "qos": qos,
            "retained": retained,
            "size": len(payload),
            "payload": payload.decode("utf-8", "replace"),
        }, ensure_ascii=False) + "\n")
        LOG_FILE.flush()


def remaining_length(buf, pos):
    mult = 1
    value = 0
    while True:
        if pos >= len(buf):
            return None
        b = buf[pos]
        pos += 1
        value += (b & 0x7f) * mult
        if not (b & 0x80):
            return value, pos
        mult *= 128
        if mult > 128 * 128 * 128 * 128:
            return None


def encode_remaining(length):
    out = bytearray()
    while True:
        b = length % 128
        length //= 128
        if length > 0:
            b |= 0x80
        out.append(b)
        if length == 0:
            return bytes(out)


def read_exact(sock, n):
    chunks = []
    left = n
    while left > 0:
        data = sock.recv(left)
        if not data:
            return None
        chunks.append(data)
        left -= len(data)
    return b"".join(chunks)


def read_packet(sock):
    first = sock.recv(1)
    if not first:
        return None
    # fixed header remaining length reading byte-by-byte
    mult = 1
    value = 0
    while True:
        b = sock.recv(1)
        if not b:
            return None
        value += (b[0] & 0x7f) * mult
        if not (b[0] & 0x80):
            break
        mult *= 128
        if mult > 128 ** 4:
            return None
    body = read_exact(sock, value)
    if body is None:
        return None
    return first[0], body


def topic_matches(sub, topic):
    sp = sub.split("/")
    tp = topic.split("/")
    i = j = 0
    while i < len(sp):
        if sp[i] == "#":
            return True
        if j >= len(tp):
            return False
        if sp[i] == "+":
            i += 1
            j += 1
            continue
        if sp[i] != tp[j]:
            return False
        i += 1
        j += 1
    return j == len(tp)


def send_all(sock, data):
    try:
        sock.sendall(data)
    except OSError:
        pass


def publish_to_clients(topic, payload, qos, retained, sender=None):
    with CLIENTS_LOCK:
        targets = [
            (sock, subs) for sock, subs in CLIENTS
            if sock is not sender and any(topic_matches(s, topic) for s in subs)
        ]
    for sock, _ in targets:
        variable = struct.pack(">H", len(topic)) + topic.encode("utf-8")
        if qos > 0:
            variable += b"\x00\x01"  # dummy packet id，测试端不校验
        send_all(sock, bytes([0x30 | (qos << 1)]) + encode_remaining(len(variable) + len(payload)) + variable + payload)
    log_msg(topic, payload, qos, retained)


def handle(sock, addr):
    subs = []
    try:
        while True:
            pkt = read_packet(sock)
            if pkt is None:
                return
            hdr, body = pkt
            ctype = hdr >> 4
            if ctype == 1:  # CONNECT
                send_all(sock, b"\x20\x02\x00\x00")
                with CLIENTS_LOCK:
                    CLIENTS.append((sock, subs))
            elif ctype == 8:  # SUBSCRIBE
                if len(body) < 2:
                    return
                pid = body[:2]
                idx = 2
                codes = bytearray()
                while idx + 2 <= len(body):
                    tlen = struct.unpack(">H", body[idx:idx + 2])[0]
                    idx += 2
                    topic = body[idx:idx + tlen].decode("utf-8")
                    idx += tlen + 1  # requested qos
                    if topic not in subs:
                        subs.append(topic)
                    codes.append(1)
                send_all(sock, b"\x90" + encode_remaining(2 + len(codes)) + pid + bytes(codes))
                for topic, payload in list(RETAINED.items()):
                    if any(topic_matches(s, topic) for s in subs):
                        variable = struct.pack(">H", len(topic)) + topic.encode("utf-8")
                        send_all(sock, b"\x30" + encode_remaining(len(variable) + len(payload)) + variable + payload)
            elif ctype == 3:  # PUBLISH
                qos = (hdr >> 1) & 0x03
                retained = (hdr & 0x01) != 0
                if len(body) < 2:
                    return
                tlen = struct.unpack(">H", body[:2])[0]
                topic = body[2:2 + tlen].decode("utf-8")
                idx = 2 + tlen
                if qos > 0:
                    idx += 2
                payload = body[idx:]
                if qos == 1:
                    pid = body[2 + tlen:4 + tlen]
                    send_all(sock, b"\x40\x02" + pid)
                if retained:
                    if payload:
                        RETAINED[topic] = payload
                    else:
                        RETAINED.pop(topic, None)
                publish_to_clients(topic, payload, qos, retained, sender=sock)
            elif ctype == 12:  # PINGREQ
                send_all(sock, b"\xd0\x00")
            elif ctype == 14:  # DISCONNECT
                return
            else:
                pass
    except (OSError, UnicodeDecodeError):
        pass
    finally:
        with CLIENTS_LOCK:
            CLIENTS[:] = [(s, ss) for s, ss in CLIENTS if s is not sock]
        try:
            sock.close()
        except OSError:
            pass


def main():
    global LOG_FILE
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, default=1883)
    ap.add_argument("--log", default="")
    ap.add_argument("--ready", default="")
    args = ap.parse_args()
    if args.log:
        LOG_FILE = open(args.log, "w", encoding="utf-8")
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", args.port))
    srv.listen(32)
    if args.ready:
        with open(args.ready, "w", encoding="utf-8") as f:
            f.write(str(srv.getsockname()[1]))
    try:
        while True:
            conn, addr = srv.accept()
            threading.Thread(target=handle, args=(conn, addr), daemon=True).start()
    except KeyboardInterrupt:
        pass
    finally:
        srv.close()
        if LOG_FILE:
            LOG_FILE.close()


if __name__ == "__main__":
    main()
