//! 全局主题（暗色 / 亮色）与统一视觉样式。
//!
//! 所有颜色、圆角、间距都集中在这里，界面代码只通过 [`Palette`] 取色，
//! 保证两个主题下观感一致。
//!
//! 主色用蓝色（暗色 `#3B82F6` / 亮色 `#2563EB`），中性色沿用同一套
//! 灰阶，层次靠「底色 < 卡片 < 悬停」三级拉开。`info` 是一支青色，
//! 用来表示「运行中 / 可点可看」，不会跟主按钮的蓝抢注意力。

use eframe::egui::{self, Color32, CornerRadius, Margin, Stroke};

use crate::config::Theme;
use crate::log::LogLevel;

/// 一套完整配色。
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Palette {
    pub theme: Theme,
    /// 应用背景（中央面板）。
    pub bg: Color32,
    /// 顶栏背景。
    pub header: Color32,
    /// 卡片 / 按钮背景。
    pub card: Color32,
    /// 卡片描边。
    pub card_stroke: Color32,
    /// 输入框背景。
    pub edit_bg: Color32,
    /// 进度环的底槽。
    ///
    /// 不能用 `edit_bg`：浅色下 `#F7F7F9` 压在 `#F1F1F3` 上、深色下 `#202022`
    /// 压在 `#1A1A1C` 上，几乎看不出还有一条轨道，进度弧就成了孤零零一段。
    pub track: Color32,
    /// 悬停浅底。
    pub hover: Color32,
    /// 主文字。
    pub text: Color32,
    /// 次要文字。
    pub muted: Color32,
    /// 强调色（主按钮、选中态）。
    pub accent: Color32,
    /// 强调色上的文字。
    pub accent_text: Color32,
    pub success: Color32,
    pub warn: Color32,
    pub error: Color32,
    /// 危险操作按钮底色（取消同步等）。
    ///
    /// 主色是蓝，取消就用正经的红色：状态一换，颜色明显变了，
    /// 不用读文字也知道「这一下会把当前任务打断」。
    pub danger: Color32,
    pub info: Color32,
}

/// 查询和同步结果共用的指标格，窄窗口里自动折行。
pub fn metric_tiles(ui: &mut egui::Ui, p: &Palette, cells: &[(&str, String, Color32)]) {
    let widths: Vec<_> = cells.iter().map(|(label, value, _)| {
        measure_label(ui, egui::RichText::new(*label))
            + measure_label(ui, egui::RichText::new(value).strong().size(16.0))
            + ui.spacing().item_spacing.x + 24.0
    }).collect();
    content_sized_rows(ui, &widths, |ui, index, width| {
                let (label, value, color) = &cells[index];
                egui::Frame::new()
                    .fill(p.edit_bg)
                    .stroke(Stroke::new(1.0_f32, p.card_stroke))
                    .corner_radius(8)
                    .inner_margin(Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        // 用整块内容区对齐，让标题和大字号数值共用垂直中心。
                        ui.allocate_ui_with_layout(
                            egui::vec2((width - 22.0).max(0.0), 42.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.set_min_size(egui::vec2((width - 22.0).max(0.0), 42.0));
                                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
                                ui.colored_label(p.muted, *label);
                                ui.label(
                                    egui::RichText::new(value).strong().size(16.0).color(*color),
                                ).on_hover_text(value);
                            },
                        );
                    });
    });
}

fn measure_label(ui: &egui::Ui, text: egui::RichText) -> f32 {
    egui::WidgetText::from(text)
        .into_galley(ui, Some(egui::TextWrapMode::Extend), f32::INFINITY, egui::FontSelection::Default)
        .size().x.ceil()
}

/// 优先按文字宽度排布，再均分每行剩余空间；放不下的气泡移到下一行。
fn content_sized_rows(
    ui: &mut egui::Ui,
    mut widths: &[f32],
    mut render: impl FnMut(&mut egui::Ui, usize, f32),
) {
    let gap = 8.0;
    let available = ui.available_width();
    let mut offset = 0;
    while let Some(&first) = widths.first() {
        let mut occupied = first.min(available);
        let mut count = 1;
        for &width in &widths[1..] {
            if occupied + gap + width > available {
                break;
            }
            occupied += gap + width;
            count += 1;
        }
        let extra = (available - occupied) / count as f32;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for (index, &width) in widths[..count].iter().enumerate() {
                render(ui, offset + index, width.min(available) + extra);
            }
        });
        offset += count;
        widths = &widths[count..];
    }
}

pub fn palette(theme: Theme) -> Palette {
    match theme {
        Theme::Dark => Palette {
            theme,
            bg: Color32::from_rgb(0x1a, 0x1a, 0x1c),
            header: Color32::from_rgb(0x23, 0x23, 0x25),
            card: Color32::from_rgb(0x2c, 0x2c, 0x2e),
            card_stroke: Color32::from_rgb(0x3b, 0x3b, 0x3f),
            edit_bg: Color32::from_rgb(0x20, 0x20, 0x22),
            track: Color32::from_rgb(0x3b, 0x3b, 0x3f),
            hover: Color32::from_rgb(0x38, 0x38, 0x3c),
            text: Color32::from_rgb(0xec, 0xec, 0xee),
            muted: Color32::from_rgb(0x9b, 0x9b, 0xa1),
            accent: Color32::from_rgb(0x3b, 0x82, 0xf6),
            accent_text: Color32::WHITE,
            success: Color32::from_rgb(0x3f, 0xb9, 0x50),
            warn: Color32::from_rgb(0xd2, 0x99, 0x22),
            error: Color32::from_rgb(0xf8, 0x51, 0x49),
            danger: Color32::from_rgb(0xd1, 0x3b, 0x3b),
            info: Color32::from_rgb(0x2d, 0xd4, 0xbf),
        },
        Theme::Light => Palette {
            theme,
            // 底色压到比卡片明显深一档：白卡压在白底上，1px 描边几乎看不见，
            // 整页像一张白纸、卡片边界全靠文字撑。
            bg: Color32::from_rgb(0xe8, 0xe8, 0xec),
            header: Color32::WHITE,
            card: Color32::WHITE,
            card_stroke: Color32::from_rgb(0xd2, 0xd2, 0xdb),
            edit_bg: Color32::from_rgb(0xf6, 0xf6, 0xf8),
            track: Color32::from_rgb(0xdc, 0xdc, 0xe4),
            hover: Color32::from_rgb(0xe9, 0xe9, 0xef),
            text: Color32::from_rgb(0x2c, 0x2c, 0x2c),
            muted: Color32::from_rgb(0x6e, 0x6f, 0x75),
            accent: Color32::from_rgb(0x25, 0x63, 0xeb),
            accent_text: Color32::WHITE,
            success: Color32::from_rgb(0x17, 0x80, 0x3d),
            warn: Color32::from_rgb(0xb4, 0x53, 0x09),
            error: Color32::from_rgb(0xc8, 0x1e, 0x24),
            danger: Color32::from_rgb(0xc8, 0x1e, 0x24),
            info: Color32::from_rgb(0x0f, 0x76, 0x6e),
        },
    }
}

impl Palette {
    pub fn is_dark(self) -> bool {
        matches!(self.theme, Theme::Dark)
    }

    /// 日志级别对应的颜色，Info 用默认文字色。
    pub fn level_color(self, level: LogLevel) -> Option<Color32> {
        match level {
            LogLevel::Info => None,
            LogLevel::Success => Some(self.success),
            LogLevel::Warn => Some(self.warn),
            LogLevel::Error => Some(self.error),
        }
    }

    /// 日志级别标签。
    pub fn level_tag(level: LogLevel) -> &'static str {
        match level {
            LogLevel::Info => "INFO",
            LogLevel::Success => "OK",
            LogLevel::Warn => "WARN",
            LogLevel::Error => "ERROR",
        }
    }
}

fn widget_visuals(
    bg: Color32,
    weak_bg: Color32,
    stroke: Stroke,
    text: Color32,
    corner_radius: CornerRadius,
) -> egui::style::WidgetVisuals {
    egui::style::WidgetVisuals {
        bg_fill: bg,
        weak_bg_fill: weak_bg,
        bg_stroke: stroke,
        corner_radius,
        fg_stroke: Stroke::new(1.0_f32, text),
        expansion: 0.0,
    }
}

/// 把配色和统一的圆角 / 间距写进 egui 全局样式。
pub fn apply(ctx: &egui::Context, theme: Theme) {
    let p = palette(theme);
    let mut style: egui::Style = (*ctx.style()).clone();
    let mut visuals = if p.is_dark() {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };

    visuals.panel_fill = p.bg;
    visuals.window_fill = p.card;
    visuals.extreme_bg_color = p.edit_bg;
    visuals.faint_bg_color = p.hover;
    visuals.window_corner_radius = CornerRadius::same(10);
    visuals.menu_corner_radius = CornerRadius::same(8);

    let rounding = CornerRadius::same(6);
    let stroke = Stroke::new(1.0_f32, p.card_stroke);

    visuals.widgets.noninteractive =
        widget_visuals(p.card, p.card, stroke, p.muted, rounding);
    visuals.widgets.inactive = widget_visuals(p.card, p.card, stroke, p.text, rounding);
    visuals.widgets.hovered =
        widget_visuals(p.hover, p.hover, Stroke::new(1.0_f32, p.accent), p.text, rounding);
    visuals.widgets.active =
        widget_visuals(p.accent, p.accent, Stroke::NONE, p.accent_text, rounding);

    visuals.selection.bg_fill = p.accent;
    visuals.selection.stroke = Stroke::new(1.0_f32, p.accent_text);
    visuals.hyperlink_color = p.info;

    style.visuals = visuals;
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.button_padding = egui::vec2(12.0, 5.0);
    style.spacing.menu_margin = Margin::same(6);
    style.spacing.indent = 18.0;

    ctx.set_style(style);

    // 原生标题栏 / 边框不属于 egui 画的内容，`Visuals` 改不到它：不显式告诉
    // 系统，切到浅色主题后标题栏还是黑的，跟白色内容硬生生劈成两截。
    // egui-winit 收到这条命令会调 `Window::set_theme`，Windows 上就是改 DWM 的
    // 深色模式属性。
    ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(if p.is_dark() {
        egui::SystemTheme::Dark
    } else {
        egui::SystemTheme::Light
    }));
}

/// 把卡片撑满当前可用宽度。
///
/// 不能写成 `ui.set_width(ui.available_width())`：`set_width` 走的是「下一个控件
/// 占多大地方」那套逻辑，会把 `item_spacing`（默认 8px）一起算进 `min_rect`，
/// 卡片因此比可用宽度宽 8px；更麻烦的是它还会顺手把外层 ui 的可用宽度顶宽，
/// 一页下来越靠后的卡片越往右溢出——设置页从第 5 张卡开始右边就贴到窗口边上了。
/// `expand_to_include_rect` 只改 `min_rect`，不加间距也不动 `max_rect`，没有这个副作用。
pub fn fill_card_width(ui: &mut egui::Ui) {
    let width = ui.available_width();
    if width <= 0.0 {
        return;
    }
    let min = ui.min_rect().min;
    ui.expand_to_include_rect(egui::Rect::from_min_size(
        min,
        egui::vec2(width, 0.0),
    ));
}

/// 浮动窗口（弹窗、关于）的统一外框：底色、描边、大圆角、阴影。
///
/// 默认 `Frame::window` 的圆角只有 2~6px，看着像系统对话框；这里统一放大到 14px，
/// 并和内边距一起收在一处，省得每个窗口各写一遍。
pub fn window(p: &Palette) -> egui::Frame {
    egui::Frame::window(&egui::Style::default())
        .fill(p.card)
        .stroke(Stroke::new(1.0_f32, p.card_stroke))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::same(16))
}

/// 模态遮罩：盖满整个窗口，把背景压暗并吃掉落在背景上的点击和滚轮。
///
/// egui 没有内置「模态窗口」，不加这层的话弹窗开着时照样能点后面的返回、
/// 设置、输入框——看起来像弹窗，实际还在操作背后的页面。
///
/// **必须画在 `Order::Middle`，调用方的弹窗则要显式 `Order::Foreground`。**
/// 同一层里的 Area 会按「最后被点过的」重新排序：遮罩是可交互的，用户点一下
/// 背景，egui 就把它提到同层最上面——弹窗被压在下面，整窗变灰、点不动也关不掉。
/// 分到两层之后两者永远不会互换位置。
pub fn modal_shield(ctx: &egui::Context, p: &Palette) -> egui::Response {
    backdrop(ctx, p, false)
}

pub fn about_shield(ctx: &egui::Context, p: &Palette) -> egui::Response {
    backdrop(ctx, p, true)
}

fn backdrop(ctx: &egui::Context, p: &Palette, subtle: bool) -> egui::Response {
    let screen = ctx.screen_rect();
    egui::Area::new(egui::Id::new("modal_shield"))
        .order(egui::Order::Middle)
        .interactable(true)
        .movable(false)
        .anchor(egui::Align2::LEFT_TOP, [0.0, 0.0])
        .show(ctx, |ui| {
            let (rect, response) = ui.allocate_exact_size(screen.size(), egui::Sense::click_and_drag());
            // 深色底下压得更狠一点才压得住，浅色稍微透一点不然太脏
            let alpha = match (subtle, p.is_dark()) {
                (true, true) => 85,
                (true, false) => 55,
                (false, true) => 150,
                (false, false) => 90,
            };
            ui.painter()
                .rect_filled(rect, 0.0, Color32::from_rgba_unmultiplied(0, 0, 0, alpha));
            response
        })
        .inner
}

/// 卡片容器：统一底色、描边、圆角与内边距。
///
/// 浅色主题下白卡压在白底上只靠 1px 描边区分，屏幕一暗就糊成一片，
/// 所以额外加一层几乎看不出来的投影——它不制造“浮起”的观感，只是把边界
/// 描实；深色主题本身层次够，加阴影反而脏。
pub fn card(p: &Palette) -> egui::Frame {
    let frame = egui::Frame::group(&egui::Style::default())
        .fill(p.card)
        .stroke(Stroke::new(1.0_f32, p.card_stroke))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(14, 12));
    if p.is_dark() {
        frame
    } else {
        frame.shadow(egui::epaint::Shadow {
            offset: [0, 1],
            blur: 4,
            spread: 0,
            color: Color32::from_rgba_unmultiplied(0x20, 0x20, 0x30, 26),
        })
    }
}

/// 主按钮（强调色填充）。
pub fn primary_button(p: &Palette, label: &str) -> egui::Button<'static> {
    egui::Button::new(
        egui::RichText::new(label.to_owned())
            .color(p.accent_text)
            .strong(),
    )
    .fill(p.accent)
    .corner_radius(CornerRadius::same(6))
    .min_size(egui::vec2(96.0, 32.0))
}

/// 次按钮（卡片底色 + 描边，悬停有反馈）。
pub fn secondary_button(p: &Palette, label: &str) -> egui::Button<'static> {
    egui::Button::new(egui::RichText::new(label.to_owned()).color(p.text))
        .corner_radius(CornerRadius::same(6))
        .min_size(egui::vec2(96.0, 32.0))
}

/// 顶栏标签页按钮：选中为强调色胶囊，未选中透明、悬停有浅底。
/// 分段按钮：选中为强调色胶囊，未选中透明、悬停有浅底；可指定尺寸（状态栏等小空间用）。
pub fn tab_button_sized(
    ui: &mut egui::Ui,
    p: &Palette,
    selected: bool,
    label: &str,
    size: egui::Vec2,
) -> egui::Response {
    let (rect, resp) = ui.allocate_at_least(size, egui::Sense::click());
    let bg = if selected {
        p.accent
    } else if resp.hovered() {
        p.hover
    } else {
        Color32::TRANSPARENT
    };
    ui.painter()
        .rect_filled(rect, CornerRadius::same(6), bg);
    let color = if selected { p.accent_text } else { p.muted };
    let text = egui::WidgetText::from(
        egui::RichText::new(label.to_owned())
            .color(color)
            .strong(),
    );
    let galley = text.into_galley(ui, None, f32::INFINITY, egui::FontSelection::Default);
    let pos = egui::Align2::CENTER_CENTER
        .align_size_within_rect(galley.size(), rect)
        .min;
    ui.painter().galley(pos, galley, color);
    resp
}

/// 齿轮按钮（设置入口，无文字）。
///
/// 照 racewong 画的：8 个齿 + 外圈 + 中心轴。用画的不用字形，
/// 是因为 emoji 齿轮在不同系统字体下大小和颜色都不一样（深色主题里会变彩色）。
pub fn gear_button(ui: &mut egui::Ui, p: &Palette) -> egui::Response {
    let (rect, resp) = ui.allocate_at_least(egui::vec2(32.0, 32.0), egui::Sense::click());
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(6), p.hover);
    }
    let c = rect.center();
    let color = if resp.hovered() { p.text } else { p.muted };
    for i in 0..8 {
        let a = i as f32 * std::f32::consts::PI / 4.0;
        let tooth = egui::pos2(c.x + a.cos() * 7.4, c.y + a.sin() * 7.4);
        ui.painter().circle_filled(tooth, 1.9, color);
    }
    ui.painter()
        .circle_stroke(c, 6.2, Stroke::new(2.2_f32, color));
    ui.painter().circle_filled(c, 2.0, color);
    resp
}

/// 信息按钮（关于入口，无文字）：圆圈里一个「i」。
pub fn info_button(ui: &mut egui::Ui, p: &Palette) -> egui::Response {
    let (rect, resp) = ui.allocate_at_least(egui::vec2(32.0, 32.0), egui::Sense::click());
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(6), p.hover);
    }
    let c = rect.center();
    let color = if resp.hovered() { p.text } else { p.muted };
    ui.painter()
        .circle_stroke(c, 9.0, Stroke::new(1.6_f32, color));
    ui.painter()
        .circle_filled(egui::pos2(c.x, c.y - 4.6), 1.3, color);
    ui.painter().line_segment(
        [egui::pos2(c.x, c.y - 1.6), egui::pos2(c.x, c.y + 4.6)],
        Stroke::new(1.8_f32, color),
    );
    resp
}

/// 返回按钮：左箭头 + 「返回」（设置页左上角）。
pub fn back_button(ui: &mut egui::Ui, p: &Palette) -> egui::Response {
    let font = egui::FontId::proportional(13.5);
    let galley = ui.fonts(|f| {
        f.layout_no_wrap(crate::t!("返回", "Back").to_owned(), font.clone(), p.muted)
    });
    let (rect, resp) = ui.allocate_at_least(
        egui::vec2(galley.size().x + 44.0, 30.0),
        egui::Sense::click(),
    );
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(6), p.hover);
    }
    let color = if resp.hovered() { p.text } else { p.muted };
    // 左箭头
    let tip = egui::pos2(rect.min.x + 15.0, rect.center().y);
    ui.painter().line_segment(
        [
            egui::pos2(tip.x + 5.0, tip.y - 5.0),
            egui::pos2(tip.x, tip.y),
        ],
        Stroke::new(1.8_f32, color),
    );
    ui.painter().line_segment(
        [
            egui::pos2(tip.x, tip.y),
            egui::pos2(tip.x + 5.0, tip.y + 5.0),
        ],
        Stroke::new(1.8_f32, color),
    );
    let galley = ui.fonts(|f| f.layout_no_wrap(crate::t!("返回", "Back").to_owned(), font, color));
    ui.painter().galley(
        egui::pos2(rect.min.x + 26.0, rect.center().y - galley.size().y / 2.0),
        galley,
        color,
    );
    resp
}

/// 按钮文字的左右内边距之和（一边 18px）。
///
/// [`row_button_width`] 和 [`outline_button_impl`] 共用这个数：算宽度时按
/// “文字 + 36”，画的时候再把文字宽度限制在“按钮宽 - 24”，两边口径一致，
/// 中文下就不会出现“算出来 92px、画出来却截了两个字”的错位。
const BUTTON_PAD_X: f32 = 36.0;

/// 描边按钮：透明底 + 细边框，悬停有浅底；`enabled=false` 时置灰不可点。
///
/// `size.x` 是**精确**宽度，不是最小宽度：文字放不下就截断加省略号，
/// 绝不把按钮顶宽。原来这里是 `max(min_size.x, 文字宽 + 36)`，遇到德/俄/葡
/// 这种译文比中文长一截的语言，三个按钮会被各自的文字撑成三种宽度、
/// 整行顶出卡片右边——主页那排「查询状态 / 清除内存 / 本地文件」就是这么歪的。
pub fn outline_button(
    ui: &mut egui::Ui,
    p: &Palette,
    label: &str,
    text_color: Color32,
    size: egui::Vec2,
    enabled: bool,
) -> egui::Response {
    outline_button_impl(ui, p, label, text_color, size, enabled, false)
}


fn outline_button_impl(
    ui: &mut egui::Ui,
    p: &Palette,
    label: &str,
    text_color: Color32,
    size: egui::Vec2,
    enabled: bool,
    selected: bool,
) -> egui::Response {
    let text_color = if enabled || selected {
        text_color
    } else {
        p.muted
    };
    // 文字比按钮宽就截断（`Truncate` 会补一个省略号），不让它顶出边框
    let galley = elide_line(
        ui,
        label,
        egui::FontId::proportional(14.0),
        text_color,
        (size.x - (BUTTON_PAD_X - 12.0)).max(16.0),
    );
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, resp) = ui.allocate_at_least(size, sense);
    let bg = if selected {
        p.accent
    } else if resp.hovered() && enabled {
        p.hover
    } else {
        Color32::TRANSPARENT
    };
    let border = if selected { p.accent } else { p.card_stroke };
    ui.painter().rect_filled(rect, CornerRadius::same(6), bg);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(6),
        Stroke::new(1.0_f32, border),
        egui::epaint::StrokeKind::Inside,
    );
    let pos = rect.center() - galley.size() / 2.0;
    ui.painter().galley(pos, galley, text_color);
    resp
}

/// 一行里几个等宽按钮该用多宽。
///
/// 三条约束一起生效：
///
/// * **等宽**：一排按钮长短不齐比多留点白更难看，等宽才像一组控件；
/// * **跟窗口走**：宽度在 `[min_w, max_w]` 之间随可用宽度伸缩，写死 150 的话
///   宽窗口里三个键缩在中间一小坨、两边空一大片；
/// * **装得下最长译文**：俄/葡/西的译文比中文长一截，按最长的那条算，
///   再配合 [`outline_button`] 的截断兜底，任何语言都不会顶出卡片。
///
/// `max_w` 封顶还有个好处：这排按钮的宽度基本不随语言变，切换语言时整行
/// 不会左右跳一下。
pub fn row_button_width(
    ui: &egui::Ui,
    labels: &[&str],
    gap: f32,
    min_w: f32,
    max_w: f32,
) -> f32 {
    let widest = labels
        .iter()
        .fold(0.0_f32, |acc, label| acc.max(text_width(ui, label, 14.0)));
    let n = labels.len().max(1) as f32;
    // 先把整行按 `max_w` 铺开（中文四个字也给到 200，不然三个键缩在中间一小坨），
    // 译文比 `max_w` 还宽就按译文来，再被可用宽度压窄，最后不低于 `min_w`。
    let room = (ui.available_width() - gap * (n - 1.0)) / n;
    max_w
        .max(widest + BUTTON_PAD_X)
        .min(room)
        .max(min_w)
}

/// 一段文字按指定字号排出来有多宽（不换行）。
///
/// 用来在排布之前算宽度：译文长度随语言变，凡是“给后面的控件留位置”的
/// 硬编码常数（比如本地文件卡里那个 `- 230.0`）都该换成现算。
pub fn text_width(ui: &egui::Ui, text: &str, size: f32) -> f32 {
    ui.fonts(|f| {
        f.layout_no_wrap(
            text.to_owned(),
            egui::FontId::proportional(size),
            Color32::WHITE,
        )
        .size()
        .x
    })
}

/// 单行文字，超过 `max_w` 就截断并补省略号。
fn elide_line(
    ui: &egui::Ui,
    text: &str,
    font: egui::FontId,
    color: Color32,
    max_w: f32,
) -> std::sync::Arc<egui::Galley> {
    egui::WidgetText::from(egui::RichText::new(text.to_owned()).font(font).color(color))
        .into_galley(
            ui,
            Some(egui::TextWrapMode::Truncate),
            max_w,
            egui::FontSelection::Default,
        )
}

/// 小号圆角按钮（日志抽屉的收起/清空）。
pub fn small_button(p: &Palette, label: &str) -> egui::Button<'static> {
    egui::Button::new(egui::RichText::new(label.to_owned()).color(p.muted))
        .corner_radius(CornerRadius::same(6))
        .min_size(egui::vec2(56.0, 24.0))
}

/// 卡片标题：小号加粗文字。
pub fn card_title(ui: &mut egui::Ui, p: &Palette, title: &str) {
    ui.label(
        egui::RichText::new(title.to_owned())
            .strong()
            .size(15.0)
            .color(p.text),
    );
}

/// 次要说明文字。
pub fn hint(ui: &mut egui::Ui, p: &Palette, text: &str) {
    ui.label(egui::RichText::new(text.to_owned()).color(p.muted));
}

/// 卡片标题 + 右上角说明图标。
///
/// 说明文字以前是直接铺在卡片里的（见 [`hint`]），一屏要滚很久才看完内容区域；
/// 现在统一收进这个按钮：点一下才出，同一张卡的说明可以有好几条而不会互相挤。
pub fn card_title_with_help(
    ui: &mut egui::Ui,
    p: &Palette,
    title: &str,
    id_source: impl std::hash::Hash,
    help: &str,
) {
    ui.horizontal(|ui| {
        card_title(ui, p, title);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            help_icon(ui, p, id_source, help);
        });
    });
}

/// 说明图标：一个小小的「?」，点一下才把说明弹出来（点击别处收起）。
///
/// 不用 [`egui::Response::on_hover_text`]：悬停提示在正要伸手点输入框时容易自己冒出来，
/// 挡住下面的控件；点开再看的节奏更可控，同一行放好几个也不会互相干扰。
pub fn help_icon(
    ui: &mut egui::Ui,
    p: &Palette,
    id_source: impl std::hash::Hash,
    text: &str,
) -> egui::Response {
    let popup_id = ui.make_persistent_id(&id_source);
    let (rect, resp) = ui.allocate_at_least(egui::vec2(16.0, 16.0), egui::Sense::click());
    let active = resp.hovered() || ui.memory(|m| m.is_popup_open(popup_id));
    let color = if active { p.accent } else { p.muted };
    let c = rect.center();
    ui.painter()
        .circle_stroke(c, 7.0, Stroke::new(1.0_f32, color));
    let galley = ui.fonts(|f| {
        f.layout_no_wrap("?".to_owned(), egui::FontId::proportional(10.5), color)
    });
    ui.painter().galley(
        egui::pos2(c.x - galley.size().x / 2.0, c.y - galley.size().y / 2.0),
        galley,
        color,
    );

    let popup_id = ui.make_persistent_id(&id_source);
    if resp.clicked() {
        ui.memory_mut(|m| m.toggle_popup(popup_id));
    }
    egui::popup::popup_below_widget(
        ui,
        popup_id,
        &resp,
        egui::popup::PopupCloseBehavior::CloseOnClickOutside,
        |ui| {
            ui.set_max_width(300.0);
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
            ui.add_space(2.0);
            ui.colored_label(p.text, text.to_owned());
            ui.add_space(2.0);
        },
    );
    resp
}

/// 选项卡片：标题 + 一行说明，选中时强调色描边 + 左侧竖条。
///
/// 取代原来的圆点单选（[`radio_button`]）：两个圆点加一行字的排法在深色卡片里
/// 既不显眼也不好读，换成整块可点的卡片，选项的含义（副标题）能一起说出来。
pub fn choice_card(
    ui: &mut egui::Ui,
    p: &Palette,
    selected: bool,
    title: &str,
    subtitle: &str,
    size: egui::Vec2,
) -> egui::Response {
    let (rect, resp) = ui.allocate_at_least(size, egui::Sense::click());
    let radius = CornerRadius::same(9);
    let fill = if selected {
        tint(p.accent, if p.is_dark() { 30 } else { 20 })
    } else if resp.hovered() {
        p.hover
    } else {
        p.card
    };
    ui.painter().rect_filled(rect, radius, fill);
    ui.painter().rect_stroke(
        rect,
        radius,
        Stroke::new(
            if selected { 1.6_f32 } else { 1.0_f32 },
            if selected { p.accent } else { p.card_stroke },
        ),
        egui::epaint::StrokeKind::Inside,
    );
    // 选中标记：左侧一条强调色竖条，比圆点更容易一眼扫到
    if selected {
        ui.painter().rect_filled(
            egui::Rect::from_min_size(
                egui::pos2(rect.min.x + 8.0, rect.center().y - 9.0),
                egui::vec2(3.0, 18.0),
            ),
            CornerRadius::same(2),
            p.accent,
        );
    }
    let left = rect.min.x + 22.0;
    let max_text = (rect.width() - 34.0).max(30.0);
    let title_galley = ui.fonts(|f| {
        f.layout_no_wrap(
            title.to_owned(),
            egui::FontId::proportional(13.5),
            if selected { p.text } else { p.text },
        )
    });
    let sub_job = egui::text::LayoutJob::simple(
        subtitle.to_owned(),
        egui::FontId::proportional(11.5),
        p.muted,
        max_text,
    );
    let sub_galley = ui.fonts(|f| f.layout_job(sub_job));
    let top = rect.center().y - (title_galley.size().y + 3.0 + sub_galley.size().y) / 2.0;
    ui.painter()
        .galley(egui::pos2(left, top), title_galley.clone(), p.text);
    ui.painter().galley(
        egui::pos2(left, top + title_galley.size().y + 3.0),
        sub_galley,
        p.muted,
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// 给颜色加透明度，用来做浅色底/描边。
pub fn tint(color: Color32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha)
}

/// 状态小图标：对勾 / 叉，直接用线段画。
///
/// 不用 "✓" "✗" 这类字符：默认字体里缺字时会被渲染成空心方框（看起来像个空复选框）。
pub fn status_icon(ui: &mut egui::Ui, color: Color32, ok: bool) {
    let (rect, _) = ui.allocate_at_least(egui::vec2(14.0, 14.0), egui::Sense::hover());
    let c = rect.center();
    let stroke = Stroke::new(1.8_f32, color);
    if ok {
        ui.painter().line_segment(
            [
                egui::pos2(c.x - 4.2, c.y + 0.4),
                egui::pos2(c.x - 1.4, c.y + 3.4),
            ],
            stroke,
        );
        ui.painter().line_segment(
            [
                egui::pos2(c.x - 1.4, c.y + 3.4),
                egui::pos2(c.x + 4.4, c.y - 3.4),
            ],
            stroke,
        );
    } else {
        ui.painter().line_segment(
            [
                egui::pos2(c.x - 3.6, c.y - 3.6),
                egui::pos2(c.x + 3.6, c.y + 3.6),
            ],
            stroke,
        );
        ui.painter().line_segment(
            [
                egui::pos2(c.x + 3.6, c.y - 3.6),
                egui::pos2(c.x - 3.6, c.y + 3.6),
            ],
            stroke,
        );
    }
}

/// 状态横幅：同色系浅底 + 描边 + 彩色加粗文字，用于测试结果等提示。
pub fn status_banner(ui: &mut egui::Ui, p: &Palette, color: Color32, text: &str) {
    let alpha = if p.is_dark() { 40 } else { 24 };
    egui::Frame::NONE
        .fill(tint(color, alpha))
        .stroke(Stroke::new(1.0_f32, tint(color, 100)))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            // 测试失败的提示常常比容器宽（弹窗只有 340px），不强制换行就会顶出边框
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
            ui.colored_label(
                color,
                egui::RichText::new(text.to_owned()).strong(),
            );
        });
}

/// 单行状态标签：和按钮排在同一行的轻量版横幅。
///
/// 和 [`status_banner`] 的区别是**不换行**：换行会把整行撑高、按钮跟着往下掉。
/// 超宽就截断（`max_w` 由调用方按剩余宽度给），鼠标悬停能看全文。
pub fn status_pill(ui: &mut egui::Ui, p: &Palette, color: Color32, text: &str, max_w: f32) {
    status_pill_frame(p, color).show(ui, |ui| {
        ui.set_max_width((max_w - 20.0).max(40.0));
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
        ui.colored_label(color, egui::RichText::new(text).strong()).on_hover_text(text);
    });
}

fn status_pill_frame(p: &Palette, color: Color32) -> egui::Frame {
    let alpha = if p.is_dark() { 40 } else { 24 };
    egui::Frame::NONE
        .fill(tint(color, alpha))
        .stroke(Stroke::new(1.0_f32, tint(color, 100)))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(10, 5))
}


/// 日志级别徽标：小圆角浅底块 + 彩色文字。
pub fn level_badge(ui: &mut egui::Ui, p: &Palette, tag: &str, color: Color32) {
    let galley = ui.fonts(|f| {
        f.layout_no_wrap(
            tag.to_owned(),
            egui::FontId::proportional(10.5),
            color,
        )
    });
    let size = galley.size() + egui::vec2(10.0, 4.0);
    let (rect, _) = ui.allocate_at_least(size, egui::Sense::hover());
    let alpha = if p.is_dark() { 45 } else { 28 };
    ui.painter()
        .rect_filled(rect, CornerRadius::same(4), tint(color, alpha));
    let pos = rect.center() - galley.size() / 2.0;
    ui.painter().galley(pos, galley, color);
}


/// 主题预览卡：缩略窗口示意图 + 名称，选中带强调色描边。
pub fn theme_card(ui: &mut egui::Ui, p: &Palette, selected: bool, label: &str, dark: bool) -> egui::Response {
    let size = egui::vec2(132.0, 92.0);
    let (rect, resp) = ui.allocate_at_least(size, egui::Sense::click());
    let preview = egui::Rect::from_min_size(rect.min, egui::vec2(132.0, 68.0));
    let (bg, header, line, accent) = if dark {
        (
            Color32::from_rgb(0x1a, 0x1a, 0x1c),
            Color32::from_rgb(0x23, 0x23, 0x25),
            Color32::from_rgb(0x45, 0x45, 0x4a),
            p.accent,
        )
    } else {
        (
            Color32::from_rgb(0xf1, 0xf1, 0xf3),
            Color32::WHITE,
            Color32::from_rgb(0xe4, 0xe4, 0xec),
            p.accent,
        )
    };
    ui.painter()
        .rect_filled(preview, CornerRadius::same(8), bg);
    // 顶栏
    ui.painter().rect_filled(
        egui::Rect::from_min_size(preview.min, egui::vec2(132.0, 14.0)),
        CornerRadius { nw: 8, ne: 8, sw: 0, se: 0 },
        header,
    );
    // 内容块
    ui.painter().rect_filled(
        egui::Rect::from_min_size(
            egui::pos2(preview.min.x + 10.0, preview.min.y + 24.0),
            egui::vec2(48.0, 30.0),
        ),
        CornerRadius::same(4),
        accent,
    );
    for i in 0..2 {
        ui.painter().rect_filled(
            egui::Rect::from_min_size(
                egui::pos2(preview.min.x + 66.0, preview.min.y + 26.0 + i as f32 * 14.0),
                egui::vec2(56.0, 8.0),
            ),
            CornerRadius::same(4),
            line,
        );
    }
    // 选中描边
    if selected {
        ui.painter().rect_stroke(
            preview,
            CornerRadius::same(8),
            Stroke::new(2.0_f32, p.accent),
            egui::epaint::StrokeKind::Inside,
        );
    }
    // 名称
    let name_color = if selected { p.accent } else { p.muted };
    let galley = ui.fonts(|f| {
        f.layout_no_wrap(
            label.to_owned(),
            egui::FontId::proportional(13.0),
            name_color,
        )
    });
    ui.painter().galley(
        egui::pos2(
            rect.center().x - galley.size().x / 2.0,
            preview.max.y + 8.0,
        ),
        galley,
        name_color,
    );
    resp
}

/// 圆形主按钮外圈的进度环形态。
#[derive(Clone, Copy)]
pub enum RingMode {
    /// 不画任何环（未开始同步 / 已结束）。
    Hidden,
    /// 双环：内圈下载进度、外圈上传进度。
    Dual {
        download: Option<f32>,
        upload: Option<f32>,
    },
    /// 单环（只画外圈）：清理内存这类只有一个百分比的阶段。
    Single {
        progress: Option<f32>,
        color: Color32,
    },
}

/// 圆形主操作按钮：默认内圈是下载进度、外圈是上传进度，圈内是开始/取消。
/// 只有一条进度时（清理内存等）画在最贴近大圆的那一圈，不会出现“中间空一层”的观感。
/// `enabled = false` 时不可点击（清理设备内存阶段不允许中断）。`size` 是整体直径。
pub fn round_action_button(
    ui: &mut egui::Ui,
    p: &Palette,
    label: &str,
    running: bool,
    enabled: bool,
    ring: RingMode,
    size: f32,
) -> egui::Response {
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, resp) = ui.allocate_at_least(egui::vec2(size, size), sense);
    let c = rect.center();

    // 几何：所有环都从大圆边缘往外一层层排，环和圆之间只留一条窄缝。
    // 以前环是按整个方框的半径算的（0.455 / 0.375），单环时那道弧离圆有十几像素，
    // 看起来就像中间空了一层“占位圈”。现在单环直接贴在大圆上，双环再往外紧挨一圈。
    let ring_w = (size * 0.028).clamp(3.0, 5.0); // 环宽
    let gap = ring_w * 1.1; // 圆边到第一层环的缝
    let r_circle = size * 0.5 - ring_w * 2.0 - gap * 2.0 - 1.5; // 大圆半径
    let r_ring1 = r_circle + gap + ring_w * 0.5; // 内环：下载进度 / 单环进度
    let r_ring2 = r_ring1 + ring_w + gap * 0.85; // 外环：上传进度

    // 圆按钮本体：始终用主色（蓝）。
    //
    // 以前「运行中」直接换危险色（红），用户连着两轮反馈「圈怎么变红了」——
    // 红色让人以为出错了，可那时一切正常。红色只留给「真的要打断」的瞬间：
    // 悬停时给一圈红色光晕（见下面 glow）。
    let bg = if !enabled { p.info } else { p.accent };
    // 悬停光晕：运行中是危险色（点下去会打断），其余时候跟底色同色系
    let glow = if enabled && running { p.danger } else { bg };

    // 画一段进度弧（从顶部开始，顺时针）
    let arc = |radius: f32, frac: f32, color: Color32| {
        let frac = frac.clamp(0.0, 1.0);
        if frac <= 0.0 {
            return;
        }
        // 段数跟着弧长走：短弧也够平滑，长弧不会白画一堆点
        let segments = ((frac * 96.0).ceil() as usize).max(3);
        let start = -std::f32::consts::FRAC_PI_2;
        for i in 0..segments {
            // t 直接是“圆周比例”，不用再乘一次 frac（乘两次会让弧长变成 frac²，
            // 50% 只画出 1/4 圈）
            let t0 = frac * i as f32 / segments as f32;
            let t1 = frac * (i + 1) as f32 / segments as f32;
            let a0 = start + t0 * std::f32::consts::TAU;
            let a1 = start + t1 * std::f32::consts::TAU;
            let p0 = egui::pos2(c.x + a0.cos() * radius, c.y + a0.sin() * radius);
            let p1 = egui::pos2(c.x + a1.cos() * radius, c.y + a1.sin() * radius);
            ui.painter().line_segment([p0, p1], Stroke::new(ring_w, color));
        }
    };

    // 没有百分比时画一段旋转弧，表示“正在干活”
    let spinner = |radius: f32, color: Color32| {
        let t = ui.ctx().input(|i| i.time) as f32;
        let segments = 32;
        let start = t * 3.2;
        let sweep = 1.5;
        for i in 0..segments {
            let a0 = start + (i as f32 / segments as f32) * sweep;
            let a1 = start + ((i + 1) as f32 / segments as f32) * sweep;
            let p0 = egui::pos2(c.x + a0.cos() * radius, c.y + a0.sin() * radius);
            let p1 = egui::pos2(c.x + a1.cos() * radius, c.y + a1.sin() * radius);
            ui.painter()
                .line_segment([p0, p1], Stroke::new(ring_w, color));
        }
    };

    match ring {
        RingMode::Hidden => {}
        RingMode::Dual { download, upload } => {
            // 外圈：上传进度
            ui.painter()
                .circle_stroke(c, r_ring2, Stroke::new(ring_w, p.track));
            if let Some(f) = upload {
                arc(r_ring2, f, p.accent);
            }
            // 内圈：下载进度（未知时转圈）
            ui.painter()
                .circle_stroke(c, r_ring1, Stroke::new(ring_w, p.track));
            match download {
                Some(f) => arc(r_ring1, f, p.success),
                None if running => spinner(r_ring1, p.info),
                None => {}
            }
        }
        RingMode::Single { progress, color } => {
            // 单环同样贴在大圆上，并补一条浅色轨道：
            // 只有一段弧孤零零飘着会很奇怪，有轨道才像“进度条绕了一圈”
            ui.painter()
                .circle_stroke(c, r_ring1, Stroke::new(ring_w, p.track));
            match progress {
                Some(f) => arc(r_ring1, f, color),
                None if running => spinner(r_ring1, color),
                None => {}
            }
        }
    }

    // 悬停光晕：贴在大圆边上一圈的淡色，不再占用环的位置
    if enabled && resp.hovered() {
        ui.painter().circle_filled(c, r_circle + 2.4, tint(glow, 110));
    }
    ui.painter().circle_filled(c, r_circle, bg);

    // 圈内文字：先在圆内可用宽度上按词换行，还是塞不下就逐档缩小字号。
    //
    // 只按直径定字号是不够的：中文「开始同步」4 个字，德语
    // 「Synchronisierung starten」是它的四倍宽，固定字号必然横着捅出圆外。
    //
    // 宽度按「内接矩形」算：一行文字的四个角到圆心的距离都不能超过半径，
    // 所以可用宽度 ≈ 2·sqrt(r² - (0.62·字号)²)。取 1.95 倍半径是个偏保守的
    // 近似值，既能放下「上传 1 个文件」，又不会让文字顶到圆边上。
    let max_w = (r_circle * 1.95).max(44.0);
    let max_h = (r_circle * 1.9).max(44.0);
    let make_job = |font_size: f32| {
        let mut job = egui::text::LayoutJob::simple(
            label.to_owned(),
            egui::FontId::proportional(font_size),
            p.accent_text,
            max_w,
        );
        // 只在词边界换行：德语那种超长单词被拦腰截断比缩小字号更难看
        job.wrap.break_anywhere = false;
        job.wrap.max_rows = 2;
        job
    };
    let mut font_size = (size * 0.115).max(12.0);
    let mut galley = ui.fonts(|f| f.layout_job(make_job(font_size)));
    // 先尽量压成**一行**：多行时 galley 的宽高是「最宽那一行」和「总行高」，
    // 光看这两个数会误判成放得下，于是永远停在两行（「上传 1 个 / 文件」就是这么来的）。
    while font_size > 9.0 && galley.rows.len() > 1 {
        font_size -= 0.5;
        galley = ui.fonts(|f| f.layout_job(make_job(font_size)));
    }
    // 压到一行之后（或本来就一行）再检查有没有超出圆内接矩形
    while font_size > 9.0 && (galley.size().x > max_w + 0.5 || galley.size().y > max_h) {
        font_size -= 0.5;
        galley = ui.fonts(|f| f.layout_job(make_job(font_size)));
    }
    let pos = c - galley.size() / 2.0;
    ui.painter().galley(pos, galley, p.accent_text);
    resp
}


/// iOS 风格开关：圆角轨道 + 圆形滑块，开为强调色。
pub fn toggle_switch(ui: &mut egui::Ui, p: &Palette, on: &mut bool) -> egui::Response {
    let (rect, resp) = ui.allocate_at_least(egui::vec2(46.0, 24.0), egui::Sense::click());
    if resp.clicked() {
        *on = !*on;
    }
    let bg = if *on { p.accent } else { p.edit_bg };
    ui.painter()
        .rect_filled(rect, CornerRadius::same(12), bg);
    if !*on {
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(12),
            Stroke::new(1.0_f32, p.card_stroke),
            egui::epaint::StrokeKind::Inside,
        );
    }
    let knob_d = 18.0_f32;
    let knob_x = if *on {
        rect.max.x - knob_d - 3.0
    } else {
        rect.min.x + 3.0
    };
    let knob = egui::Rect::from_min_size(
        egui::pos2(knob_x, rect.center().y - knob_d / 2.0),
        egui::vec2(knob_d, knob_d),
    );
    ui.painter()
        .rect_filled(knob, CornerRadius::same(9), if *on { p.accent_text } else { p.muted });
    resp
}

/// 带标签的开关行：标签在左，开关靠右。
pub fn toggle_row(ui: &mut egui::Ui, p: &Palette, label: &str, on: &mut bool) -> egui::Response {
    let mut resp = None;
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(label.to_owned()).color(p.text));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            resp = Some(toggle_switch(ui, p, on));
        });
    });
    resp.unwrap()
}
