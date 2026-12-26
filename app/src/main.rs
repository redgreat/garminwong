//! GarminWong 桌面客户端：直接从佳明设备抽取 FIT 文件，只通过 MQTT 发布。
//!
//! 不登录 Garmin Connect、不导入 Garmin Connect、不写消费端数据库。

// Windows 发布版不弹控制台窗口（GUI 子系统）。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod fit;
mod garmin_xml;
mod gfdi;
mod model;
mod mqtt;
mod publish;
mod source;
mod spool;
mod state;
mod sync;
mod tray;
mod ui;

use config::Config;
use std::path::PathBuf;
use std::time::Duration;

fn usage() {
    eprintln!(
        "garminwong {} — Garmin 设备数据抽取（仅 MQTT，不导入 Garmin Connect）\n\
         用法:\n  \
           garminwong [--config <path>]                     启动图形界面（默认）\n  \
           garminwong [--config <path>] scan [--json]        扫描缓存/U盘 FIT 文件\n  \
           garminwong [--config <path>] check                测试 MQTT broker 连接\n  \
           garminwong [--config <path>] sync [--dry-run]     同步缓存/U盘 FIT 到 MQTT\n  \
           garminwong [--config <path>] ble-scan [--json]    扫描 BLE 佳明设备\n  \
           garminwong [--config <path>] ble-sync [--mock] [--dry-run] [设备名]\n  \
           garminwong [--config <path>] gui                  启动图形界面\n  \
           garminwong [--config <path>] init-config          写入示例配置\n",
        env!("CARGO_PKG_VERSION")
    );
}

fn load_config(path: &PathBuf) -> Config {
    match Config::load(path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}

fn runtime() -> tokio::runtime::Runtime {
    match tokio::runtime::Runtime::new() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("创建 tokio runtime 失败: {e}");
            std::process::exit(1);
        }
    }
}

fn print_report(report: &sync::SyncReport, dry_run: bool) {
    println!(
        "同步完成: 设备 {} 台，发现 {} 个文件，发布 {} 个（{} 条消息），跳过 {} 个",
        report.devices,
        report.files_found,
        report.files_published,
        report.messages_published,
        report.files_skipped
    );
    if !report.errors.is_empty() {
        eprintln!("有 {} 个错误：", report.errors.len());
        for e in &report.errors {
            eprintln!("  - {e}");
        }
    }
    if dry_run {
        println!("（dry-run：未连接 MQTT，未发布）");
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut config_path: Option<PathBuf> = None;
    let mut rest: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--config" {
            if i + 1 >= args.len() {
                eprintln!("--config 需要一个路径");
                std::process::exit(2);
            }
            config_path = Some(PathBuf::from(&args[i + 1]));
            i += 2;
        } else {
            rest.push(args[i].clone());
            i += 1;
        }
    }
    let config_path = config_path.unwrap_or_else(config::default_config_path);
    let cmd = rest.first().map(|s| s.as_str()).unwrap_or("gui");

    match cmd {
        "help" | "-h" | "--help" => usage(),
        "init-config" => {
            let cfg = Config::default();
            match cfg.save_example(&config_path) {
                Ok(()) => println!("已写入示例配置: {}", config_path.display()),
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            }
        }
        "scan" => {
            let cfg = load_config(&config_path);
            let files = sync::discover_files(&cfg);
            if rest.iter().any(|a| a == "--json") {
                println!("{}", serde_json::to_string_pretty(&files).unwrap_or_default());
            } else {
                println!("发现 {} 个 FIT 文件：", files.len());
                for f in &files {
                    println!(
                        "[{}] {} {} (fw {})  {}  {}  {}  {} 字节\n    {}",
                        f.device.source,
                        f.device.model,
                        f.device.serial,
                        if f.device.firmware.is_empty() { "-" } else { &f.device.firmware },
                        f.fit_type,
                        f.data_type,
                        f.file_name,
                        f.size,
                        f.path.display()
                    );
                }
            }
        }
        "ble-scan" => {
            let rt = runtime();
            match rt.block_on(source::ble::scan(Duration::from_secs(8))) {
                Ok(devices) => {
                    if rest.iter().any(|a| a == "--json") {
                        println!("{}", serde_json::to_string_pretty(&devices).unwrap_or_default());
                    } else {
                        println!("发现 {} 个蓝牙设备：", devices.len());
                        for d in &devices {
                            println!(
                                "{}  {}  {}  RSSI={}",
                                if d.is_garmin { "[佳明]" } else { "[其它]" },
                                d.name,
                                d.id,
                                d.rssi.map(|r| r.to_string()).unwrap_or_else(|| "-".to_string())
                            );
                        }
                    }
                }
                Err(e) => {
                    eprintln!("BLE 扫描失败: {e}");
                    std::process::exit(1);
                }
            }
        }
        "check" => {
            let cfg = load_config(&config_path);
            let rt = runtime();
            match rt.block_on(mqtt::MqttSink::connect(cfg.mqtt.clone())) {
                Ok(sink) => {
                    println!(
                        "MQTT 连接成功: {}:{}",
                        cfg.mqtt.broker,
                        cfg.mqtt.port_or_default()
                    );
                    rt.block_on(sink.disconnect());
                }
                Err(e) => {
                    eprintln!("MQTT 连接失败: {e}");
                    std::process::exit(1);
                }
            }
        }
        "sync" => {
            let cfg = load_config(&config_path);
            let dry_run = rest.iter().any(|a| a == "--dry-run");
            let rt = runtime();
            match rt.block_on(sync::run(&cfg, dry_run)) {
                Ok(report) => print_report(&report, dry_run),
                Err(e) => {
                    eprintln!("同步失败: {e}");
                    std::process::exit(1);
                }
            }
        }
        "ble-sync" => {
            let cfg = load_config(&config_path);
            let mock = rest.iter().any(|a| a == "--mock");
            let dry_run = rest.iter().any(|a| a == "--dry-run");
            let filter = rest.iter().skip(1).find(|a| !a.starts_with("--")).map(|s| s.as_str());
            let rt = runtime();
            match rt.block_on(sync::ble_sync(&cfg, filter, mock, dry_run)) {
                Ok(report) => print_report(&report, dry_run),
                Err(e) => {
                    eprintln!("BLE 同步失败: {e}");
                    std::process::exit(1);
                }
            }
        }
        "gui" => {
            let cfg = load_config(&config_path);
            if let Err(e) = ui::run(cfg, config_path) {
                eprintln!("GUI 启动失败: {e}");
                std::process::exit(1);
            }
        }
        other => {
            eprintln!("未知命令: {other}");
            usage();
            std::process::exit(2);
        }
    }
}
