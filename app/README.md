# GarminWong 桌面客户端（Rust）

直接从佳明设备抽取 FIT 文件，只发布到 MQTT；**不登录 Garmin Connect、不导入 Garmin Connect、不写数据库**。
整体方案见 `../doc/device-sync-plan.md`，BLE 协议见 `../doc/garmin-ble-protocol.md`。

## 当前进度

- [x] 配置（`~/Library/Application Support/GarminWong/config.json` 或 `--config`，字段全部可缺省）
- [x] 数据源：**只有 BLE 直连**（ML/MLR 传输 + GFDI 目录/文件下载状态机，含压缩 5054 与 MockDevice 全链路）
- [x] FIT 完整解析（definition/data/compressed timestamp）+ sha256 幂等
- [x] 归一化 JSON（`fit.index`、`activity.summary`、`activity.track`、`monitor.samples`、`sleep.stages`、`sleep.summary`、`hrv.summary`、`fit.meta`）
- [x] MQTT 发布：`fit.begin / fit.chunk / fit.end`，QoS 1 等 PUBACK，失败消息落 spool 重放；retained 状态 `online/offline`
- [x] 本地同步状态（`state.json`，按内容 sha256 去重）
- [x] 图形界面（egui/eframe，版式照 `racewong`）：状态栏、可拖高日志抽屉、深色/浅色主题、关于窗口、检查更新
- [x] 蓝牙扫描结果列表（佳明优先排序 + RSSI）、点击选中、连接记录落盘（`connections.json`）
- [x] 佳明设备识别三重判定：广播名关键词 / 私有服务 UUID `6A4E*-667B-11E3-949A-0800200C9A66` / manufacturer data company id `0x000D`
- [x] 扫描期间每 400ms 累积快照（macOS 上名字、服务 UUID、manufacturer data 分几次回调到达，只取一次会漏）
- [x] 开机启动（macOS LaunchAgent / Windows Run 键 / Linux autostart）、定时同步、启动后自动同步
- [x] 托盘（Windows/macOS，关闭窗口收进托盘）
- [x] MQTT broker 端到端联调（`tests/mini_broker.py` + `tests/e2e_mqtt.py`）

> 已删除的能力（按需求精简）：Garmin Express 缓存扫描、USB 挂载点扫描、本地文件上传、直传 PostgreSQL。
> 现在只有「BLE 取数 → MQTT」一条链路。

> 真机 BLE 尚未联调（本机无支持 BLE 的佳明手表）；已用 `MockDevice` 覆盖完整 ML/MLR + GFDI 报文链路。
> 扫描链路已在 macOS 真机验证（能扫到附近 BLE 设备并正确标注佳明/非佳明）。

## 界面

- **窗口标题**：只有系统标题栏，标题为 `GarminWong`；页内不再重复一套标题和齿轮按钮。
- **顶部栏**（34px）：右上角两个**图标按钮**（跟 racewong 一样，不写文字）——
  ⓘ 关于在最右、⚙ 设置在其左；进设置页后齿轮隐藏、左上角换成「← 返回」。
  「● 可更新 vX.Y.Z」提示挂在左上角（仅同步页）。
- **同步页**：中间大圆钮（开始同步 / 取消，圆环显示下载+发布进度）、两个描边键（扫描设备 / 重传缓存）。
  主卡不放标题，圆钮下面**直接就是运行结果**（结论横幅 + 指标 + 阶段条 + 各阶段耗时 + 一行通道状态 + 错误明细）。
- **设备列表默认不占位**：已选中设备且列表收起时整块不画；没选设备或点「扫描设备」才展开。
  一行一台设备，佳明带徽标，非佳明标「非佳明 · 读不到」；选完自动收起。
  第二行显示**广播内容**（服务 N 个 / 厂商 0x0087 Garmin（2 字节）），排查「佳明扫不到」时靠它判断设备到底有没有在广播、是谁家的。
  一台佳明都没认出来时，列表下方会展开四条排查步骤（开蓝牙 / 退掉手机上的 Garmin Connect / 手持机设成可被发现 / 无名设备直接点选）。
- **布局顺序**（照 racewong）：主卡（圆钮）→ 扫描结果（默认不画）→ 运行结果 → 连接记录；
  日志是底部可拖高抽屉，状态栏右侧只有「待重传 → 日志」，**日志钉在最右下角**（跟 racewong 一致）。
- **测试 MQTT / 发布通道**：都在设置页，同步页不重复。
- **窗口默认 980×784**：跟 racewong 一样，保证主卡 + 运行结果一屏放得下。
- **设置页**：外观（深色 / 浅色）、MQTT、设备（BLE 直连 / 扫描时长 / 归档）、发布（raw / normalized / both）、
  启动与计划（开机启动 / 定时同步 / 启动后自动同步 / 启动时检查更新 / 日志保留行数）、行为；
  底部「保存配置 / 放弃修改 / 恢复默认」三个按钮统一贴最右侧，「有未保存的修改」提示在左边；
  **点「保存配置」落盘成功后自动返回同步页**（保存失败则留在原页，好看到报错）。
  设备不再有名称筛选框，直接在同步页扫描结果里点选。
- **连接记录**：一条两行——第一行状态图标 + 时间 + 设备名，第二行缩进后**按宽度自动折行**
  显示结果或失败原因。单行横排不管怎么限宽都会撞在一起，所以直接换行，错误全文不用截断。
- **大圆钮颜色**：始终主色（蓝）。以前「运行中」会变红，看着像出错了；
  红色只留给悬停时光晕（那一刻点下去才会打断任务）。
- **状态栏**（30px）：状态点（运行中呼吸闪烁）+ 阶段文字；右侧只有「待重传 N」（可点补传）+「日志」。
- **日志抽屉**：可拖高，带时间戳与级别徽标。同一份内容同时追加到
  `~/Library/Application Support/GarminWong/app.log`（超过 4MB 自动重来），排查时可以直接把文件发过来。
- **非佳明设备**：选中非佳明设备点同步会先弹确认框说明「它没有佳明私有特征，一定读不到 FIT」；定时 / 启动后自动同步则直接跳过并写日志。
- **不会卡死**：蓝牙初始化、扫描、连接、握手、单次写入都有超时，外层还有 15 分钟总预算 + 界面看门狗；
  任何一环没响应都会复位圆钮并给出明确原因，不会再出现「红圈一直转、什么也没说」。
- **蓝牙权限**：macOS 重新签名会换 cdhash，权限被打回「未决定」。结果卡里带「打开蓝牙权限设置」一键跳转。
- 主题随 `gui.theme` 持久化，切换立即生效（含系统标题栏）。

## 构建与测试

```bash
cd app
export PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$PATH"
cargo test
cargo build
cargo build --release
python3 tests/e2e_mqtt.py     # 真实 TCP MQTT 端到端联调（使用 tests/mini_broker.py）
```

二进制：`target/debug/garminwong` 或 `target/release/garminwong`。

## 打包与发布

打标签即可触发 GitHub Actions 打包并创建 Release（参考 `racewong` 的发布流程）：

```bash
# 打标签 + 推送（版本号同步到 app/Cargo.toml）
./script/release.sh --version v0.2.0

# 只在本地构建当前平台的安装包（macOS 产出 .dmg + .pkg）
./script/release.sh --build-only --out-dir dist

# Windows 本地打包
pwsh -NoProfile -File script/release.ps1 -BuildOnly -OutDir dist
```

- 工作流：`.github/workflows/release.yml`（tag `v*` 触发），矩阵构建
  **macOS aarch64（Apple Silicon）**、**Windows x86_64**、**Linux x86_64**；
  `.github/workflows/ci.yml` 在 push / PR 上跑 `cargo test`。
- 产物：`garminwong-<ver>-macos-aarch64.dmg` / `.pkg`、`garminwong-<ver>-windows-x86_64.zip`、
  `garminwong-<ver>-linux-x86_64.tar.gz`（以及 `.deb`）。
- macOS 包是 **ad-hoc 签名、未公证**，首次打开需要手动放行一次。按下面的顺序选一种（**不要**在 `/Applications` 里用 `xattr`，见下）：
  1. **直接双击 `.pkg` 安装**（推荐）：安装器写入 `/Applications` 的 app 不带隔离属性，装完即可打开。
  2. **dmg + 用户目录**：把 app 拖到 `~/Applications`（没有就新建），然后
     `xattr -dr com.apple.quarantine ~/Applications/"GarminWong.app"`，再双击打开。
  3. **dmg + /Applications**：拖进去后**右键 → 打开**（或双击后在「系统设置 → 隐私与安全性」点「仍要打开」），只需一次。

  > 为什么 `xattr -dr com.apple.quarantine "/Applications/xxx.app"` 会报 `Operation not permitted`：
  > macOS 的 **应用管理（App Management）** 保护阻止终端修改 `/Applications` 下已签名 app 的扩展属性，
  > 加 `sudo` 也常常被拦。给终端授予「应用管理 / 完全磁盘访问权限」后才能改；用户目录下没有这个限制。
- 应用图标由 `app/assets/make_icon.py` 生成（纯标准库，无第三方依赖）：
  `icon.png`（1024 主图）、`icon256.png`（窗口/托盘）、`icon.ico`（Windows）。
  改完设计后重新执行 `python3 app/assets/make_icon.py` 即可。

## 命令

```bash
garminwong [--config <path>]                          # 启动图形界面（默认）
garminwong [--config <path>] gui                      # 启动图形界面
garminwong [--config <path>] ble-scan [--json]        # 扫描 BLE 蓝牙设备（标注 [佳明]）
garminwong [--config <path>] check                    # 只做 MQTT 连接自检（CONNACK）
garminwong [--config <path>] ble-sync [设备名或id] [--mock] [--dry-run]
                                                      # BLE 直连同步；--mock 使用模拟设备演示
garminwong [--config <path>] replay                   # 补传上次失败的 spool 消息
garminwong [--config <path>] history                  # 打印连接记录
garminwong [--config <path>] init-config              # 写入示例配置
garminwong help
```

`ble-sync` 的筛选参数可以是扫描结果里的设备 id（btleplug Peripheral id），也可以是设备名；
都不给时按 `source.ble_name` / `source.ble_mac` 匹配，再没有就选第一台像佳明手表的设备。
同步前需关闭手机上的 Garmin Connect / 蓝牙，避免占用设备的单个 BLE 连接。

## 配置

默认路径：macOS `~/Library/Application Support/GarminWong/config.json`，
Linux `~/.config/GarminWong/config.json`，Windows `%APPDATA%\GarminWong\config.json`。
可用 `--config <path>` 指定，示例见 `conf/config.json.example`（也可 `garminwong init-config` 生成）。

- `mqtt.broker` 为空时 `check/ble-sync` 会直接报配置不完整。
- `sync.chunk_bytes` 默认 5120（base64 后约 6.8 KB，加信封 < 10 KB）；`max_packet_bytes` 默认 10240。
- `sync.publish_mode`：`raw`（仅原始 FIT）、`normalized`（仅归一化 JSON）、`both`（默认，两者都发）。
- `sync.fit_types`：FIT 类型白名单（如 `["FIT_TYPE_4", "FIT_TYPE_49"]`）；留空使用默认集合。
- `source.ble` 默认 `true`；`source.ble_archive` 默认 `true`（同步完成后给文件打 ARCHIVE 标志 `0x10`）。
- `source.ble_scan_secs` 默认 15（扫描时长，3~60 秒）。

### 扫不到佳明设备？先看这条

先确认「是不是没认出来」，再看「是不是没广播」—— 两种情况长得一样，但处理方式完全不同。

**① 认出来没有：看厂商 ID**

扫描结果里每台设备第二行是**广播内容摘要**，带厂商名：

```
（未广播名称）
厂商 0x0087 Garmin（2 字节）      -51 dBm    佳明设备
```

| company id | 厂商 |
| --- | --- |
| `0x0087` | **Garmin International, Inc.** |
| `0x004c` | Apple |
| `0x000d` | Texas Instruments |
| `0x0059` | Nordic Semiconductor |

佳明广播常常**只有 2 字节**（就是 company id 本身），既没有名字也没有服务 UUID ——
所以「未广播名称 + 厂商 0x0087」就是佳明，别被「没名字」骗了。
如果列表里有 `0x0087` 却仍标成「非佳明 · 读不到」，那是识别逻辑出问题，请反馈。

> 0.2.9 及更早版本把佳明的 company id 写成了 `0x000d`（德州仪器），
> 导致这类设备全部被误判成非佳明。0.2.10 已修正。

**② 有没有广播：佳明平时是静默的**

佳明设备平时不对外广播，只有停在「配对手机」界面时才会发广播。关掉手机蓝牙**不会**让它开始广播 ——
它只是从「已连接」变成「静默」，而不是「可被发现」。所以正确顺序是：

1. 设备上进入配对界面，屏幕停在那儿别退出：
   - eTrex / GPSMAP 手持机：菜单 → 设置 → 蓝牙 → 配对智能手机
   - vivosmart / 手表：长按 → 设置 → 手机 → 配对
2. 手机上的 Garmin Connect 退出（手表同时只能连一个主机，被手机占着就不广播）
3. 回 app 点「扫描设备」，列表里会多出带「佳明」徽标的那台

显示「无广播内容（只发空包，读不到 FIT）」说明它只是被 CoreBluetooth 缓存了、并没有在发广播。
「扫描失败」时结果卡会把**当时看到的所有设备**列出来（`本次扫描看到 N 台：…`），
配合 `app.log` 就能分清是「设备没广播」还是「app 没认出来」。

**③ 蓝牙权限：每换一个版本都要重新授权**

macOS 按代码签名（cdhash）判定蓝牙权限，而本项目用 ad-hoc 签名，
**每次构建 cdhash 都会变，TCC 授权随之失效**。装上新版本后如果扫描直接报
「蓝牙没有响应」，去「系统设置 → 隐私与安全性 → 蓝牙」把 GarminWong 打开即可。
（这是打包方式的限制，不是 app 的问题。）

### 卡在「连接设备中」/ 手表显示配对码？

佳明的 RX 特征要求加密，**第一次连接必须做一次 LE 配对**：

1. 手表上进入「设置 → 手机 → 配对」，屏幕会显示 6 位配对码（如 `056641`），停在这个界面
2. 点「开始同步」—— app 订阅通知时会触发系统配对
3. **macOS 会弹出配对窗口，把手表上的 6 位码输进去确认**（这一步要 10~30 秒，属正常）
4. 配对成功后系统会记住，以后连接不再需要

app 等配对最多 60 秒，期间状态栏会提示「请在 Mac 弹出的配对窗口里输入手表上显示的 6 位配对码」。
超过 60 秒报「订阅通知 超时」，通常是：

- 没看到弹窗 → 把手表退回「设置 → 手机 → 配对」界面再点一次同步
- 手表提示配对失败 → 在「系统设置 → 蓝牙」里删掉这台设备，重新配一次
- 手表正被 Garmin Connect 占着 → 先退出手机上的 Garmin Connect

### 同步「完成」但一个文件都没读到？

看日志里这两行就能定位，别再猜：

```
INFO  目录下载响应：status=0 · 设备报告的目录大小 = 0 字节
INFO  目录原始数据 4096 字节，解析出 27 项
INFO  设备目录里有 27 个待下载文件
```

- `目录大小 = 0` 而后面 `解析出 0 项` → **协议没走通**，不是设备上没文件
  （Forerunner 955 这类设备在 5002 响应里不填目录大小，老版本会直接当成「没有文件」假成功）
- `解析出 N 项` 但 `待下载文件` 是 0 → 这 N 项都不在 FIT 类型白名单里，日志会列出被跳过的类型
- 都正常但仍是 0 → 设备上的文件确实都发布过了（`state.json` 里有 sha256 记录）

### 排查模式：让 app 自己扫一次然后退出

没法点按钮的环境（远程机器、没有辅助功能权限）可以用标记文件触发一次诊断扫描：

```bash
touch ~/Library/Application\ Support/GarminWong/autoscan
open -a GarminWong          # 扫 15 秒，把每台设备的广播内容写进 app.log，然后自动退出
rm ~/Library/Application\ Support/GarminWong/autoscan   # 用完删掉
```

结果在 `~/Library/Application Support/GarminWong/app.log`，形如：

```
INFO  开始扫描蓝牙设备（约 15 秒）
INFO  扫描到 5 个蓝牙设备（其中 2 台像佳明）
INFO    广播：RaceBox Mini S 2254300997（-54 dBm，服务 2 个 · 共 2 项）
INFO    广播：(未广播名称)（-51 dBm，厂商 0x0087 Garmin（2 字节））
```

也可以用环境变量 `GARMINWONG_AUTOSCAN=1` 或命令行参数 `--autoscan` 打开。
- `gui.close_to_tray` 默认 `true`；关闭窗口收进托盘，通过托盘菜单「退出」或「显示主窗口」控制。
- `gui.theme`：`dark`（默认）/ `light`。

### 状态文件

| 文件 | 作用 |
| --- | --- |
| `state.json` | 已发布文件的 sha256，用于去重（同一文件不会重复发） |
| `connections.json` | 连接记录（最近 50 条）+ 上次选中的设备 |
| `spool/*.json` | 发布失败的消息，下次同步或点「重传」时补发 |

## MQTT 契约（`gw.device.v1`）

- Topic：`{prefix}/{serial}/data`（QoS 1）、`{prefix}/{serial}/status`（retained，`online`/`offline`）。
- Envelope：`schema`、`msg_id`、`device{serial, model, firmware, source}`、`type`、`file_key`、`synced_at`、`payload`。
- 原始模式（`raw` 或 `both`）：
  - `fit.begin`：`file_key(sha256)`、`file_name`、`fit_type`、`data_type`、`size`、`sha256`、`chunk_count`、`chunk_bytes`。
  - `fit.chunk`：`file_key`、`index`、`total`、`data`（base64 原始 FIT 分片）。
  - `fit.end`：`file_key`、`sha256`、`chunk_count`（提交标记）。
  - 消费端按 `index` 重组后校验 `sha256`；重复发布按 `file_key` 幂等。
- 归一化模式（`normalized` 或 `both`）：
  - `fit.index`：文件索引（含 `file_key`、`file_name`、`fit_type`、`data_type`、`size`、`sha256`、归一化消息类型列表）。
  - `activity.summary`（session 18 / activity 34）、`activity.track`（record 20：时间/经纬度/海拔/心率/速度/踏频/功率/温度）、
    `monitor.samples`（monitoring 103/104、stress 275、spo2 269、respiration 297）、
    `sleep.stages` / `sleep.summary`（event 21，event=74）、`hrv.summary`、`fit.meta`（兜底）。
  - 大数组按 `max_packet_bytes / 2` 预算自动分批，单条 MQTT JSON 不超限；所有归一化消息携带 `file_key`。
