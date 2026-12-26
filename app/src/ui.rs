//! egui 图形界面：设备扫描、BLE 同步、缓存/U盘同步、配置编辑与日志。
//!
//! 关闭窗口默认收进托盘；托盘菜单「显示主窗口 / 退出」控制可见性与退出。

use crate::config::{Config, PUBLISH_BOTH, PUBLISH_NORMALIZED, PUBLISH_RAW};
use crate::model::FitFile;
use crate::source::ble::ScannedDevice;
use crate::tray::{self, Tray, TrayCommand};
use eframe::egui;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Devices,
    Settings,
    Logs,
}

enum UiEvent {
    Busy(bool),
    Status(String),
    Log(String),
    Devices(Vec<ScannedDevice>),
    Files(Vec<FitFile>),
    Done { ok: bool, message: String },
}

struct App {
    cfg: Config,
    config_path: PathBuf,
    tab: Tab,
    runtime: tokio::runtime::Runtime,
    tx: UnboundedSender<UiEvent>,
    rx: UnboundedReceiver<UiEvent>,
    tray: Option<Tray>,
    busy: bool,
    status: String,
    logs: Vec<String>,
    devices: Vec<ScannedDevice>,
    files: Vec<FitFile>,
    visible: bool,
    notice: Option<(bool, String)>,
}

pub fn run(cfg: Config, config_path: PathBuf) -> Result<(), String> {
    let mut native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([cfg.gui.width.max(720.0), cfg.gui.height.max(520.0)])
            .with_min_inner_size([640.0, 440.0]),
        ..Default::default()
    };
    // 图标直接内嵌进二进制：打包成 .app / 可执行文件后也能显示，
    // 不依赖运行目录里存在 assets/icon256.png。
    let icon_bytes: &[u8] = include_bytes!("../assets/icon256.png");
    if let Ok(icon) = eframe::icon_data::from_png_bytes(icon_bytes) {
        native_options.viewport = native_options.viewport.with_icon(Arc::new(icon));
    }
    eframe::run_native(
        "GarminWong 设备同步",
        native_options,
        Box::new(move |cc| {
            setup_fonts(&cc.egui_ctx);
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
        let files = crate::sync::discover_files(&cfg);
        let mut app = Self {
            cfg,
            config_path,
            tab: Tab::Devices,
            runtime,
            tx,
            rx,
            tray,
            busy: false,
            status: "就绪".to_string(),
            logs: vec!["GarminWong 已启动（仅抽取设备数据并发布到 MQTT）".to_string()],
            devices: Vec::new(),
            files,
            visible: true,
            notice: None,
        };
        app.log(format!("配置: {}", app.config_path.display()));
        app.log(format!("缓存/U盘发现 {} 个 FIT 文件", app.files.len()));
        app
    }

    fn log(&mut self, msg: impl Into<String>) {
        let line = format!(
            "[{}] {}",
            chrono::Local::now().format("%H:%M:%S"),
            msg.into()
        );
        self.logs.push(line);
        if self.logs.len() > 400 {
            self.logs.remove(0);
        }
    }

    fn spawn<F>(&mut self, fut: F)
    where
        F: std::future::Future<Output = Result<String, String>> + Send + 'static,
    {
        if self.busy {
            self.notice = Some((false, "已有任务正在运行".to_string()));
            return;
        }
        self.busy = true;
        self.notice = None;
        let tx = self.tx.clone();
        self.runtime.spawn(async move {
            let _ = tx.send(UiEvent::Busy(true));
            match fut.await {
                Ok(msg) => {
                    let _ = tx.send(UiEvent::Done { ok: true, message: msg.clone() });
                    let _ = tx.send(UiEvent::Status(msg));
                }
                Err(e) => {
                    let _ = tx.send(UiEvent::Done { ok: false, message: e.clone() });
                    let _ = tx.send(UiEvent::Status(format!("失败: {e}")));
                }
            }
        });
    }

    fn drain_events(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                UiEvent::Busy(b) => self.busy = b,
                UiEvent::Status(s) => self.status = s,
                UiEvent::Log(s) => self.log(s),
                UiEvent::Devices(d) => self.devices = d,
                UiEvent::Files(f) => self.files = f,
                UiEvent::Done { ok, message } => {
                    self.busy = false;
                    self.log(if ok {
                        format!("完成: {message}")
                    } else {
                        format!("错误: {message}")
                    });
                    self.notice = Some((ok, message));
                }
            }
        }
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
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_tray(ctx);
        self.handle_close(ctx);
        self.drain_events();
        ctx.request_repaint_after(Duration::from_millis(200));

        if !self.visible {
            return;
        }

        egui::TopBottomPanel::top("top").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading("GarminWong");
                ui.label("· 设备数据抽取 → MQTT");
                ui.separator();
                ui.selectable_value(&mut self.tab, Tab::Devices, "设备与同步");
                ui.selectable_value(&mut self.tab, Tab::Settings, "设置");
                ui.selectable_value(&mut self.tab, Tab::Logs, "日志");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if self.busy {
                        ui.spinner();
                        ui.label("运行中");
                    } else {
                        ui.label("● 就绪");
                    }
                });
            });
        });

        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(&self.status);
                if let Some((ok, msg)) = &self.notice {
                    ui.separator();
                    ui.colored_label(
                        if *ok { egui::Color32::from_rgb(80, 220, 140) } else { egui::Color32::from_rgb(255, 130, 120) },
                        msg,
                    );
                }
            });
        });

        egui::CentralPanel::default().show(ctx, |ui| match self.tab {
            Tab::Devices => self.devices_tab(ui),
            Tab::Settings => self.settings_tab(ui),
            Tab::Logs => self.logs_tab(ui),
        });
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        let _ = self.runtime.block_on(async {});
    }
}

impl App {
    fn devices_tab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            if ui.add_enabled(!self.busy, egui::Button::new("扫描 BLE 设备")).clicked() {
                let tx = self.tx.clone();
                self.spawn(async move {
                    let found = crate::source::ble::scan(Duration::from_secs(8)).await?;
                    let _ = tx.send(UiEvent::Devices(found.clone()));
                    Ok(format!("扫描到 {} 个蓝牙设备", found.len()))
                });
            }
            if ui.add_enabled(!self.busy, egui::Button::new("BLE 直连同步")).clicked() {
                let cfg = self.cfg.clone();
                self.spawn(async move { crate::sync::ble_sync(&cfg, None, false, false).await.map(|r| format!("BLE 同步完成：{} 个文件 / {} 条消息", r.files_published, r.messages_published)) });
            }
            if ui.add_enabled(!self.busy, egui::Button::new("模拟设备演示")).clicked() {
                let cfg = self.cfg.clone();
                self.spawn(async move { crate::sync::ble_sync(&cfg, None, true, false).await.map(|r| format!("模拟同步完成：{} 个文件 / {} 条消息", r.files_published, r.messages_published)) });
            }
            if ui.add_enabled(!self.busy, egui::Button::new("同步缓存/U盘")).clicked() {
                let cfg = self.cfg.clone();
                let tx = self.tx.clone();
                self.spawn(async move {
                    let r = crate::sync::run(&cfg, false).await?;
                    let _ = tx.send(UiEvent::Files(crate::sync::discover_files(&cfg)));
                    Ok(format!("缓存同步完成：{} 个文件 / {} 条消息", r.files_published, r.messages_published))
                });
            }
            if ui.add_enabled(!self.busy, egui::Button::new("测试 MQTT")).clicked() {
                let cfg = self.cfg.clone();
                self.spawn(async move {
                    let sink = crate::mqtt::MqttSink::connect(cfg.mqtt.clone()).await?;
                    let info = format!("连接成功 {}:{}", cfg.mqtt.broker, cfg.mqtt.port_or_default());
                    sink.disconnect().await;
                    Ok(info)
                });
            }
            if ui.button("刷新文件").clicked() {
                self.files = crate::sync::discover_files(&self.cfg);
                self.log(format!("刷新后发现 {} 个 FIT 文件", self.files.len()));
            }
        });

        ui.separator();
        ui.label(format!("BLE 设备（{}）", self.devices.len()));
        egui::ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
            if self.devices.is_empty() {
                ui.label("尚未扫描；点击「扫描 BLE 设备」查找附近的佳明手表。");
            }
            for d in &self.devices {
                ui.horizontal(|ui| {
                    ui.label(if d.is_garmin { "⌚" } else { "·" });
                    ui.strong(&d.name);
                    ui.label(&d.id);
                    if let Some(rssi) = d.rssi {
                        ui.label(format!("RSSI {rssi}"));
                    }
                });
            }
        });

        ui.separator();
        ui.label(format!("本地 FIT 文件（{}）", self.files.len()));
        egui::ScrollArea::vertical().show(ui, |ui| {
            egui::Grid::new("fit_files").num_columns(5).striped(true).show(ui, |ui| {
                ui.strong("来源");
                ui.strong("设备");
                ui.strong("类型");
                ui.strong("文件");
                ui.strong("大小");
                ui.end_row();
                for f in &self.files {
                    ui.label(&f.device.source);
                    ui.label(format!("{} {}", f.device.model, f.device.serial));
                    ui.label(&f.fit_type);
                    ui.label(&f.file_name);
                    ui.label(format!("{} B", f.size));
                    ui.end_row();
                }
            });
        });
    }

    fn settings_tab(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.heading("MQTT");
            ui.horizontal(|ui| {
                ui.label("Broker");
                ui.text_edit_singleline(&mut self.cfg.mqtt.broker);
                ui.label("端口");
                ui.add(egui::DragValue::new(&mut self.cfg.mqtt.port));
            });
            ui.horizontal(|ui| {
                ui.label("用户");
                ui.text_edit_singleline(&mut self.cfg.mqtt.user);
                ui.label("密码");
                ui.add(egui::TextEdit::singleline(&mut self.cfg.mqtt.password).password(true));
            });
            ui.horizontal(|ui| {
                ui.label("Client ID");
                ui.text_edit_singleline(&mut self.cfg.mqtt.client_id);
                ui.label("Topic 前缀");
                ui.text_edit_singleline(&mut self.cfg.mqtt.topic_prefix);
            });

            ui.separator();
            ui.heading("数据源");
            ui.checkbox(&mut self.cfg.source.ble, "启用 BLE 直连");
            ui.checkbox(&mut self.cfg.source.usb, "扫描 USB 挂载设备");
            ui.checkbox(&mut self.cfg.source.express_cache, "扫描 Garmin Express 缓存");
            ui.horizontal(|ui| {
                ui.label("缓存目录（留空自动）");
                ui.text_edit_singleline(&mut self.cfg.source.express_cache_dir);
            });
            ui.horizontal(|ui| {
                ui.label("BLE 设备名筛选");
                ui.text_edit_singleline(&mut self.cfg.source.ble_name);
            });
            ui.checkbox(&mut self.cfg.source.ble_archive, "BLE 同步后归档文件（发 5008）");

            ui.separator();
            ui.heading("发布");
            ui.horizontal(|ui| {
                ui.label("模式");
                for (value, label) in [
                    (PUBLISH_RAW, "原始 FIT"),
                    (PUBLISH_NORMALIZED, "归一化 JSON"),
                    (PUBLISH_BOTH, "两者都发"),
                ] {
                    if ui.selectable_label(self.cfg.sync.publish_mode() == value, label).clicked() {
                        self.cfg.sync.publish_mode = value.to_string();
                    }
                }
            });
            ui.horizontal(|ui| {
                ui.label("分片字节");
                ui.add(egui::DragValue::new(&mut self.cfg.sync.chunk_bytes).speed(64));
                ui.label("最大报文");
                ui.add(egui::DragValue::new(&mut self.cfg.sync.max_packet_bytes).speed(256));
            });
            ui.horizontal(|ui| {
                ui.label("FIT 类型（逗号分隔，空=默认）");
                let mut joined = self.cfg.sync.fit_types.join(",");
                if ui.text_edit_singleline(&mut joined).changed() {
                    self.cfg.sync.fit_types = joined
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                }
            });
            ui.checkbox(&mut self.cfg.gui.close_to_tray, "关闭窗口时收进托盘");

            ui.separator();
            ui.horizontal(|ui| {
                if ui.button("保存配置").clicked() {
                    match self.cfg.save_example(&self.config_path) {
                        Ok(()) => {
                            self.notice = Some((true, "配置已保存".to_string()));
                            self.log(format!("已保存配置 {}", self.config_path.display()));
                        }
                        Err(e) => self.notice = Some((false, format!("保存失败: {e}"))),
                    }
                }
                if ui.button("恢复默认").clicked() {
                    self.cfg = Config::default();
                    self.notice = Some((true, "已恢复默认值（尚未保存）".to_string()));
                }
            });
        });
    }

    fn logs_tab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(format!("日志（{} 条）", self.logs.len()));
            if ui.button("清空").clicked() {
                self.logs.clear();
            }
        });
        egui::ScrollArea::vertical().stick_to_bottom(true).show(ui, |ui| {
            for line in &self.logs {
                ui.monospace(line);
            }
        });
    }
}
