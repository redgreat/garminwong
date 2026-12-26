//! 系统托盘图标（Windows 通知区域 / macOS 菜单栏）。
//!
//! 托盘图标必须在主线程且事件循环已运行后创建，因此由 `App::new` 调用 `Tray::new`。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::collections::VecDeque;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayCommand {
    Show,
    Quit,
}

/// 用户在托盘菜单里点了「退出」。
static QUIT_REQUESTED: AtomicBool = AtomicBool::new(false);

pub fn quit_requested() -> bool {
    QUIT_REQUESTED.load(Ordering::SeqCst)
}

pub fn set_quit_requested() {
    QUIT_REQUESTED.store(true, Ordering::SeqCst);
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
pub struct Tray {
    // 必须一直持有，drop 后托盘图标消失
    _icon: tray_icon::TrayIcon,
    queue: Arc<Mutex<VecDeque<TrayCommand>>>,
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
impl Tray {
    pub fn new(ctx: &eframe::egui::Context) -> Result<Self, String> {
        use tray_icon::menu::{Menu, MenuItem};
        use tray_icon::{TrayIconBuilder, TrayIconEvent};

        let menu = Menu::new();
        let show = MenuItem::new("显示主窗口", true, None);
        let quit = MenuItem::new("退出", true, None);
        menu.append(&show).map_err(|e| e.to_string())?;
        menu.append(&quit).map_err(|e| e.to_string())?;
        let show_id = show.id().clone();
        let quit_id = quit.id().clone();

        let queue: Arc<Mutex<VecDeque<TrayCommand>>> = Arc::new(Mutex::new(VecDeque::new()));
        let menu_queue = queue.clone();
        let menu_ctx = ctx.clone();
        tray_icon::menu::MenuEvent::set_event_handler(Some(move |event: tray_icon::menu::MenuEvent| {
            let cmd = if event.id == show_id {
                Some(TrayCommand::Show)
            } else if event.id == quit_id {
                Some(TrayCommand::Quit)
            } else {
                None
            };
            if let Some(cmd) = cmd {
                if let Ok(mut q) = menu_queue.lock() {
                    q.push_back(cmd);
                }
                if cmd == TrayCommand::Quit {
                    set_quit_requested();
                }
                menu_ctx.request_repaint();
            }
        }));

        let click_queue = queue.clone();
        let click_ctx = ctx.clone();
        TrayIconEvent::set_event_handler(Some(move |event: tray_icon::TrayIconEvent| {
            if let TrayIconEvent::Click {
                button: tray_icon::MouseButton::Left,
                button_state: tray_icon::MouseButtonState::Up,
                ..
            } = event
            {
                if let Ok(mut q) = click_queue.lock() {
                    q.push_back(TrayCommand::Show);
                }
                click_ctx.request_repaint();
            }
        }));

        let icon = build_icon()?;
        let tray_icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("GarminWong 设备同步")
            .with_icon(icon)
            .build()
            .map_err(|e| format!("创建托盘图标失败: {e}"))?;
        Ok(Self {
            _icon: tray_icon,
            queue,
        })
    }

    pub fn poll(&self) -> Option<TrayCommand> {
        self.queue.lock().ok()?.pop_front()
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub struct Tray;

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
impl Tray {
    pub fn new(_ctx: &eframe::egui::Context) -> Result<Self, String> {
        Ok(Self)
    }
    pub fn poll(&self) -> Option<TrayCommand> {
        None
    }
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
fn build_icon() -> Result<tray_icon::Icon, String> {
    let bytes = include_bytes!("../assets/icon256.png");
    let img = eframe::icon_data::from_png_bytes(bytes)
        .map_err(|e| format!("解析托盘图标失败: {e}"))?;
    let (rgba, w, h) = resize(&img.rgba, img.width, img.height, 32);
    tray_icon::Icon::from_rgba(rgba, w, h).map_err(|e| format!("托盘图标无效: {e}"))
}

/// 面积平均缩小（alpha 预乘，避免透明边缘发黑）。
#[cfg(any(target_os = "windows", target_os = "macos"))]
fn resize(rgba: &[u8], w: u32, h: u32, target: u32) -> (Vec<u8>, u32, u32) {
    let scale = (w as f32 / target as f32).max(1.0);
    let mut out = vec![0u8; (target * target * 4) as usize];
    for y in 0..target {
        for x in 0..target {
            let sx = ((x as f32 + 0.5) * scale) as u32;
            let sy = ((y as f32 + 0.5) * scale) as u32;
            let si = ((sy.min(h - 1) * w + sx.min(w - 1)) * 4) as usize;
            let di = ((y * target + x) * 4) as usize;
            out[di..di + 4].copy_from_slice(&rgba[si..si + 4]);
        }
    }
    (out, target, target)
}
