//! GarminWong 桌面客户端：直接从佳明设备抽取 FIT 文件，只通过 MQTT 发布。
//!
//! 不登录 Garmin Connect、不导入 Garmin Connect、不写消费端数据库。
//! 数据来源只有 BLE 直连（ML/MLR + GFDI），出口只有 MQTT。

// Windows 发布版不弹控制台窗口（GUI 子系统）。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autostart;
mod config;
mod fit;
mod gfdi;
mod history;
mod log;
mod model;
mod mqtt;
mod publish;
mod source;
mod spool;
mod state;
mod style;
mod sync;
mod tray;
mod ui;
mod updater;

use config::Config;
use std::path::PathBuf;
use std::time::Duration;

/// 界面文案：第一个参数是中文，第二个是英文占位。
///
/// 界面目前只有中文，但 `style.rs` 里的提示文字都写成 `t!("返回", "Back")`
/// 的形式，日后要加语言切换时不用逐条改调用点。
#[macro_export]
macro_rules! t {
    ($zh:expr, $en:expr) => {
        $zh
    };
}

fn usage() {
    eprintln!(
        "garminwong {} — 佳明设备数据抽取（BLE 直连 → MQTT，不导入 Garmin Connect）\n\
         用法:\n  \
           garminwong [--config <path>]                     启动图形界面（默认）\n  \
           garminwong [--config <path>] ble-scan [--json]   扫描附近的蓝牙设备\n  \
           garminwong [--config <path>] ble-sync [设备名或id] [--mock] [--dry-run]\n  \
           garminwong [--config <path>] check               测试 MQTT broker 连接\n  \
           garminwong [--config <path>] replay              补传上次失败的缓存消息\n  \
           garminwong [--config <path>] history             打印连接记录\n  \
           garminwong [--config <path>] init-config         写入示例配置\n",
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
        "同步完成: 发现 {} 个文件，发布 {} 个（{} 条消息），跳过 {} 个",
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
        "ble-scan" => {
            let cfg = load_config(&config_path);
            let rt = runtime();
            let secs = cfg.source.ble_scan_secs.clamp(3, 60);
            match rt.block_on(source::ble::scan(Duration::from_secs(secs))) {
                Ok(devices) => {
                    if rest.iter().any(|a| a == "--json") {
                        println!("{}", serde_json::to_string_pretty(&devices).unwrap_or_default());
                    } else {
                        println!("发现 {} 个蓝牙设备：", devices.len());
                        for d in &devices {
                            println!(
                                "{}  {}  {}  RSSI={}",
                                if d.is_garmin { "[佳明]" } else { "[其它]" },
                                if d.name.is_empty() { "(无名)" } else { &d.name },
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
            match rt.block_on(sync::test_mqtt(&cfg)) {
                Ok(info) => println!("{info}"),
                Err(e) => {
                    eprintln!("MQTT 连接失败: {e}");
                    std::process::exit(1);
                }
            }
        }
        "replay" => {
            let cfg = load_config(&config_path);
            let rt = runtime();
            match rt.block_on(sync::replay(&cfg)) {
                Ok(n) => println!("补传完成: {n} 条消息"),
                Err(e) => {
                    eprintln!("补传失败: {e}");
                    std::process::exit(1);
                }
            }
        }
        "history" => {
            let history = history::History::load();
            if let Some(last) = history.last() {
                println!("上次选中: {} ({})", last.name, last.id);
            }
            println!("连接记录 {} 条：", history.records().len());
            for r in history.records() {
                println!(
                    "  {}  {}  {}  {} 个文件 / {} 条消息{}",
                    r.time_label(),
                    if r.ok { "成功" } else { "失败" },
                    r.name,
                    r.files,
                    r.messages,
                    if r.detail.is_empty() {
                        String::new()
                    } else {
                        format!("  ({})", r.detail)
                    }
                );
            }
            println!("记录文件: {}", history.path().display());
        }
        "ble-sync" => {
            let cfg = load_config(&config_path);
            let mock = rest.iter().any(|a| a == "--mock");
            let dry_run = rest.iter().any(|a| a == "--dry-run");
            let filter = rest.iter().skip(1).find(|a| !a.starts_with("--")).map(|s| s.as_str());
            let rt = runtime();
            match rt.block_on(sync::ble_sync(&cfg, filter, mock, dry_run, None, None)) {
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
