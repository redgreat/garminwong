//! egui 图形界面：设备扫描与选择、BLE 直连同步、连接记录、日志、设置与关于。
//!
//! 版式照 racewong 来：顶部标题栏（返回 / 齿轮 / 信息）、底部 30px 状态栏
//! （状态点 + 状态文字 + 待重传 + 日志开关）、可拖高的日志抽屉、
//! 设置页整块卡片 + 未保存确认、关于窗口带遮罩与图标。

use crate::autostart;
use crate::config::{Config, PUBLISH_BOTH, PUBLISH_NORMALIZED, PUBLISH_RAW, Theme};
use crate::history::{ConnectionRecord, History};
use crate::log::LogLevel;
use crate::source::ble::{self, BleEvent, ScannedDevice};
use crate::style::{self, Palette};
use crate::sync::{self, SyncReport};
use crate::t;
use crate::tray::{self, Tray, TrayCommand};
use crate::updater;
use eframe::egui;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Sync,
    Settings,
}

/// 任务阶段：决定状态栏文字、进度环形态和阶段条高亮。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Scanning,
    Connecting,
    /// 已连上，正在握手 / 读目录（还没开始下载）
    Handshake,
    Downloading,
    Publishing,
    Done,
    Failed,
    Cancelled,
}

/// 选中的设备是否确定不是佳明 —— 只有这种情况才弹确认框。
///
/// 抽成纯函数是为了能单测。扫描结果里找不到这台设备时按「未知」处理（不拦），
/// 免得把用户自己的手表误判成非佳明。
fn non_garmin_selected(selected: Option<&str>, devices: &[ScannedDevice]) -> bool {
    let Some(id) = selected else {
        return false;
    };
    match devices.iter().find(|d| d.id == id) {
        Some(d) => !d.is_garmin,
        None => false,
    }
}

impl Phase {
    fn text(self) -> &'static str {
        match self {
            Phase::Idle => "空闲",
            Phase::Scanning => "扫描设备中",
            Phase::Connecting => "连接设备中",
            Phase::Handshake => "握手读目录中",
            Phase::Downloading => "下载文件中",
            Phase::Publishing => "发布到 MQTT",
            Phase::Done => "同步完成",
            Phase::Failed => "同步失败",
            Phase::Cancelled => "已取消",
        }
    }

    fn is_final(self) -> bool {
        matches!(self, Phase::Done | Phase::Failed | Phase::Cancelled)
    }
}

/// 下载 / 发布进度（进度环与阶段条共用）。
#[derive(Default, Clone, Copy)]
struct Progress {
    download_total: usize,
    download_index: usize,
    publish_total: usize,
    publish_index: usize,
}

impl Progress {
    fn reset(&mut self) {
        *self = Self::default();
    }

    fn download_frac(&self) -> Option<f32> {
        if self.download_total > 0 {
            Some((self.download_index as f32 / self.download_total as f32).min(1.0))
        } else {
            None
        }
    }

    fn publish_frac(&self) -> Option<f32> {
        if self.publish_total > 0 {
            Some((self.publish_index as f32 / self.publish_total as f32).min(1.0))
        } else {
            None
        }
    }
}

enum UiEvent {
    ScanDone(Result<Vec<ScannedDevice>, String>),
    Progress(BleEvent),
    Report(Box<SyncReport>),
    Done {
        ok: bool,
        message: String,
        duration: Duration,
    },
    MqttTest(Result<String, String>),
    ReplayDone(Result<usize, String>),
    UpdateChecked(Result<Option<updater::UpdateInfo>, String>),
}

struct App {
    cfg: Config,
    config_path: PathBuf,
    tab: Tab,
    runtime: tokio::runtime::Runtime,
    tx: UnboundedSender<UiEvent>,
    rx: UnboundedReceiver<UiEvent>,
    tray: Option<Tray>,

    running: bool,
    phase: Phase,
    status_text: String,
    logs: Vec<(String, LogLevel, String)>,
    /// 本次同步开始的时刻：用来做看门狗（界面层最后一道保险）
    sync_started: Option<Instant>,

    scanning: bool,
    devices: Vec<ScannedDevice>,
    selected: Option<String>,
    /// 扫描结果列表是否展开。
    ///
    /// 默认收起：racewong 的同步页是「圆钮下面立刻看到结论」，
    /// 设备列表常驻会把运行结果顶到屏幕外，所以平时只留一行。
    scan_expanded: bool,
    progress: Progress,
    cancel_flag: Arc<AtomicBool>,
    /// 本次同步实际连上的蓝牙名（自动选设备时用它写连接记录）
    connected_name: Option<String>,

    report: Option<SyncReport>,
    result_summary: String,
    result_level: LogLevel,
    last_duration: Duration,
    /// 各阶段耗时（阶段文字, 用时）。跑完一次同步后展示在结果卡里，
    /// 跟 racewong 的「各阶段耗时」一行一样，能一眼看出卡在哪一步。
    stage_times: Vec<(&'static str, Duration)>,
    /// 上一个阶段 + 它开始的时刻，用来在阶段切换时结算耗时
    stage_mark: Option<(Phase, Instant)>,
    last_phase: Phase,

    history: History,
    spool_pending: usize,

    applied_theme: Theme,
    snapshot: Config,

    show_logs: bool,
    confirm_close: bool,
    /// 选中了非佳明设备时点同步：先弹一句说明，确认后才真跑
    confirm_non_garmin: bool,

    about_open: bool,
    about_icon: Option<egui::TextureHandle>,
    update_busy: bool,
    update_result: Option<(String, LogLevel)>,
    /// 启动检查更新时发现的新版本号。有值就在状态栏最左边挂一个可点提示，
    /// 不然用户会一直用旧版还不自知（连续两轮反馈都是旧界面就是这个坑）。
    update_available: Option<String>,
    update_url: Option<String>,
    auto_update_checked: bool,

    testing: bool,
    /// MQTT 测试结果（连接正常 / 失败原因），显示在设置页的 MQTT 卡里
    mqtt_test: Option<(String, LogLevel)>,
    /// 下次定时同步的时刻；None 表示还没排上
    next_sync_at: Option<Instant>,
    /// 开机启动项是否已登记（启动时读一次，保存设置时刷新）
    autostart_on: bool,
    /// 首帧：用来做「启动后自动同步」
    first_frame: bool,
    visible: bool,
    /// 调试用：设置 `GARMINWONG_SHOT=<path>` 时，第 10 帧截一张图写到 `<path>.rgba` 后退出。
    shot_path: Option<String>,
    frames: u32,
    /// 排查用：`GARMINWONG_AUTOSCAN=1` 时启动后自动扫一次，结果写进 app.log 后退出。
    ///
    /// 用来在「没法点按钮」的环境里确认设备识别逻辑 —— 比如远程机器、
    /// 没有辅助功能权限（CGEvent 点击无效）的时候。
    autoscan: bool,
    /// 扫描结束后关闭窗口（只在 `autoscan` 模式下用）
    quit_after_scan: bool,
}

/// 这次启动要不要自动扫一遍（排查模式）。
///
/// 三种打开方式，任一命中即可 —— macOS 上把环境变量/参数送进 GUI 进程很麻烦
/// （`launchctl setenv` 在沙箱里被拒、`open --env` 实测不生效），最稳的是在配置目录
/// 里放一个 `autoscan` 标记文件：
///
/// ```text
/// touch ~/Library/Application\ Support/GarminWong/autoscan
/// open -a GarminWong
/// ```
///
/// 扫完写进 app.log 就自动退出。标记文件不会自己消失 —— 用完记得删掉，
/// 否则以后每次启动都会变成「扫一次就退出」。
fn autoscan_requested() -> bool {
    std::env::var("GARMINWONG_AUTOSCAN").ok().as_deref() == Some("1")
        || std::env::args().any(|a| a == "--autoscan")
        || crate::config::project_dir().join("autoscan").exists()
}

pub fn run(cfg: Config, config_path: PathBuf) -> Result<(), String> {
    let mut native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([cfg.gui.width.max(760.0), cfg.gui.height.max(560.0)])
            .with_min_inner_size([720.0, 520.0]),
        ..Default::default()
    };
    // 图标直接内嵌进二进制：打包成 .app / 可执行文件后也能显示，
    // 不依赖运行目录里存在 assets/icon256.png。
    let icon_bytes: &[u8] = include_bytes!("../assets/icon256.png");
    if let Ok(icon) = eframe::icon_data::from_png_bytes(icon_bytes) {
        native_options.viewport = native_options.viewport.with_icon(Arc::new(icon));
    }
    eframe::run_native(
        "GarminWong",
        native_options,
        Box::new(move |cc| {
            setup_fonts(&cc.egui_ctx);
            style::apply(&cc.egui_ctx, cfg.gui.theme);
            Ok(Box::new(App::new(cc, cfg, config_path)))
        }),
    )
    .map_err(|e| e.to_string())
}

fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let paths = [
        "/System/Library/Fonts/PingFang.ttc",
        "/System/Library/Fonts/STHeiti Light.ttc",
        "C:\\Windows\\Fonts\\msyh.ttc",
        "C:\\Windows\\Fonts\\simhei.ttf",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
    ];
    if let Some(path) = paths.iter().find(|p| std::path::Path::new(p).exists()) {
        if let Ok(data) = std::fs::read(path) {
            fonts
                .font_data
                .insert("cjk".to_string(), Arc::new(egui::FontData::from_owned(data)));
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .insert(0, "cjk".to_string());
            fonts
                .families
                .entry(egui::FontFamily::Monospace)
                .or_default()
                .push("cjk".to_string());
        }
    }
    ctx.set_fonts(fonts);
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, cfg: Config, config_path: PathBuf) -> Self {
        let tray = match Tray::new(&cc.egui_ctx) {
            Ok(t) => Some(t),
            Err(e) => {
                eprintln!("托盘初始化失败（不影响主窗口）: {e}");
                None
            }
        };
        let runtime = tokio::runtime::Runtime::new().expect("tokio runtime");
        let (tx, rx) = mpsc::unbounded_channel();
        let history = History::load();
        let spool_pending = sync::spool_pending(&cfg);
        let theme = cfg.gui.theme;
        let mut app = Self {
            snapshot: cfg.clone(),
            applied_theme: theme,
            cfg,
            config_path,
            tab: Tab::Sync,
            runtime,
            tx,
            rx,
            tray,
            running: false,
            phase: Phase::Idle,
            status_text: "就绪".to_string(),
            logs: Vec::new(),
            sync_started: None,
            scanning: false,
            devices: Vec::new(),
            selected: None,
            scan_expanded: false,
            progress: Progress::default(),
            cancel_flag: Arc::new(AtomicBool::new(false)),
            connected_name: None,
            report: None,
            result_summary: String::new(),
            result_level: LogLevel::Info,
            last_duration: Duration::ZERO,
            stage_times: Vec::new(),
            stage_mark: None,
            last_phase: Phase::Idle,
            history,
            spool_pending,
            show_logs: false,
            confirm_close: false,
            confirm_non_garmin: false,
            about_open: false,
            about_icon: None,
            update_busy: false,
            update_result: None,
            update_available: None,
            update_url: None,
            auto_update_checked: false,
            testing: false,
            mqtt_test: None,
            next_sync_at: None,
            autostart_on: autostart::is_enabled(),
            first_frame: true,
            visible: true,
            shot_path: std::env::var("GARMINWONG_SHOT").ok(),
            frames: 0,
            // 环境变量和命令行参数都认：`open -a GarminWong.app --args --autoscan`
            // 是唯一能把参数送进 GUI 进程的方式（launchctl setenv 在沙箱里用不了）。
            autoscan: autoscan_requested(),
            quit_after_scan: false,
        };
        // 调试用：GARMINWONG_TAB=settings / GARMINWONG_ABOUT=1（只在 debug 构建生效）
        if !cfg!(debug_assertions) {
            // 发布版不接受这些环境变量
        } else if std::env::var("GARMINWONG_TAB").ok().as_deref() == Some("settings") {
            app.snapshot = app.cfg.clone();
            app.tab = Tab::Settings;
        }
        if std::env::var("GARMINWONG_ABOUT").ok().as_deref() == Some("1") {
            app.about_open = true;
        }
        app.log(LogLevel::Info, "GarminWong 已启动：BLE 直连取 FIT，只发布到 MQTT");
        app.log(LogLevel::Info, format!("配置文件: {}", app.config_path.display()));
        app.log(
            LogLevel::Info,
            format!(
                "MQTT 目标: {} · 发布模式 {}",
                app.cfg.mqtt.summary(),
                app.cfg.sync.publish_mode_label()
            ),
        );
        // 恢复上次选中的设备（扫描结果回来后再对上号）
        if let Some(last) = app.history.last().cloned() {
            app.selected = Some(last.id.clone());
            app.log(LogLevel::Info, format!("上次连接过 {}，已恢复选中", last.name));
        }
        if app.spool_pending > 0 {
            app.log(
                LogLevel::Warn,
                format!("本地有 {} 条上次失败的消息待重传", app.spool_pending),
            );
        }
        app
    }

    fn log(&mut self, level: LogLevel, msg: impl Into<String>) {
        let at = chrono::Local::now();
        let msg = msg.into();
        // 同时落到磁盘：界面上只留最近几百行，用户遇到「扫不到佳明」这类问题
        // 时能把完整日志发过来 —— 光靠截图看不出扫描到底看到了哪些设备。
        append_log_file(&at, level, &msg);
        let line = (at.format("%Y-%m-%d %H:%M:%S").to_string(), level, msg);
        self.logs.push(line);
        let cap = self.cfg.behavior.log_lines();
        if self.logs.len() > cap {
            let excess = self.logs.len() - cap;
            self.logs.drain(0..excess);
        }
    }

    /// 界面层看门狗：同步任务万一真的挂住（蓝牙栈不回调、设备半死不活），
    /// 也要在有限时间里把状态收回来 —— 否则圆钮永远红着、一句错都不报。
    fn watchdog(&mut self) {
        let Some(started) = self.sync_started else {
            return;
        };
        if !self.running {
            self.sync_started = None;
            return;
        }
        let elapsed = started.elapsed();
        // 连接阶段最迟 90 秒必须连上：connect 内部每一步都有超时，
        // 加起来远小于这个数，超了只可能是我们没想到的地方挂住了。
        if self.phase == Phase::Connecting
            && self.connected_name.is_none()
            && elapsed > Duration::from_secs(90)
        {
            self.abort_sync(format!(
                "连接超时（{} 秒）：设备没有响应。请确认它已开蓝牙、屏幕常亮，\
                 并且手机上的 Garmin Connect 已退出（手表同一时间只能连一个主机）",
                elapsed.as_secs()
            ));
            return;
        }
        // 握手 / 读目录：内部各有一次 120 秒超时，这里留 240 秒兜底
        if self.phase == Phase::Handshake && elapsed > Duration::from_secs(240) {
            self.abort_sync("握手读目录超时（4 分钟）：设备没有响应，已强制停止".to_string());
            return;
        }
        // 整轮同步的硬上限：比 sync::ble_sync 的总超时再宽一点
        if elapsed > Duration::from_secs(960) {
            self.abort_sync("同步超时（16 分钟）：设备一直没有响应，已强制停止".to_string());
        }
    }

    /// 结算各阶段耗时：阶段一变就把上一段的时间记下来。
    ///
    /// 放在 update 里统一做，省得每个 `self.phase = ...` 的赋值点都记得手动打点。
    /// 太短的阶段（几十毫秒那种）直接丢掉，否则「各阶段耗时」里会塞一堆 0.0 秒。
    fn tick_stage_times(&mut self) {
        if self.phase == self.last_phase {
            return;
        }
        self.last_phase = self.phase;
        if let Some((marked, at)) = self.stage_mark.take() {
            let spent = at.elapsed();
            if marked != Phase::Idle && spent >= Duration::from_millis(50) {
                self.stage_times.push((marked.text(), spent));
            }
        }
        // 只有真正在跑才重新打点；停下来就不记了，免得「同步完成」也占一行
        if self.running {
            self.stage_mark = Some((self.phase, Instant::now()));
        }
    }

    /// 开跑前清空上一轮的阶段耗时。
    fn reset_stage_times(&mut self) {
        self.stage_times.clear();
        self.stage_mark = Some((self.phase, Instant::now()));
        self.last_phase = self.phase;
    }

    /// 强制结束一次卡住的同步：复位界面状态 + 落一条错误记录。
    fn abort_sync(&mut self, message: String) {
        self.cancel_flag.store(true, Ordering::SeqCst);
        self.running = false;
        self.sync_started = None;
        self.phase = Phase::Failed;
        self.result_summary = message.clone();
        self.result_level = LogLevel::Error;
        self.status_text = message.clone();
        self.log(LogLevel::Error, &message);
        self.spool_pending = sync::spool_pending(&self.cfg);
        self.record_connection(false, &message);
    }

    fn drain_events(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                UiEvent::ScanDone(res) => {
                    self.scanning = false;
                    self.phase = if self.running { self.phase } else { Phase::Idle };
                    match res {
                        Ok(devices) => {
                            let garmin = devices.iter().filter(|d| d.is_garmin).count();
                            if garmin == 0 {
                                self.log(
                                    LogLevel::Warn,
                                    format!(
                                        "扫描到 {} 个蓝牙设备，但没有一个像佳明。\
                                         佳明设备要先进「配对智能手机」界面才会广播（见下方提示）",
                                        devices.len()
                                    ),
                                );
                            } else {
                                self.log(
                                    LogLevel::Info,
                                    format!("扫描到 {} 个蓝牙设备（其中 {} 台像佳明）", devices.len(), garmin),
                                );
                            }
                            // 把每台设备的广播内容都记一条，排查「佳明到底有没有广播」时用。
                            // 列表里也显示同一份信息，日志只是留个可追溯的记录。
                            for d in devices.iter() {
                                self.log(
                                    LogLevel::Info,
                                    format!(
                                        "  广播：{}（{}，{}）",
                                        d.name,
                                        d.rssi.map(|r| format!("{r} dBm")).unwrap_or_default(),
                                        d.detail
                                    ),
                                );
                            }
                            // 选中项失效（设备不在这次结果里）就自动挑一台佳明。
                            // 只在真有佳明时才自动选：扫不到佳明却替用户选中一台
                            // 非佳明设备，点下去只会得到「它不是佳明设备」这句错，
                            // 反而让人以为软件有问题。
                            let still_there = self
                                .selected
                                .as_ref()
                                .is_some_and(|id| devices.iter().any(|d| &d.id == id));
                            if !still_there {
                                self.selected = devices
                                    .iter()
                                    .find(|d| d.is_garmin)
                                    .map(|d| d.id.clone());
                                if let Some(id) = &self.selected {
                                    if let Some(d) = devices.iter().find(|d| &d.id == id) {
                                        self.history.select(&d.id, &d.name);
                                    }
                                }
                            }
                            self.devices = devices;
                        }
                        Err(e) => {
                            self.log(LogLevel::Error, format!("扫描失败: {e}"));
                            self.status_text = format!("扫描失败: {e}");
                        }
                    }
                    if self.autoscan {
                        self.quit_after_scan = true;
                    }
                }
                UiEvent::Progress(ev) => self.on_ble_event(ev),
                UiEvent::Report(report) => {
                    self.report = Some(*report);
                }
                UiEvent::Done {
                    ok,
                    message,
                    duration,
                } => {
                    self.running = false;
                    self.sync_started = None;
                    self.last_duration = duration;
                    self.result_summary = message.clone();
                    self.result_level = if ok { LogLevel::Success } else { LogLevel::Error };
                    self.phase = if ok {
                        Phase::Done
                    } else if self.cancel_flag.load(Ordering::SeqCst) {
                        Phase::Cancelled
                    } else {
                        Phase::Failed
                    };
                    self.status_text = message.clone();
                    self.log(if ok { LogLevel::Success } else { LogLevel::Error }, &message);
                    self.spool_pending = sync::spool_pending(&self.cfg);
                    self.record_connection(ok, &message);
                }
                UiEvent::MqttTest(res) => {
                    self.testing = false;
                    match res {
                        Ok(info) => {
                            self.log(LogLevel::Success, &info);
                            self.status_text = "MQTT 连接正常".to_string();
                            self.mqtt_test = Some((info, LogLevel::Success));
                        }
                        Err(e) => {
                            self.log(LogLevel::Error, format!("MQTT 连接失败: {e}"));
                            self.status_text = "MQTT 连接失败".to_string();
                            self.mqtt_test = Some((format!("连接失败：{e}"), LogLevel::Error));
                        }
                    }
                }
                UiEvent::ReplayDone(res) => {
                    match res {
                        Ok(n) => {
                            self.spool_pending = sync::spool_pending(&self.cfg);
                            self.log(LogLevel::Success, format!("补传完成：{n} 条消息"));
                        }
                        Err(e) => self.log(LogLevel::Error, format!("补传失败: {e}")),
                    }
                }
                UiEvent::UpdateChecked(res) => {
                    self.update_busy = false;
                    match res {
                        Ok(Some(info)) => {
                            self.update_available = Some(info.version.clone());
                            self.update_result = Some((
                                format!("发现新版本 {}（当前 {}）", info.version, env!("CARGO_PKG_VERSION")),
                                LogLevel::Info,
                            ));
                            self.update_url = Some(info.url);
                        }
                        Ok(None) => {
                            self.update_available = None;
                            self.update_result =
                                Some((format!("已经是最新版本 {}", env!("CARGO_PKG_VERSION")), LogLevel::Success));
                            self.update_url = None;
                        }
                        Err(e) => {
                            self.update_available = None;
                            self.update_result = Some((format!("检查更新失败：{e}"), LogLevel::Warn));
                            self.update_url = None;
                        }
                    }
                }
            }
        }
    }

    /// 把 BLE 事件翻成界面状态：进度环、阶段条、日志。
    fn on_ble_event(&mut self, ev: BleEvent) {
        match ev {
            BleEvent::Notice { text } => {
                // 配对指引、目录条数、跳过原因都走这里 —— 以前这些信息直接丢了
                self.status_text = text.clone();
                self.log(LogLevel::Info, &text);
            }
            BleEvent::Connected { name } => {
                self.connected_name = Some(name.clone());
                self.phase = Phase::Handshake;
                self.status_text = format!("已连接 {name}，正在握手读目录…");
                self.log(LogLevel::Success, format!("已连接 {name}"));
            }
            BleEvent::Directory { total } => {
                self.progress.download_total = total;
                self.progress.download_index = 0;
                self.phase = Phase::Downloading;
                self.log(LogLevel::Info, format!("设备目录里有 {total} 个待下载文件"));
            }
            BleEvent::DownloadStart {
                name,
                index,
                total,
                size,
            } => {
                self.progress.download_total = total;
                self.progress.download_index = index.saturating_sub(1);
                self.phase = Phase::Downloading;
                self.log(
                    LogLevel::Info,
                    format!("[{index}/{total}] 下载 {name}（{size} 字节）"),
                );
            }
            BleEvent::DownloadDone {
                name,
                index,
                total,
                size,
            } => {
                self.progress.download_index = index;
                self.log(
                    LogLevel::Success,
                    format!("[{index}/{total}] {name} 完成（{size} 字节）"),
                );
            }
            BleEvent::DownloadFailed {
                name,
                index,
                total,
                error,
            } => {
                self.log(
                    LogLevel::Error,
                    format!("[{index}/{total}] {name} 下载失败：{error}"),
                );
            }
            BleEvent::Skipped { name, reason } => {
                self.log(LogLevel::Warn, format!("跳过 {name}：{reason}"));
            }
            BleEvent::PublishStart { total } => {
                self.progress.publish_total = total;
                self.progress.publish_index = 0;
                self.phase = Phase::Publishing;
                self.log(LogLevel::Info, format!("开始发布 {total} 个文件到 MQTT"));
            }
            BleEvent::Published {
                index,
                total,
                file,
                messages,
            } => {
                self.progress.publish_index = index;
                self.log(
                    LogLevel::Success,
                    format!("[{index}/{total}] 已发布 {file}（{messages} 条消息）"),
                );
            }
            BleEvent::Cancelled => {
                self.log(LogLevel::Warn, "已取消：不再下载后续文件");
            }
            BleEvent::Finished => {}
        }
    }

    /// 定时同步：到点且空闲就自动跑一次。
    fn tick_schedule(&mut self) {
        if !self.cfg.behavior.schedule_enabled {
            self.next_sync_at = None;
            return;
        }
        let interval = Duration::from_secs(self.cfg.behavior.schedule_mins() as u64 * 60);
        match self.next_sync_at {
            None => self.next_sync_at = Some(Instant::now() + interval),
            Some(at) if Instant::now() >= at && !self.running && !self.scanning => {
                self.next_sync_at = Some(Instant::now() + interval);
                if self.cfg.mqtt.ready() {
                    let mins = self.cfg.behavior.schedule_mins();
                    self.log(LogLevel::Info, format!("定时同步到点（每 {mins} 分钟一次）"));
                    self.auto_sync();
                }
            }
            _ => {}
        }
    }

    /// 下次定时同步还有多久（设置页显示用）。
    fn schedule_countdown(&self) -> Option<Duration> {
        if !self.cfg.behavior.schedule_enabled {
            return None;
        }
        self.next_sync_at.map(|at| at.saturating_duration_since(Instant::now()))
    }

    fn poll_tray(&mut self, ctx: &egui::Context) {
        let mut cmds = Vec::new();
        if let Some(tray) = &self.tray {
            while let Some(cmd) = tray.poll() {
                cmds.push(cmd);
            }
        }
        for cmd in cmds {
            match cmd {
                TrayCommand::Show => {
                    self.visible = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                TrayCommand::Quit => {
                    tray::set_quit_requested();
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
    }

    fn handle_close(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.viewport().close_requested()) {
            if self.cfg.gui.close_to_tray && !tray::quit_requested() && self.tray.is_some() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                self.visible = false;
            } else {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    fn palette(&self) -> Palette {
        style::palette(self.cfg.gui.theme)
    }

    /// 调试截图：`GARMINWONG_SHOT=/tmp/shot` 时把一帧写出来再退出（只在 debug 构建生效）。
    fn debug_screenshot(&mut self, ctx: &egui::Context) {
        if !cfg!(debug_assertions) {
            return;
        }
        let Some(path) = self.shot_path.clone() else {
            return;
        };
        self.frames += 1;
        if self.frames == 10 {
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(Default::default()));
        }
        let image = ctx.input(|i| {
            i.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(image) = image {
            let (w, h) = (image.size[0], image.size[1]);
            let mut out = Vec::with_capacity(w * h * 4 + 32);
            out.extend_from_slice(format!("{w} {h}\n").as_bytes());
            for c in &image.pixels {
                out.push(c.r());
                out.push(c.g());
                out.push(c.b());
                out.push(c.a());
            }
            let _ = std::fs::write(format!("{path}.rgba"), out);
            eprintln!("截图已写入 {path}.rgba");
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn set_theme(&mut self, ctx: &egui::Context, theme: Theme) {
        if self.cfg.gui.theme == theme {
            return;
        }
        self.cfg.gui.theme = theme;
        self.snapshot.gui.theme = theme;
        style::apply(ctx, theme);
        self.applied_theme = theme;
        // 主题改了立刻落盘：不然切了明暗、下次启动又变回去，像是没生效
        if let Err(e) = self.cfg.save_example(&self.config_path) {
            self.log(LogLevel::Warn, format!("保存主题失败: {e}"));
        }
    }

    // ------------------------------------------------------------------
    // 动作
    // ------------------------------------------------------------------

    fn open_settings(&mut self) {
        self.snapshot = self.cfg.clone();
        self.tab = Tab::Settings;
    }

    fn request_close_settings(&mut self) {
        if self.cfg != self.snapshot {
            self.confirm_close = true;
        } else {
            self.tab = Tab::Sync;
        }
    }

    /// 把「开机启动」开关落到系统自启项（成功/失败都写日志并刷新显示状态）。
    fn apply_autostart(&mut self) {
        if self.cfg.behavior.autostart {
            match autostart::enable() {
                Ok(rep) => {
                    self.autostart_on = true;
                    if rep.active_now {
                        self.log(
                            LogLevel::Success,
                            format!("已登记开机启动: {}", rep.path.display()),
                        );
                    } else {
                        // plist 已落盘，下次登录 launchd 会自己加载
                        self.log(
                            LogLevel::Warn,
                            format!(
                                "已写入 {}，launchctl 未能立即加载，下次登录生效",
                                rep.path.display()
                            ),
                        );
                    }
                }
                Err(e) => {
                    self.autostart_on = autostart::is_enabled();
                    self.log(LogLevel::Error, format!("登记开机启动失败: {e}"));
                }
            }
        } else {
            match autostart::disable() {
                Ok(()) => {
                    self.autostart_on = false;
                    self.log(LogLevel::Info, "已取消开机启动");
                }
                Err(e) => {
                    self.autostart_on = autostart::is_enabled();
                    self.log(LogLevel::Error, format!("取消开机启动失败: {e}"));
                }
            }
        }
    }

    fn save_config(&mut self) {
        match self.cfg.save_example(&self.config_path) {
            Ok(()) => {
                self.snapshot = self.cfg.clone();
                self.spool_pending = sync::spool_pending(&self.cfg);
                // 间隔改了就让下次同步重新计时，避免沿用旧节奏
                self.next_sync_at = None;
                self.log(LogLevel::Success, format!("配置已保存 {}", self.config_path.display()));
            }
            Err(e) => {
                self.log(LogLevel::Error, format!("保存配置失败: {e}"));
            }
        }
    }

    fn discard_edits(&mut self) {
        self.cfg = self.snapshot.clone();
    }

    fn start_scan(&mut self) {
        if self.scanning {
            return;
        }
        self.scanning = true;
        self.phase = Phase::Scanning;
        // 扫的时候把列表摊开，用户才知道在扫什么
        self.scan_expanded = true;
        self.status_text = "正在扫描附近的蓝牙设备…".to_string();
        let secs = self.cfg.source.ble_scan_secs.clamp(3, 60);
        self.log(LogLevel::Info, format!("开始扫描蓝牙设备（约 {secs} 秒）"));
        let tx = self.tx.clone();
        self.runtime.spawn(async move {
            let res = ble::scan(Duration::from_secs(secs)).await;
            let _ = tx.send(UiEvent::ScanDone(res));
        });
    }

    fn start_sync(&mut self) {
        if self.running {
            return;
        }
        // 选中了非佳明设备：先说清楚一定读不到，别让用户点下去干等一场。
        // 用户仍可以「仍然试试」——有些设备名字广播得怪，但确实是佳明。
        if non_garmin_selected(self.selected.as_deref(), &self.devices) {
            self.confirm_non_garmin = true;
            return;
        }
        self.run_sync();
    }

    /// 定时 / 启动后的自动同步：选中了非佳明设备就直接跳过，
    /// 不弹窗打扰（后台任务不该等人点确认）。
    fn auto_sync(&mut self) {
        if self.running {
            return;
        }
        if non_garmin_selected(self.selected.as_deref(), &self.devices) {
            self.log(LogLevel::Warn, "选中的设备不是佳明，自动同步已跳过");
            return;
        }
        self.run_sync();
    }

    fn run_sync(&mut self) {
        if self.running {
            return;
        }
        if !self.cfg.mqtt.ready() {
            self.result_level = LogLevel::Warn;
            self.result_summary = "还没填 MQTT broker，先去设置页填好".to_string();
            self.log(LogLevel::Warn, "还没填 MQTT broker，无法发布");
            self.tab = Tab::Settings;
            self.open_settings();
            return;
        }
        let filter = self.selected.clone();
        let device_name = self
            .devices
            .iter()
            .find(|d| Some(&d.id) == filter.as_ref())
            .map(|d| d.name.clone())
            .unwrap_or_else(|| filter.clone().unwrap_or_else(|| "自动选择".to_string()));

        self.running = true;
        self.sync_started = Some(Instant::now());
        self.phase = Phase::Connecting;
        // 一开始跑就收起设备列表：这时候该看的是进度和结论
        self.scan_expanded = false;
        self.reset_stage_times();
        self.progress.reset();
        self.report = None;
        self.result_summary.clear();
        self.status_text = format!("正在连接 {device_name}…");
        self.cancel_flag = Arc::new(AtomicBool::new(false));
        self.connected_name = None;
        self.log(
            LogLevel::Info,
            format!("开始同步：目标设备 {device_name}，发布到 {}", self.cfg.mqtt.summary()),
        );

        let cfg = self.cfg.clone();
        let flag = self.cancel_flag.clone();
        let tx = self.tx.clone();
        let tx_events = self.tx.clone();
        let sink: ble::EventSink = Arc::new(std::sync::Mutex::new(Box::new(move |ev| {
            let _ = tx_events.send(UiEvent::Progress(ev));
        })));
        self.runtime.spawn(async move {
            let started = Instant::now();
            let res = sync::ble_sync(&cfg, filter.as_deref(), false, false, Some(sink), Some(flag)).await;
            let duration = started.elapsed();
            match res {
                Ok(report) => {
                    let ok = report.errors.is_empty();
                    let message = if report.files_published == 0 && report.errors.is_empty() {
                        // 没有 note 才敢说「没有新文件」：目录是空的时候那句话是错的
                        if report.note.is_empty() {
                            "没有新文件需要同步（设备上的文件都已发布过）".to_string()
                        } else {
                            report.note.clone()
                        }
                    } else {
                        report.summary()
                    };
                    let _ = tx.send(UiEvent::Report(Box::new(report)));
                    let _ = tx.send(UiEvent::Done { ok, message, duration });
                }
                Err(e) => {
                    let _ = tx.send(UiEvent::Done {
                        ok: false,
                        message: format!("同步失败：{e}"),
                        duration,
                    });
                }
            }
        });
    }

    fn cancel_sync(&mut self) {
        if !self.running {
            return;
        }
        self.cancel_flag.store(true, Ordering::SeqCst);
        self.log(LogLevel::Warn, "正在取消：当前文件下载完后停止");
        self.status_text = "正在取消…".to_string();
    }

    fn start_test_mqtt(&mut self) {
        if self.testing {
            return;
        }
        self.testing = true;
        self.mqtt_test = None;
        self.log(LogLevel::Info, format!("测试 MQTT 连接：{}", self.cfg.mqtt.summary()));
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        self.runtime.spawn(async move {
            let res = sync::test_mqtt(&cfg).await;
            let _ = tx.send(UiEvent::MqttTest(res));
        });
    }

    fn start_replay(&mut self) {
        if self.running {
            return;
        }
        self.log(LogLevel::Info, "开始补传上次失败的消息");
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        self.runtime.spawn(async move {
            let res = sync::replay(&cfg).await;
            let _ = tx.send(UiEvent::ReplayDone(res));
        });
    }

    fn check_update(&mut self) {
        if self.update_busy {
            return;
        }
        self.update_busy = true;
        self.update_result = None;
        let tx = self.tx.clone();
        self.runtime.spawn(async move {
            let res = updater::check(env!("CARGO_PKG_VERSION")).await;
            let _ = tx.send(UiEvent::UpdateChecked(res));
        });
    }

    fn open_release_page(&mut self, ctx: &egui::Context) {
        let url = self
            .update_url
            .clone()
            .unwrap_or_else(|| updater::releases_url().to_string());
        ctx.open_url(egui::OpenUrl::new_tab(url));
    }

    fn record_connection(&mut self, ok: bool, message: &str) {
        // 优先用选中设备的 id；没选中（自动挑设备）时退回实际连上的蓝牙名
        let (id, name) = match self.selected.clone() {
            Some(id) => {
                let name = self
                    .devices
                    .iter()
                    .find(|d| d.id == id)
                    .map(|d| d.name.clone())
                    .unwrap_or_else(|| id.clone());
                (id, name)
            }
            None => match self.connected_name.clone() {
                Some(name) if !name.is_empty() => (name.clone(), name),
                _ => return,
            },
        };
        let (files, messages) = self
            .report
            .as_ref()
            .map(|r| (r.files_published, r.messages_published))
            .unwrap_or((0, 0));
        self.history.push(ConnectionRecord {
            at: chrono::Local::now().to_rfc3339(),
            name,
            id,
            ok,
            files,
            messages,
            detail: if ok {
                String::new()
            } else {
                message.chars().take(120).collect()
            },
        });
    }

    fn selected_device(&self) -> Option<&ScannedDevice> {
        let id = self.selected.as_ref()?;
        self.devices.iter().find(|d| &d.id == id)
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.applied_theme != self.cfg.gui.theme {
            style::apply(ctx, self.cfg.gui.theme);
            self.applied_theme = self.cfg.gui.theme;
        }
        // 每次启动静默查一次更新：有新版就在「关于」里提示，连不上就当没有
        if !self.auto_update_checked {
            self.auto_update_checked = true;
            if self.cfg.behavior.auto_check_update {
                self.check_update();
            }
        }
        self.poll_tray(ctx);
        self.handle_close(ctx);
        self.drain_events();
        self.watchdog();
        self.tick_stage_times();
        self.tick_schedule();
        self.debug_screenshot(ctx);
        // 排查模式：扫完就退出，好让 app.log 里留下完整的设备名单
        if self.quit_after_scan {
            self.quit_after_scan = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if self.running {
            ctx.request_repaint_after(Duration::from_millis(120));
        } else {
            ctx.request_repaint_after(Duration::from_millis(250));
        }

        if !self.visible {
            return;
        }

        // 首帧：按设置决定是否启动后立刻同步一次
        if self.first_frame {
            self.first_frame = false;
            if self.autoscan {
                // 排查模式：启动后自动扫一次就退出。给「没法点按钮」的环境用
                // （远程机器、没有辅助功能权限），结果全在 app.log 里。
                self.log(LogLevel::Info, "排查模式（GARMINWONG_AUTOSCAN）：启动后自动扫描一次");
                self.start_scan();
            }
            if self.cfg.behavior.sync_on_start && self.cfg.mqtt.ready() {
                self.log(LogLevel::Info, "按设置启动后自动同步一次");
                self.auto_sync();
            }
        }

        let p = self.palette();

        // ---------- 顶部栏：右上角两个图标按钮 ----------
        // 跟 racewong 一样只画图标不写文字（齿轮=设置、i=关于），
        // 文字按钮占的宽度是图标的两三倍，压在右上角显得很吵。
        egui::TopBottomPanel::top("header")
            .exact_height(34.0)
            .frame(
                egui::Frame::side_top_panel(&ctx.style())
                    .fill(p.header)
                    .inner_margin(egui::Margin::symmetric(12, 0)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    // 设置页左上角给「返回」；同步页左上角让给「可更新」提示
                    if self.tab == Tab::Settings {
                        if style::back_button(ui, &p)
                            .on_hover_text(t!("返回同步页", "Back to sync"))
                            .clicked()
                        {
                            self.request_close_settings();
                        }
                    } else if let Some(ver) = &self.update_available {
                        let resp = ui.add(
                            egui::Label::new(
                                egui::RichText::new(format!("● 可更新 {ver}"))
                                    .size(12.0)
                                    .color(p.accent),
                            )
                            .sense(egui::Sense::click()),
                        );
                        if resp
                            .on_hover_text(t!("点这里打开下载页", "click to open the download page"))
                            .clicked()
                        {
                            self.open_release_page(ui.ctx());
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        // right_to_left：先 add 的排最右（跟 racewong 顺序一致）
                        if style::info_button(ui, &p)
                            .on_hover_text(t!("关于", "About"))
                            .clicked()
                        {
                            self.about_open = true;
                        }
                        if self.tab != Tab::Settings {
                            ui.add_space(2.0);
                            if style::gear_button(ui, &p)
                                .on_hover_text(t!("设置", "Settings"))
                                .clicked()
                            {
                                self.open_settings();
                            }
                        }
                    });
                });
            });

        // ---------- 底部状态栏 ----------
        egui::TopBottomPanel::bottom("status_bar")
            .exact_height(30.0)
            .frame(
                egui::Frame::side_top_panel(&ctx.style())
                    .fill(p.header)
                    .inner_margin(egui::Margin::symmetric(12, 0)),
            )
            .show(ctx, |ui| {
                let full = ui.available_rect_before_wrap();
                let mid = full.center().y;
                let font = egui::FontId::proportional(12.0);
                let (dot, text, color) = if self.running {
                    (p.info, format!("运行中 · {}", self.phase.text()), p.text)
                } else if self.phase.is_final() {
                    let color = match self.phase {
                        Phase::Done => p.muted,
                        Phase::Cancelled => p.warn,
                        _ => p.error,
                    };
                    (color, self.phase.text().to_string(), p.muted)
                } else {
                    (p.muted, self.status_text.clone(), p.muted)
                };
                let painter = ui.painter();
                // 状态点：运行中呼吸闪烁
                let dot_color = if self.running {
                    let t = ui.input(|i| i.time) as f32;
                    let alpha = (150.0 + 70.0 * (t * 2.5).sin()) as u8;
                    egui::Color32::from_rgba_unmultiplied(dot.r(), dot.g(), dot.b(), alpha)
                } else {
                    dot
                };
                painter.circle_filled(egui::pos2(full.left() + 4.0, mid), 3.0, dot_color);
                painter.text(
                    egui::pos2(full.left() + 13.0, mid),
                    egui::Align2::LEFT_CENTER,
                    &text,
                    font,
                    color,
                );
                ui.allocate_new_ui(
                    egui::UiBuilder::new()
                        .max_rect(full)
                        .layout(egui::Layout::right_to_left(egui::Align::Center)),
                    |ui| {
                        // right_to_left：先 add 的排最右。
                        // 跟 racewong 一样，状态栏只留「待重传 … 日志」两个，
                        // 日志钉在最右下角；设置 / 关于已经挪回顶部栏右上角。
                        if self.tab == Tab::Sync {
                            if style::tab_button_sized(
                                ui,
                                &p,
                                self.show_logs,
                                t!("日志", "Logs"),
                                egui::vec2(48.0, 20.0),
                            )
                            .clicked()
                            {
                                self.show_logs = !self.show_logs;
                            }
                            ui.add_space(10.0);
                        }
                        // 待重传：有待发时是可点的
                        let pending_text = if self.spool_pending > 0 {
                            format!("待重传 {}", self.spool_pending)
                        } else {
                            t!("无待重传", "nothing pending").to_string()
                        };
                        let pending = ui.add(
                            egui::Label::new(
                                egui::RichText::new(pending_text)
                                    .size(12.0)
                                    .color(if self.spool_pending > 0 { p.warn } else { p.muted }),
                            )
                            .sense(egui::Sense::click()),
                        );
                        if self.spool_pending > 0
                            && pending
                                .on_hover_text(t!("点击重传本地缓存", "click to replay cached messages"))
                                .clicked()
                        {
                            self.start_replay();
                        }
                    },
                );
            });

        // ---------- 日志抽屉 ----------
        if self.show_logs && self.tab == Tab::Sync {
            egui::TopBottomPanel::bottom("logs")
                .resizable(true)
                .default_height(200.0)
                .frame(
                    egui::Frame::side_top_panel(&ctx.style())
                        .fill(p.card)
                        .inner_margin(egui::Margin::symmetric(10, 8)),
                )
                .show(ctx, |ui| self.logs_panel(ui, &p));
        }

        // ---------- 主内容 ----------
        egui::CentralPanel::default()
            .frame(
                egui::Frame::central_panel(&ctx.style())
                    .fill(p.bg)
                    .inner_margin(egui::Margin::symmetric(16, 14)),
            )
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| match self.tab {
                        Tab::Sync => self.sync_tab(ui, &p),
                        Tab::Settings => self.settings_tab(ui, &p),
                    });
            });

        // ---------- 关于 ----------
        if self.about_open {
            self.about_window(ctx, &p);
        }
        // ---------- 未保存确认 ----------
        if self.confirm_close {
            self.confirm_close_window(ctx, &p);
        }
        // ---------- 非佳明设备确认 ----------
        if self.confirm_non_garmin {
            self.non_garmin_window(ctx, &p);
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.tray = None;
    }
}

impl App {
    // ------------------------------------------------------------------
    // 同步页
    // ------------------------------------------------------------------

    fn sync_tab(&mut self, ui: &mut egui::Ui, p: &Palette) {
        // racewong 的顺序：圆钮卡 → 运行结果 → 其余。
        // 设备列表默认不占位（已选中且收起时整块不画），
        // 运行结果才能真正紧跟在圆钮下面。
        self.device_card(ui, p);
        // 用「实际有没有选中的设备」判断，不是 selected 字段本身 ——
        // selected 会从连接记录恢复成旧 id，而扫描列表是空的，
        // 那时必须把扫描卡露出来，否则用户以为已经选好了。
        if self.scan_expanded || self.selected_device().is_none() {
            ui.add_space(10.0);
            self.scan_card(ui, p);
        }
        if self.report.is_some() || self.running || !self.result_summary.is_empty() {
            ui.add_space(10.0);
            self.result_card(ui, p);
        }
        ui.add_space(10.0);
        self.history_card(ui, p);
    }

    /// 主卡：大圆钮 + 两个描边键 + 扫描结果。
    fn device_card(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let selected_name = self
            .selected_device()
            .map(|d| d.name.clone())
            .unwrap_or_else(|| t!("未选择设备", "no device selected").to_string());
        let ring = if !self.running {
            style::RingMode::Hidden
        } else if self.progress.publish_total > 0 || self.phase == Phase::Publishing {
            style::RingMode::Dual {
                download: self.progress.download_frac(),
                upload: self.progress.publish_frac(),
            }
        } else if self.progress.download_total > 0 {
            style::RingMode::Dual {
                download: self.progress.download_frac(),
                upload: None,
            }
        } else {
            style::RingMode::Single {
                progress: None,
                color: p.info,
            }
        };
        let ring_text = if self.running {
            match (
                self.progress.download_total,
                self.progress.publish_total,
            ) {
                (0, 0) => None,
                (dt, 0) => Some(format!(
                    "{} {} / {} · {}",
                    t!("下载", "download"),
                    self.progress.download_index,
                    dt,
                    t!("发布", "publish"),
                )),
                (dt, pt) => Some(format!(
                    "{} {}/{} · {} {}/{}",
                    t!("下载", "download"),
                    self.progress.download_index,
                    dt,
                    t!("发布", "publish"),
                    self.progress.publish_index,
                    pt
                )),
            }
        } else {
            None
        };

        style::card(p).show(ui, |ui| {
            style::fill_card_width(ui);
            // 跟 racewong 一样，主卡不放标题：圆钮自己就是这一屏的主角，
            // 上面再顶一行「设备同步」只会把结果卡往下推。
            // 说明文字挂到圆钮的 hover 里（下面 on_hover_text 已经写了）。
            ui.add_space(2.0);
            ui.vertical_centered(|ui| {
                let label = if self.running {
                    t!("取消同步", "Cancel").to_string()
                } else {
                    t!("开始同步", "Start sync").to_string()
                };
                if style::round_action_button(
                    ui,
                    p,
                    &label,
                    self.running,
                    true,
                    ring,
                    120.0,
                )
                .on_hover_text(if self.running {
                    t!(
                        "点击取消：当前文件下载完之后停止",
                        "click to cancel; stops after the current file"
                    )
                } else {
                    t!(
                        "连上选中的手表，下载 FIT 文件并发布到 MQTT",
                        "connect the selected watch, download FIT files and publish to MQTT"
                    )
                })
                .clicked()
                {
                    if self.running {
                        self.cancel_sync();
                    } else {
                        self.start_sync();
                    }
                }
                if let Some(text) = &ring_text {
                    ui.add_space(2.0);
                    ui.colored_label(p.muted, text.clone());
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.colored_label(p.muted, t!("目标设备", "Target"));
                    ui.label(egui::RichText::new(selected_name).strong().color(p.text));
                });
            });
            ui.add_space(8.0);

            // 两个等宽描边键：扫描设备 / 重传缓存
            // （「测试 MQTT」已挪到设置页，这里不再重复）
            let labels = [t!("扫描设备", "Scan"), t!("重传缓存", "Replay")];
            ui.horizontal(|ui| {
                let gap = 12.0;
                let bw = style::row_button_width(ui, &labels, gap, 130.0, 200.0);
                let total = bw * labels.len() as f32 + gap * (labels.len() - 1) as f32;
                let pad = ((ui.available_width() - total) / 2.0).max(0.0);
                ui.spacing_mut().item_spacing.x = gap;
                ui.add_space(pad);
                if style::outline_button(
                    ui,
                    p,
                    labels[0],
                    p.text,
                    egui::vec2(bw, 34.0),
                    !self.scanning && !self.running,
                )
                .on_hover_text(t!(
                    "扫描附近的蓝牙设备，佳明手表排在最前面",
                    "scan nearby Bluetooth devices; Garmin watches come first"
                ))
                .clicked()
                {
                    self.start_scan();
                }
                if self.scanning {
                    ui.spinner();
                }
                if style::outline_button(
                    ui,
                    p,
                    labels[1],
                    p.text,
                    egui::vec2(bw, 34.0),
                    !self.running && self.spool_pending > 0,
                )
                .on_hover_text(t!(
                    "把上次发布失败、存在本地的那几条消息补发出去",
                    "re-publish the messages cached from a failed run"
                ))
                .clicked()
                {
                    self.start_replay();
                }
            });
            ui.add_space(8.0);
        });
    }

    /// 扫描结果卡。默认收起成一行（只报数量 + 当前目标），
    /// 点「扫描设备」或「展开」才把列表摊开 —— 这样运行结果能紧跟圆钮，
    /// 不会被一屏设备名顶到看不见。
    fn scan_card(&mut self, ui: &mut egui::Ui, p: &Palette) {
        style::card(p).show(ui, |ui| {
            style::fill_card_width(ui);
            ui.horizontal(|ui| {
                style::card_title(ui, p, t!("扫描结果", "Scan results"));
                ui.colored_label(
                    p.muted,
                    format!("{}  {} 台", t!("共", "total"), self.devices.len()),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let label = if self.scan_expanded {
                        t!("收起", "Collapse")
                    } else {
                        t!("展开", "Expand")
                    };
                    if ui
                        .add(
                            egui::Button::new(
                                egui::RichText::new(label).size(12.0).color(p.muted),
                            )
                            .frame(false),
                        )
                        .on_hover_text(t!(
                            "展开 / 收起设备列表",
                            "expand or collapse the device list"
                        ))
                        .clicked()
                    {
                        self.scan_expanded = !self.scan_expanded;
                    }
                });
            });

            // 收起态：只说一句「还没选设备」，不再摊开列表。
            // （已选中且收起时整张卡根本不画，见 sync_tab。）
            if !self.scan_expanded {
                ui.add_space(3.0);
                if non_garmin_selected(self.selected.as_deref(), &self.devices) {
                    ui.colored_label(
                        p.warn,
                        t!(
                            "这台不是佳明设备，读不到 FIT 文件",
                            "this is not a Garmin device; no FIT files can be read"
                        ),
                    );
                } else {
                    // 这条提示要写清楚「设备得先进入配对界面才广播」，
                    // 不然用户只会反复点扫描，以为软件坏了。
                    style::hint(
                        ui,
                        p,
                        t!(
                            "还没选设备：先把佳明设备切到「配对智能手机」界面（它会开始广播），再点上面的「扫描设备」",
                            "No device selected: put the Garmin into pairing mode first, then press Scan"
                        ),
                    );
                }
                return;
            }

            ui.add_space(6.0);
            if self.devices.is_empty() {
                style::hint(
                    ui,
                    p,
                    t!(
                        "还没有扫描结果。点上面的「扫描设备」，选中一台手表再开始同步。",
                        "No scan results yet. Press Scan, pick a watch, then start."
                    ),
                );
            } else {
                egui::ScrollArea::vertical()
                    .id_salt("devices")
                    .max_height(200.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        let mut clicked: Option<(String, String)> = None;
                        for d in &self.devices {
                            let selected = self.selected.as_deref() == Some(d.id.as_str());
                            let resp = device_row(ui, p, d, selected);
                            if resp.clicked() {
                                clicked = Some((d.id.clone(), d.name.clone()));
                            }
                            ui.add_space(4.0);
                        }
                        if let Some((id, name)) = clicked {
                            self.selected = Some(id.clone());
                            self.history.select(&id, &name);
                            self.log(LogLevel::Info, format!("已选中设备 {name}"));
                            // 选完就收起来：下一步该看的是结果，不是设备列表
                            self.scan_expanded = false;
                        }
                    });
                // 一台佳明都没认出来时，给出可操作的排查步骤
                if !self.devices.iter().any(|d| d.is_garmin) {
                    ui.add_space(8.0);
                    style::hint(
                        ui,
                        p,
                        t!(
                            "没认出佳明设备？按这几步来：\n\
                             1. 手表/手持机蓝牙要开着，屏幕别灭；\n\
                             2. 手机上退出 Garmin Connect（或先关手机蓝牙）——\
                             设备同一时间只能连一个主机，被手机占着就不会对外广播；\n\
                             3. eTrex 这类手持机要在「设置 → 蓝牙」里打开并设为可被发现；\n\
                             4. 设备出现在列表里但没有名字时，直接点它选中即可。",
                            "No Garmin device detected? Try:\n\
                             1. Turn Bluetooth on and keep the screen awake;\n\
                             2. Quit Garmin Connect on your phone (or turn phone Bluetooth off) — \
                             a device can only be connected to one host at a time;\n\
                             3. On eTrex-style handhelds, enable Bluetooth and discoverable mode in Settings;\n\
                             4. If a device shows up without a name, just click it to select."
                        ),
                    );
                }
            }
        });
    }

    /// 结果卡：结论横幅 + 指标 + 阶段 + 错误明细。
    fn result_card(&mut self, ui: &mut egui::Ui, p: &Palette) {
        style::card(p).show(ui, |ui| {
            style::fill_card_width(ui);
            ui.horizontal(|ui| {
                let title = if self.running {
                    self.phase.text()
                } else {
                    t!("运行结果", "Result")
                };
                style::card_title(ui, p, title);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if self.last_duration > Duration::ZERO {
                        ui.colored_label(
                            p.muted,
                            format!("{} {:.1}s", t!("耗时", "took"), self.last_duration.as_secs_f32()),
                        );
                    }
                });
            });
            ui.add_space(10.0);

            // ① 结论横幅
            if !self.result_summary.is_empty() {
                let color = match self.result_level {
                    LogLevel::Success => p.success,
                    LogLevel::Warn => p.warn,
                    LogLevel::Error => p.error,
                    LogLevel::Info => p.info,
                };
                style::status_banner(ui, p, color, &self.result_summary.clone());
                ui.add_space(12.0);

                // 蓝牙权限被拒时给个一键入口：重新签名会换 cdhash，
                // macOS 就把权限打回「未决定」，每次更新都得回来点一次。
                if cfg!(target_os = "macos")
                    && !self.running
                    && self.result_level == LogLevel::Error
                    && self.result_summary.contains("蓝牙")
                {
                    ui.horizontal(|ui| {
                        if ui
                            .button(t!("打开蓝牙权限设置", "Open Bluetooth settings"))
                            .clicked()
                        {
                            ui.ctx().open_url(egui::OpenUrl::new_tab(
                                "x-apple.systempreferences:com.apple.preference.security?Privacy_Bluetooth",
                            ));
                        }
                        ui.colored_label(
                            p.muted,
                            t!(
                                "在列表里允许 GarminWong，然后重新扫描",
                                "allow GarminWong in the list, then scan again"
                            ),
                        );
                    });
                    ui.add_space(12.0);
                }
            }

            // ② 指标
            if let Some(report) = &self.report {
                let cells: [(&str, String, egui::Color32); 4] = [
                    (
                        t!("已发布文件", "files"),
                        report.files_published.to_string(),
                        p.success,
                    ),
                    (
                        t!("消息条数", "messages"),
                        report.messages_published.to_string(),
                        p.accent,
                    ),
                    (
                        t!("跳过", "skipped"),
                        report.files_skipped.to_string(),
                        p.muted,
                    ),
                    (
                        t!("失败", "errors"),
                        report.errors.len().to_string(),
                        if report.errors.is_empty() { p.muted } else { p.error },
                    ),
                ];
                style::metric_tiles(ui, p, &cells);
            }

            // ③ 阶段条
            ui.add_space(12.0);
            let stages = [
                t!("连接", "Connect"),
                t!("握手", "Handshake"),
                t!("目录", "Directory"),
                t!("下载", "Download"),
                t!("发布", "Publish"),
            ];
            let reached = match self.phase {
                Phase::Connecting => 1,
                Phase::Handshake => 2,
                Phase::Downloading => 3,
                Phase::Publishing => 4,
                Phase::Done => 5,
                Phase::Failed | Phase::Cancelled => 2,
                _ => 0,
            };
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                for (i, label) in stages.iter().enumerate() {
                    let (color, text) = if i < reached {
                        (p.success, format!("✓ {label}"))
                    } else if i == reached && self.running {
                        (p.info, format!("• {label}"))
                    } else {
                        (p.muted, (*label).to_string())
                    };
                    style::status_pill(ui, p, color, &text, ui.available_width() * 0.24);
                }
            });

            // ③-b 各阶段耗时：跟 racewong 一样，一眼看出卡在哪一步
            let times = self.stage_times.clone();
            if !times.is_empty() {
                ui.add_space(8.0);
                ui.colored_label(p.muted, t!("各阶段耗时", "Stage timings"));
                ui.add_space(3.0);
                let row_w = ui.available_width();
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    for (name, spent) in &times {
                        style::status_pill(
                            ui,
                            p,
                            p.muted,
                            &format!("{name} {}", fmt_duration(*spent)),
                            row_w * 0.22,
                        );
                    }
                });
            }

            // ④ 通道状态：一行说清楚发到哪、什么模式。
            //    （原来同步页单独有一张「发布通道」卡，设置页已经有同样的信息，
            //      这里只留一行，不再占一整块。）
            ui.add_space(10.0);
            let row_w = ui.available_width();
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                let (color, text) = if self.cfg.mqtt.ready() {
                    (p.success, format!("MQTT {}", self.cfg.mqtt.summary()))
                } else {
                    (
                        p.warn,
                        t!("还没配置 MQTT broker", "MQTT broker not configured").to_string(),
                    )
                };
                style::status_pill(ui, p, color, &text, row_w * 0.5);
                style::status_pill(
                    ui,
                    p,
                    p.muted,
                    &format!("{} {}", t!("主题前缀", "prefix"), self.cfg.mqtt.topic_prefix),
                    row_w * 0.28,
                );
                style::status_pill(
                    ui,
                    p,
                    p.muted,
                    &self.cfg.sync.publish_mode_label(),
                    row_w * 0.2,
                );
            });

            // ⑤ 错误明细
            if let Some(report) = &self.report {
                if !report.errors.is_empty() {
                    ui.add_space(12.0);
                    ui.colored_label(
                        p.error,
                        format!("{} {}", t!("错误明细", "Errors"), report.errors.len()),
                    );
                    ui.add_space(4.0);
                    for e in report.errors.iter().take(8) {
                        ui.colored_label(p.error, format!("· {e}"));
                    }
                }
            }
        });
    }

    /// 连接记录卡。
    fn history_card(&mut self, ui: &mut egui::Ui, p: &Palette) {
        style::card(p).show(ui, |ui| {
            style::fill_card_width(ui);
            ui.horizontal(|ui| {
                style::card_title(ui, p, t!("连接记录", "Connection history"));
                ui.colored_label(
                    p.muted,
                    format!("{} 条", self.history.records().len()),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled(
                            !self.history.records().is_empty(),
                            style::small_button(p, t!("清空", "Clear")),
                        )
                        .clicked()
                    {
                        self.history.clear();
                        self.log(LogLevel::Info, "已清空连接记录");
                    }
                });
            });
            ui.add_space(8.0);
            if self.history.records().is_empty() {
                style::hint(
                    ui,
                    p,
                    t!(
                        "还没有记录。每次点「开始同步」都会记一条：设备、结果、文件数。",
                        "Nothing yet. Every sync records the device, result and file count here."
                    ),
                );
            } else {
                egui::ScrollArea::vertical()
                    .id_salt("history")
                    .max_height(180.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        for r in self.history.records() {
                            history_row(ui, p, r);
                        }
                    });
            }
        });
    }

    // ------------------------------------------------------------------
    // 设置页
    // ------------------------------------------------------------------

    fn settings_tab(&mut self, ui: &mut egui::Ui, p: &Palette) {
        // ---------- 外观 ----------
        style::card(p).show(ui, |ui| {
            style::fill_card_width(ui);
            style::card_title_with_help(
                ui,
                p,
                t!("外观", "Appearance"),
                "settings_theme",
                t!(
                    "深色 / 浅色会跟着系统标题栏一起切，选择立即生效并保存。",
                    "Dark or light, applied to the content and the native title bar immediately."
                ),
            );
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                let dark = self.cfg.gui.theme == Theme::Dark;
                if style::theme_card(ui, p, dark, Theme::Dark.label(), true).clicked() {
                    self.set_theme(ui.ctx(), Theme::Dark);
                }
                if style::theme_card(ui, p, !dark, Theme::Light.label(), false).clicked() {
                    self.set_theme(ui.ctx(), Theme::Light);
                }
            });
        });

        ui.add_space(10.0);
        // ---------- MQTT ----------
        style::card(p).show(ui, |ui| {
            style::fill_card_width(ui);
            style::card_title_with_help(
                ui,
                p,
                t!("MQTT", "MQTT"),
                "settings_mqtt",
                t!(
                    "数据只往这里发。Topic 形如 <前缀>/<设备序列号>/data（QoS 1），状态发 <前缀>/<序列号>/status（retained）。",
                    "The only destination. Topics look like <prefix>/<serial>/data (QoS 1) and <prefix>/<serial>/status (retained)."
                ),
            );
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width() * 0.55);
                    field(ui, p, t!("Broker 地址", "Broker"), &mut self.cfg.mqtt.broker, "192.168.1.10", false);
                });
                ui.vertical(|ui| {
                    ui.colored_label(p.muted, t!("端口", "Port"));
                    ui.add_space(3.0);
                    ui.add(
                        egui::DragValue::new(&mut self.cfg.mqtt.port)
                            .range(1..=65535)
                            .speed(1),
                    );
                });
            });
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width() * 0.48);
                    field(ui, p, t!("用户名", "User"), &mut self.cfg.mqtt.user, t!("可留空", "optional"), false);
                });
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width() * 0.48);
                    field(ui, p, t!("密码", "Password"), &mut self.cfg.mqtt.password, "", true);
                });
            });
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width() * 0.48);
                    field(ui, p, t!("Client ID", "Client ID"), &mut self.cfg.mqtt.client_id, "garminwong", false);
                });
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width() * 0.48);
                    field(ui, p, t!("Topic 前缀", "Topic prefix"), &mut self.cfg.mqtt.topic_prefix, "garmin", false);
                });
            });
            ui.horizontal(|ui| {
                ui.colored_label(p.muted, t!("保活（秒）", "Keepalive"));
                ui.add(egui::DragValue::new(&mut self.cfg.mqtt.keepalive_secs).range(10..=600));
                ui.add_space(12.0);
                if ui
                    .add_enabled(!self.testing, style::secondary_button(p, t!("测试连接", "Test")))
                    .clicked()
                {
                    self.start_test_mqtt();
                }
                if self.testing {
                    ui.spinner();
                }
            });
        });

        ui.add_space(10.0);
        // ---------- 设备 ----------
        style::card(p).show(ui, |ui| {
            style::fill_card_width(ui);
            style::card_title_with_help(
                ui,
                p,
                t!("设备", "Device"),
                "settings_device",
                t!(
                    "设备在同步页扫描结果里点选；这里只管扫描时长和下载完是否归档。",
                    "Pick the watch from the scan results; here you only set scan duration and archiving."
                ),
            );
            ui.add_space(12.0);
            style::toggle_row(ui, p, t!("启用 BLE 直连", "Use BLE"), &mut self.cfg.source.ble);
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.colored_label(p.muted, t!("扫描时长", "Scan duration"));
                ui.add(egui::DragValue::new(&mut self.cfg.source.ble_scan_secs).range(3..=60));
                ui.colored_label(p.muted, t!("秒", "s"));
            });
            ui.add_space(12.0);
            style::toggle_row(
                ui,
                p,
                t!("同步后把文件标记为已归档（释放手表空间）", "Archive files after sync"),
                &mut self.cfg.source.ble_archive,
            );
        });

        ui.add_space(10.0);
        // ---------- 发布 ----------
        style::card(p).show(ui, |ui| {
            style::fill_card_width(ui);
            style::card_title_with_help(
                ui,
                p,
                t!("发布", "Publish"),
                "settings_publish",
                t!(
                    "raw 只发 FIT 原始字节（fit.begin/chunk/end），normalized 只发解析后的归一化 JSON，both 两者都发。",
                    "raw publishes the FIT bytes, normalized publishes parsed JSON, both sends both."
                ),
            );
            ui.add_space(12.0);
            let choices = [
                (PUBLISH_RAW, t!("只发原始 FIT", "raw FIT only"), t!("消费端自己解析", "consumer parses")),
                (PUBLISH_NORMALIZED, t!("只发归一化 JSON", "normalized JSON"), t!("已解析成结构化字段", "structured fields")),
                (PUBLISH_BOTH, t!("两者都发", "both"), t!("原始 + 归一化", "raw and normalized")),
            ];
            let w = ((ui.available_width() - 24.0) / 3.0).max(150.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                for (value, title, sub) in choices.iter() {
                    if style::choice_card(ui, p, self.cfg.sync.publish_mode() == *value, title, sub, egui::vec2(w, 58.0))
                        .clicked()
                        && self.cfg.sync.publish_mode() != *value
                    {
                        self.cfg.sync.publish_mode = value.to_string();
                    }
                }
            });
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.colored_label(p.muted, t!("分片字节", "Chunk bytes"));
                ui.add(egui::DragValue::new(&mut self.cfg.sync.chunk_bytes).range(512..=6000).speed(64));
                ui.add_space(16.0);
                ui.colored_label(p.muted, t!("最大报文", "Max packet"));
                ui.add(egui::DragValue::new(&mut self.cfg.sync.max_packet_bytes).range(2048..=65536).speed(256));
            });
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.colored_label(p.muted, t!("FIT 类型", "FIT types"));
                let mut joined = self.cfg.sync.fit_types.join(",");
                if ui
                    .add(egui::TextEdit::singleline(&mut joined).desired_width(280.0))
                    .changed()
                {
                    self.cfg.sync.fit_types = joined
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                }
                style::help_icon(
                    ui,
                    p,
                    "fit_types_help",
                    t!(
                        "逗号分隔，如 FIT_TYPE_4,FIT_TYPE_32；留空同步 activity / monitor / sleep / hrv 等默认集合。",
                        "Comma separated, e.g. FIT_TYPE_4,FIT_TYPE_32; blank uses the default set."
                    ),
                );
            });
        });

        ui.add_space(10.0);
        // ---------- 启动与计划 ----------
        style::card(p).show(ui, |ui| {
            style::fill_card_width(ui);
            style::card_title_with_help(
                ui,
                p,
                t!("启动与计划", "Startup & schedule"),
                "settings_schedule",
                t!(
                    "开机启动会写入系统自启项；定时同步按固定间隔自动连手表取新文件（没有新文件时不会发任何消息）。",
                    "Autostart registers the app with the OS; scheduled sync connects on a fixed interval and publishes nothing when there is nothing new."
                ),
            );
            ui.add_space(12.0);
            let on = self.cfg.behavior.autostart;
            style::toggle_row(
                ui,
                p,
                t!("开机启动", "Start at login"),
                &mut self.cfg.behavior.autostart,
            );
            if self.cfg.behavior.autostart != on {
                // 切换时立刻写入 / 移除系统自启项，不等保存
                self.apply_autostart();
            }
            ui.add_space(2.0);
            ui.colored_label(
                p.muted,
                format!(
                    "{} · {}",
                    autostart::platform_hint(),
                    if self.autostart_on {
                        t!("当前已登记", "registered now")
                    } else {
                        t!("当前未登记", "not registered")
                    }
                ),
            );
            ui.add_space(12.0);
            style::toggle_row(
                ui,
                p,
                t!("定时同步", "Scheduled sync"),
                &mut self.cfg.behavior.schedule_enabled,
            );
            ui.horizontal(|ui| {
                ui.colored_label(p.muted, t!("间隔", "Every"));
                ui.add_enabled(
                    self.cfg.behavior.schedule_enabled,
                    egui::DragValue::new(&mut self.cfg.behavior.schedule_mins).range(5..=1440),
                );
                ui.colored_label(p.muted, t!("分钟", "min"));
                ui.add_space(12.0);
                if let Some(left) = self.schedule_countdown() {
                    ui.colored_label(
                        p.info,
                        format!(
                            "{} {:.0} {}",
                            t!("下次", "next in"),
                            (left.as_secs_f32() / 60.0).ceil(),
                            t!("分钟", "min")
                        ),
                    );
                }
            });
            ui.add_space(12.0);
            style::toggle_row(
                ui,
                p,
                t!("启动后自动同步一次", "Sync once on launch"),
                &mut self.cfg.behavior.sync_on_start,
            );
            ui.add_space(12.0);
            style::toggle_row(
                ui,
                p,
                t!("启动时检查更新", "Check for updates on launch"),
                &mut self.cfg.behavior.auto_check_update,
            );
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.colored_label(p.muted, t!("日志保留", "Log lines"));
                ui.add(egui::DragValue::new(&mut self.cfg.behavior.log_lines).range(50..=5000).speed(50));
                ui.colored_label(p.muted, t!("行", "lines"));
            });
        });

        ui.add_space(10.0);
        // ---------- 行为 ----------
        style::card(p).show(ui, |ui| {
            style::fill_card_width(ui);
            style::card_title(ui, p, t!("行为", "Behaviour"));
            ui.add_space(12.0);
            style::toggle_row(
                ui,
                p,
                t!("点关闭按钮时收进托盘", "Keep running in the tray when closed"),
                &mut self.cfg.gui.close_to_tray,
            );
            ui.add_space(12.0);
            ui.colored_label(p.muted, t!("状态与缓存目录", "State directory"));
            ui.label(
                egui::RichText::new(self.cfg.sync.state_dir_path().display().to_string())
                    .font(egui::FontId::monospace(11.5))
                    .color(p.text),
            );
            ui.add_space(8.0);
            ui.colored_label(p.muted, t!("连接记录", "Connection history"));
            ui.label(
                egui::RichText::new(self.history.path().display().to_string())
                    .font(egui::FontId::monospace(11.5))
                    .color(p.text),
            );
        });

        ui.add_space(14.0);
        // ---------- 保存 ----------
        // 保存类按钮统一贴最右（用户要求，跟 racewong 一致）：right_to_left 布局里
        // 先 add 的排最右，所以顺序是「保存 → 放弃 → 恢复默认 → 左侧提示」。
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .add(style::primary_button(p, t!("保存配置", "Save")))
                .clicked()
            {
                self.save_config();
                // 保存成功就自动回主页面（用户要求）：save_config 成功时会把
                // snapshot 同步成当前配置，所以「相等」就是「落盘成功了」。
                // 失败就留在设置页，好让人看见报错。
                if self.cfg == self.snapshot {
                    self.tab = Tab::Sync;
                }
            }
            ui.add_space(8.0);
            if ui
                .add_enabled(
                    self.cfg != self.snapshot,
                    style::secondary_button(p, t!("放弃修改", "Discard")),
                )
                .clicked()
            {
                self.discard_edits();
                self.log(LogLevel::Info, "已放弃未保存的修改");
            }
            ui.add_space(8.0);
            if ui
                .add(style::secondary_button(p, t!("恢复默认", "Reset")))
                .clicked()
            {
                let theme = self.cfg.gui.theme;
                self.cfg = Config::default();
                self.cfg.gui.theme = theme;
                self.log(LogLevel::Warn, "已恢复默认配置（点「保存配置」才落盘）");
            }
            if self.cfg != self.snapshot {
                ui.add_space(14.0);
                ui.colored_label(p.warn, t!("有未保存的修改", "unsaved changes"));
            }
        });
    }

    // ------------------------------------------------------------------
    // 日志抽屉
    // ------------------------------------------------------------------

    fn logs_panel(&mut self, ui: &mut egui::Ui, p: &Palette) {
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new(t!("日志", "Logs"))
                    .strong()
                    .size(14.0)
                    .color(p.text),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(style::small_button(p, t!("收起", "Hide"))).clicked() {
                    self.show_logs = false;
                }
                ui.add_space(6.0);
                if ui
                    .add_enabled(!self.running, style::small_button(p, t!("清空", "Clear")))
                    .clicked()
                {
                    self.logs.clear();
                }
            });
        });
        ui.add_space(4.0);
        egui::ScrollArea::vertical()
            .id_salt("logs")
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                if self.logs.is_empty() {
                    style::hint(ui, p, t!("暂无日志", "No log entries yet"));
                }
                let time_font = egui::TextStyle::Monospace.resolve(ui.style());
                let time_width = ui.fonts(|fonts| {
                    fonts
                        .layout_no_wrap("0000-00-00 00:00:00".into(), time_font.clone(), p.muted)
                        .size()
                        .x
                });
                for (timestamp, level, message) in &self.logs {
                    ui.horizontal_top(|ui| {
                        ui.allocate_ui_with_layout(
                            egui::vec2(time_width + 8.0, 0.0),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| {
                                ui.set_min_width(time_width + 8.0);
                                ui.label(
                                    egui::RichText::new(timestamp)
                                        .font(time_font.clone())
                                        .color(p.muted),
                                );
                            },
                        );
                        let color = p.level_color(*level).unwrap_or(p.muted);
                        ui.allocate_ui_with_layout(
                            egui::vec2(48.0, 0.0),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| {
                                ui.set_min_width(48.0);
                                style::level_badge(ui, p, Palette::level_tag(*level), color);
                            },
                        );
                        match p.level_color(*level) {
                            Some(c) => ui.colored_label(c, message.as_str()),
                            None => ui.label(message.as_str()),
                        }
                    });
                }
            });
    }

    // ------------------------------------------------------------------
    // 关于 / 确认弹窗
    // ------------------------------------------------------------------

    fn about_window(&mut self, ctx: &egui::Context, p: &Palette) {
        let outside_clicked = style::about_shield(ctx, p);
        // 懒加载应用图标纹理（和 exe / 窗口图标同款 icon256.png）
        if self.about_icon.is_none() {
            let bytes = include_bytes!("../assets/icon256.png");
            if let Ok(icon) = eframe::icon_data::from_png_bytes(bytes) {
                let image = egui::ColorImage::from_rgba_unmultiplied(
                    [icon.width as usize, icon.height as usize],
                    &icon.rgba,
                );
                self.about_icon = Some(ctx.load_texture("about_icon", image, Default::default()));
            }
        }
        let mut open = true;
        let busy = self.update_busy;
        egui::Window::new(t!("关于", "About"))
            .id(egui::Id::new("garminwong-about"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .movable(false)
            .default_width(340.0)
            .collapsible(false)
            .resizable(false)
            .frame(style::window(p))
            .open(&mut open)
            .show(ctx, |ui| {
                ui.add_space(12.0);
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
                ui.vertical_centered(|ui| {
                    if let Some(tex) = &self.about_icon {
                        ui.add(egui::Image::new((tex.id(), egui::vec2(52.0, 52.0))));
                    } else {
                        ui.add(egui::Label::new(
                            egui::RichText::new("GarminWong").strong().size(20.0),
                        ));
                    }
                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new("GarminWong")
                            .strong()
                            .size(18.0)
                            .color(p.text),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(format!("版本 {}", env!("CARGO_PKG_VERSION")))
                            .size(12.5)
                            .color(p.muted),
                    );
                    ui.add_space(10.0);
                    // 按钮组水平居中：secondary/primary 按钮最小宽 96，
                    // 按实际文字宽度算整行宽度再补左间距（egui 的 horizontal 默认铺满整行，
                    // 用 vertical_centered 或 centered_and_justified 都会把窗口撑高 / 撑宽）。
                    let mut buttons: Vec<(&str, bool)> =
                        vec![(t!("检查并更新", "Check for updates"), false)];
                    if self.update_url.is_some() {
                        buttons.push((t!("打开下载页", "Download"), true));
                    }
                    let gap = 8.0;
                    let widths: Vec<f32> = buttons
                        .iter()
                        .map(|(label, _)| 96.0_f32.max(style::text_width(ui, label, 14.0) + 8.0))
                        .collect();
                    let total: f32 =
                        widths.iter().sum::<f32>() + gap * (widths.len() - 1) as f32;
                    let pad = ((ui.available_width() - total) / 2.0).max(0.0);
                    ui.horizontal(|ui| {
                        ui.add_space(pad);
                        ui.spacing_mut().item_spacing.x = gap;
                        for ((label, primary), w) in buttons.iter().zip(widths.iter()) {
                            let button = if *primary {
                                style::primary_button(p, label)
                            } else {
                                style::secondary_button(p, label)
                            }
                            .min_size(egui::vec2(*w, 32.0));
                            let resp = if *primary {
                                ui.add(button)
                            } else {
                                ui.add_enabled(!busy, button)
                            };
                            if resp.clicked() {
                                if *primary {
                                    self.open_release_page(ctx);
                                } else {
                                    self.check_update();
                                }
                            }
                        }
                    });
                    if busy {
                        ui.add_space(6.0);
                        ui.spinner();
                    }
                    if let Some((text, level)) = &self.update_result {
                        ui.add_space(6.0);
                        let color = match level {
                            LogLevel::Success => p.success,
                            LogLevel::Warn => p.warn,
                            LogLevel::Error => p.error,
                            LogLevel::Info => p.accent,
                        };
                        ui.colored_label(color, text);
                    }
                });
                ui.add_space(8.0);
                about_row(ui, p, t!("项目", "Project"), "github.com/redgreat/garminwong");
                about_row(ui, p, t!("设备协议", "Protocol"), "Garmin ML/MLR + GFDI over BLE");
                about_row(ui, p, t!("作者", "Author"), "wangcw");
                ui.add_space(6.0);
            });
        if !open
            || (!self.update_busy
                && (outside_clicked.clicked() || ctx.input(|i| i.key_pressed(egui::Key::Escape))))
        {
            self.about_open = false;
        }
    }

    /// 选中非佳明设备时点「开始同步」：先讲清楚为什么一定读不到。
    fn non_garmin_window(&mut self, ctx: &egui::Context, p: &Palette) {
        let mut keep_open = true;
        style::modal_shield(ctx, p);
        let center = ctx.screen_rect().center();
        let name = self
            .selected_device()
            .map(|d| d.name.clone())
            .unwrap_or_default();
        egui::Window::new(t!("这台不是佳明设备", "Not a Garmin device"))
            .collapsible(false)
            .resizable(false)
            .default_pos(egui::pos2(center.x - 190.0, center.y - 100.0))
            .order(egui::Order::Foreground)
            .frame(style::window(p))
            .show(ctx, |ui| {
                ui.set_width(380.0);
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
                ui.label(format!("「{name}」没有被识别为佳明设备。"));
                ui.add_space(8.0);
                ui.colored_label(
                    p.warn,
                    t!(
                        "佳明的 FIT 文件只能通过它自己的私有蓝牙协议（6a4e2810..2814）读出来。\
                         非佳明设备没有这套协议，同步一定会失败，不会读到任何数据。",
                        "Garmin FIT files can only be read through its private BLE protocol \
                         (6a4e2810..2814). Other devices don't have it, so the sync will fail \
                         and read nothing."
                    ),
                );
                ui.add_space(6.0);
                ui.colored_label(
                    p.muted,
                    t!(
                        "如果这台确实是佳明（只是名字广播得怪），可以仍然试试。",
                        "If this really is a Garmin with an odd broadcast name, you can still try."
                    ),
                );
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(style::secondary_button(p, t!("仍然试试", "Try anyway")))
                        .clicked()
                    {
                        self.confirm_non_garmin = false;
                        keep_open = false;
                        self.run_sync();
                    }
                    if ui
                        .add(style::primary_button(p, t!("算了", "Cancel")))
                        .clicked()
                    {
                        self.confirm_non_garmin = false;
                        keep_open = false;
                    }
                });
            });
        if !keep_open || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.confirm_non_garmin = false;
        }
    }

    fn confirm_close_window(&mut self, ctx: &egui::Context, p: &Palette) {
        let mut keep_open = true;
        style::modal_shield(ctx, p);
        let center = ctx.screen_rect().center();
        egui::Window::new(t!("未保存的更改", "Unsaved changes"))
            .collapsible(false)
            .resizable(false)
            .default_pos(egui::pos2(center.x - 170.0, center.y - 90.0))
            .order(egui::Order::Foreground)
            .frame(style::window(p))
            .show(ctx, |ui| {
                ui.set_width(340.0);
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
                ui.label(t!(
                    "设置页有未保存的修改，要先保存吗？",
                    "You have unsaved changes in settings. Save them?"
                ));
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(style::primary_button(p, t!("保存并返回", "Save and close")))
                        .clicked()
                    {
                        self.save_config();
                        self.confirm_close = false;
                        self.tab = Tab::Sync;
                        keep_open = false;
                    }
                    if ui
                        .add(style::secondary_button(p, t!("不保存返回", "Discard")))
                        .clicked()
                    {
                        self.discard_edits();
                        self.confirm_close = false;
                        self.tab = Tab::Sync;
                        keep_open = false;
                    }
                    if ui
                        .add(style::secondary_button(p, t!("取消", "Cancel")))
                        .clicked()
                    {
                        self.confirm_close = false;
                        keep_open = false;
                    }
                });
            });
        if !keep_open || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.confirm_close = false;
        }
    }
}

/// 一行设备：佳明徽标 + 名字 + 标识 + RSSI；选中时强调色描边 + 左侧竖条。
fn device_row(
    ui: &mut egui::Ui,
    p: &Palette,
    d: &ScannedDevice,
    selected: bool,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), 42.0),
        egui::Sense::click(),
    );
    let radius = egui::CornerRadius::same(8);
    let fill = if selected {
        style::tint(p.accent, if p.is_dark() { 34 } else { 20 })
    } else if resp.hovered() {
        p.hover
    } else {
        p.card
    };
    ui.painter().rect_filled(rect, radius, fill);
    ui.painter().rect_stroke(
        rect,
        radius,
        egui::Stroke::new(
            if selected { 1.4 } else { 1.0 },
            if selected { p.accent } else { p.card_stroke },
        ),
        egui::StrokeKind::Inside,
    );
    if selected {
        ui.painter().rect_filled(
            egui::Rect::from_min_size(
                egui::pos2(rect.min.x + 8.0, rect.center().y - 11.0),
                egui::vec2(3.0, 22.0),
            ),
            egui::CornerRadius::same(2),
            p.accent,
        );
    }

    let painter = ui.painter();
    let font = egui::FontId::proportional(13.5);
    let small = egui::FontId::proportional(11.5);
    let mut x = rect.min.x + 22.0;

    // 佳明徽标
    if d.is_garmin {
        let label = t!("佳明", "Garmin");
        let w = style::text_width(ui, label, 10.5) + 12.0;
        let badge = egui::Rect::from_min_size(
            egui::pos2(x, rect.center().y - 8.0),
            egui::vec2(w, 16.0),
        );
        painter.rect_filled(badge, egui::CornerRadius::same(4), style::tint(p.accent, if p.is_dark() { 45 } else { 28 }));
        painter.text(
            badge.center(),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(10.5),
            p.accent,
        );
        x += w + 10.0;
    }

    // 第一行：设备名（加粗）；第二行：广播内容摘要（小号灰字，超长截断）
    let name = if d.name.is_empty() { "(未广播名称)" } else { &d.name };
    painter.text(
        egui::pos2(x, rect.center().y - 7.0),
        egui::Align2::LEFT_CENTER,
        ellipsize(ui, name, (rect.max.x - x - 190.0).max(60.0), &font),
        font.clone(),
        p.text,
    );
    // 广播内容比 UUID 有用：排查「佳明扫不到」时，看这里就知道设备发的是什么
    let second = if d.detail.is_empty() { &d.id } else { &d.detail };
    painter.text(
        egui::pos2(x, rect.center().y + 8.0),
        egui::Align2::LEFT_CENTER,
        ellipsize(ui, second, (rect.max.x - x - 190.0).max(40.0), &small),
        small.clone(),
        p.muted,
    );

    // 右侧 RSSI
    let rssi_text = d
        .rssi
        .map(|r| format!("{r} dBm"))
        .unwrap_or_else(|| "-".to_string());
    let rssi_color = match d.rssi {
        Some(r) if r >= -60 => p.success,
        Some(r) if r >= -75 => p.warn,
        Some(_) => p.error,
        None => p.muted,
    };
    painter.text(
        egui::pos2(rect.max.x - 14.0, rect.center().y - 6.0),
        egui::Align2::RIGHT_CENTER,
        rssi_text,
        small,
        rssi_color,
    );
    painter.text(
        egui::pos2(rect.max.x - 14.0, rect.center().y + 8.0),
        egui::Align2::RIGHT_CENTER,
        if d.is_garmin {
            t!("佳明设备", "Garmin")
        } else {
            t!("非佳明 · 读不到", "not Garmin")
        },
        egui::FontId::proportional(10.5),
        if d.is_garmin { p.muted } else { p.warn },
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// 单行标签：小号标签在上、输入框撑满宽度。
fn field(
    ui: &mut egui::Ui,
    p: &Palette,
    label: &str,
    value: &mut String,
    hint: &str,
    password: bool,
) {
    ui.colored_label(p.muted, label);
    ui.add_space(3.0);
    let mut edit = egui::TextEdit::singleline(value)
        .hint_text(hint)
        .desired_width(f32::INFINITY);
    if password {
        edit = edit.password(true);
    }
    ui.add(edit);
    ui.add_space(9.0);
}

/// 关于弹窗里的“标签: 值”信息行。
fn about_row(ui: &mut egui::Ui, p: &Palette, key: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.add_space(20.0);
        ui.colored_label(p.muted, format!("{key}:"));
        ui.add_space(8.0);
        ui.label(egui::RichText::new(value).color(p.text));
    });
}

/// 把一条日志追加到磁盘上的 `app.log`（内容跟日志抽屉一致）。
///
/// 抽屉只留最近几百行、关掉就没了；排查「附近明明有佳明却扫不到」这类问题时，
/// 需要完整日志才能看出扫描阶段到底枚举到了哪些设备。
fn append_log_file(at: &chrono::DateTime<chrono::Local>, level: LogLevel, msg: &str) {
    use std::io::Write as _;
    let path = crate::config::project_dir().join("app.log");
    // 长到 4MB 就整份重来：日志是拿来排查的，不是审计记录，够用就行
    if let Ok(meta) = std::fs::metadata(&path) {
        if meta.len() > 4 * 1024 * 1024 {
            let _ = std::fs::write(&path, b"");
        }
    }
    let tag = match level {
        LogLevel::Info => "INFO ",
        LogLevel::Success => " OK  ",
        LogLevel::Warn => "WARN ",
        LogLevel::Error => "ERROR",
    };
    // 错误信息里常带换行，压成一行，一行一条才好 grep
    let flat = msg.replace('\n', " ⏎ ");
    let line = format!("{} {tag} {flat}\n", at.format("%Y-%m-%d %H:%M:%S"));
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = f.write_all(line.as_bytes());
    }
}

/// 一条连接记录（两行：设备信息 / 结果说明）。
///
/// 单行横排是治不好的：设备名 + 错误原因挤在一行，不管怎么限宽都会撞在一起
/// （用户截图里两段文字叠着，原话「文字重叠，不行咱就换行啊」）。
/// 所以直接换行：第一行状态图标 + 时间 + 设备名，第二行缩进到图标右边，
/// 按剩余宽度自动折行显示结果或失败原因——想多长都行，不用再截断。
fn history_row(ui: &mut egui::Ui, p: &Palette, r: &ConnectionRecord) {
    let mono = egui::FontId::monospace(11.5);
    let body = egui::FontId::proportional(12.0);
    let small = egui::FontId::proportional(11.5);
    let time = r.time_label();
    let color = if r.ok { p.success } else { p.error };

    // 第一行只放三样短东西，名字顶多补个省略号，不可能再跟别人打架
    let time_w = style::text_width(ui, &time, mono.size) + 10.0;
    let name_max = (ui.available_width() - 20.0 - time_w).max(60.0);

    ui.vertical(|ui| {
        ui.horizontal(|ui| {
            style::status_icon(ui, color, r.ok);
            ui.label(egui::RichText::new(&time).font(mono).color(p.muted));
            ui.label(
                egui::RichText::new(ellipsize(ui, &r.name, name_max, &body))
                    .strong()
                    .color(p.text),
            );
        });
        // 第二行：缩进对齐到设备名，按宽度自动换行
        ui.horizontal(|ui| {
            ui.add_space(20.0);
            let w = (ui.available_width() - 4.0).max(80.0);
            ui.allocate_ui_with_layout(
                egui::vec2(w, 0.0),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
                    let (text, tone) = if r.ok {
                        (
                            format!(
                                "{}：{} 个文件 / {} 条消息",
                                t!("同步成功", "Synced"),
                                r.files,
                                r.messages
                            ),
                            p.muted,
                        )
                    } else {
                        (format!("{}：{}", t!("失败", "Failed"), r.detail), p.error)
                    };
                    ui.label(egui::RichText::new(text).font(small).color(tone));
                },
            );
        });
        ui.add_space(5.0);
    });
}

/// 超出宽度就截断补省略号（界面里设备名 / 标识可能很长）。
fn ellipsize(ui: &egui::Ui, text: &str, max_w: f32, font: &egui::FontId) -> String {
    if style::text_width(ui, text, font.size) <= max_w {
        return text.to_string();
    }
    let mut out = String::new();
    for ch in text.chars() {
        out.push(ch);
        if style::text_width(ui, &format!("{out}…"), font.size) > max_w {
            out.pop();
            break;
        }
    }
    format!("{out}…")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(id: &str, name: &str, is_garmin: bool) -> ScannedDevice {
        ScannedDevice {
            id: id.to_string(),
            name: name.to_string(),
            rssi: Some(-50),
            is_garmin,
            detail: String::new(),
        }
    }

    /// 选中非佳明设备 → 要弹确认框；选中佳明 → 直接开跑。
    #[test]
    fn non_garmin_selected_only_blocks_known_non_garmin() {
        let devices = vec![
            dev("a", "RaceBox Mini S 2254300997", false),
            dev("b", "Garmin eTrex 3856291047", true),
        ];
        assert!(non_garmin_selected(Some("a"), &devices));
        assert!(!non_garmin_selected(Some("b"), &devices));
        // 没选中 / 选中了但扫描结果里没有（设备刚消失）→ 不拦，
        // 否则会把用户自己的手表误判成非佳明。
        assert!(!non_garmin_selected(None, &devices));
        assert!(!non_garmin_selected(Some("gone"), &devices));
        // 扫描结果为空时更不能拦。
        assert!(!non_garmin_selected(Some("a"), &[]));
    }
}

/// 阶段耗时的人类可读格式：不到一分钟用秒，超过就分:秒。
fn fmt_duration(d: Duration) -> String {
    let secs = d.as_secs_f64();
    if secs < 60.0 {
        format!("{secs:.1}s")
    } else {
        format!("{}m{:02}s", (secs / 60.0) as u64, (secs % 60.0) as u64)
    }
}
