//! Control bar + popup menus for the native player.
//!
//! Two override-redirect X11 windows pinned to the player window: the bar and a
//! reusable popup menu. Both are drawn with cairo into an image surface and
//! blitted with XPutImage, so no toolkit dependency is needed.
//!
//! Layout mirrors the official Qt player (docs/PLAYER-FEATURE-PARITY.md):
//! play/pause · -10s · +10s · prev · next · time | seek | rate · subtitle ·
//! audio · quality · episodes · volume（向上弹出的垂直条） · fullscreen · close.

use crate::style::{self, IconSet, ACCENT, FG, FONT_SMALL, ICON_SIZE};
use crate::{Command, MenuKind};
use cairo::{Context, FontSlant, FontWeight, Format, ImageSurface};
use std::time::{Duration, Instant};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    ConnectionExt as _, CreateWindowAux, EventMask, Gcontext, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;

/// 控制栏高度：Windows 版实测 66px（标题栏 44 + 视频 718 + 控制栏 66 = 828）
pub const BAR_H: u16 = 66;
/// 进度条左右边距（实测 24）。绘制与命中必须用同一个值，
/// 否则按下位置和手柄落点会差几像素，拖动时表现为"不跟手"。
const SEEK_PAD: f64 = 24.0;
/// 按钮位宽度：官方图标中心间距实测 56px
const BTN_SLOT: f64 = 56.0;
/// 倍速档位（官方 6 档，一位小数起步）
const RATES: [f32; 6] = [0.5, 0.75, 1.0, 1.25, 1.5, 2.0];
/// 小弹层窗口宽度（Windows 版实测 320）
const POPUP_W: u16 = 320;
const INFO_POPUP_W: u16 = 420;
const INFO_POPUP_H: u16 = 410;
/// 倍速 / 清晰度只有短标签和一行副标题，320 显得空。
/// 用户要求这两个收窄；其他弹层仍保持实测宽度。
const NARROW_POPUP_W: u16 = 240;
/// 鼠标离开控制栏后给一小段缓冲，让「往上走进弹层」不被 leave 掐断。
/// 进了弹层会立刻取消；真离开画面则超时收起。
const MENU_LEAVE_GRACE: Duration = Duration::from_millis(250);
/// 小弹层最大高度（Windows 版实测窗口 320x360）。
/// 内容少时按内容收缩，底边仍贴控制栏；超出这个高度才启用滚动。
const POPUP_MAX_H: u16 = 360;
/// 音量弹层：窄条，底边贴控制栏顶，向上弹出。
/// 轨道上下各留 24px，给百分比文字和手柄留位置。
const VOL_POPUP_W: u16 = 56;
const VOL_POPUP_H: u16 = 168;
const VOL_TRACK_TOP: f64 = 42.0;
const VOL_TRACK_BOTTOM_PAD: f64 = 24.0;
const VOL_TRACK_W: f64 = 6.0;
/// 单行项 / 双行项的实测行高
const ROW_1: f64 = 46.0;
const ROW_2: f64 = 74.0;
const POPUP_PAD: f64 = 8.0;
/// 单选圆圈中心 x、文字左边 x
const RADIO_X: f64 = 20.0;
const TEXT_X: f64 = 53.0;
/// 弹层/面板标题栏高度（实测：标题中心 y≈28，分隔线 y=56）
const HEAD_H: f64 = 56.0;
/// 「+ 添加」菜单：三行入口 + 一个 NAS 路径输入框
const ADD_POPUP_H: u16 = 222;
/// 设置面板实测 720x490（含 1px 边框），左栏 178，项高 45
const PANEL_W: u16 = 720;
const PANEL_H: u16 = 490;
const SIDE_W: f64 = 178.0;
const ITEM_H: f64 = 45.0;
const CONTENT_PAD: f64 = 26.0;
/// 中文正文字号（实测原画两字宽 30 → 15px）
const FONT_CN: f64 = 15.0;
/// 副文案字号
const FONT_SUB: f64 = 13.0;

const GROUPS: [&str; 11] = [
    "声道",
    "HDR/杜比",
    "图像",
    "解码",
    "解封装",
    "个性化",
    "快捷键",
    "循环播放",
    "定时播放",
    "视频信息",
    "360°视频",
];
const AUDIO_CH: [&str; 6] = ["自动", "立体声", "双声道", "4.0", "5.1", "7.1"];
const HDR_OPTS: &[(&str, &str)] = &[
    ("兼容模式", "未开启的视频文件模式最多，兼容性较好，适合大多数场景下使用"),
    ("HDR模式", "优化硬件HDR和杜比视界视频的亮度和色彩效果，但低性能电脑会出现黑屏、卡顿"),
    ("杜比模式", "如果想体验杜比视界视频以及HDR高亮度视频，请选用这种模式播放"),
];
const HDR_NOTE_MPV: &str = "mpv 三档会切换色调映射、峰值检测与细节恢复；仅 HDR/杜比源有变化，SDR 不变。\
X11 下均为 HDR→SDR，不是直通";
const HDR_NOTE_V4: &str = "VLC 4 回退会把 HDR/Dolby Vision 映射到 SDR；HDR 与杜比两档使用同一输出，不区分画质 preset";
const HDR_NOTE_V3: &str = "VLC 3 回退缺 libplacebo，HDR/Dolby Vision 颜色仍会偏；两种增强模式只是切到 GL 输出";
const DECODE_OPTS: &[(&str, &str)] = &[
    ("硬解码", "利用电脑自身的硬件来进行解码。优点是效率高、功耗低，适合大部分视频文件"),
    ("软解码", "通过软件进行解码。优点是支持的视频格式多，对画质和音效的支持更好，但CPU占用较高"),
];
const DEMUX_OPTS: &[(&str, &str)] = &[
    ("默认解封装", "默认解封装方式支持格式相对较多、也相对稳定，适合大多数视频文件"),
    ("原生解封装", "系统自带解封装器，不支持大部分视频编码格式，无法切换音轨与字幕"),
];
const LOOP_OPTS: &[(&str, &str)] = &[
    ("顺序播放", "按剧集列表依次播放，播完停止"),
    ("单视频循环", "当前视频循环播放"),
    ("全部循环", "按剧集列表循环播放"),
    ("随机循环", "随机顺序播放列表中的视频"),
];
const SHORTCUTS: &[(&str, &str)] = &[
    ("关闭播放窗口", "Ctrl + X"),
    ("静音键", "Ctrl + M"),
    ("全屏 / 退出全屏", "Ctrl + Enter"),
    ("暂停 / 续播", "Space"),
    ("字幕加快 / 延迟0.5秒", "Shift + / Shift -"),
    ("老板键（隐藏窗口）", "Alt + D"),
    ("上一集 / 下一集", "PageUp / PageDown"),
    ("视频信息", "Ctrl + I"),
    ("最大化 / 还原", "Ctrl + W"),
    ("小窗 / 还原", "Ctrl + Shift + S"),
    ("选集列表", "E"),
];

/// 画质切换期间显示在画面中央的提示。
#[derive(Default, Clone, PartialEq, Eq)]
pub struct QualityNotice {
    pub message: String,
    pub success: bool,
}

/// Everything the bar needs to draw itself; rebuilt by the player loop.
#[derive(Default, Clone, PartialEq)]
pub struct Snapshot {
    pub title: String,
    pub playing: bool,
    pub paused: bool,
    pub pos_ms: i64,
    pub len_ms: i64,
    pub rate: f32,
    pub volume: i32,
    pub muted: bool,
    /// 调音量后短暂显示的百分比。
    pub volume_percent: Option<i32>,
    pub quality: String,
    pub audio: String,
    pub subtitle: String,
    pub has_prev: bool,
    pub has_next: bool,
    pub looping: bool,
    /// 睡眠定时剩余分钟数（None = 关闭）
    pub sleep_min: Option<u32>,
    /// 首帧未出 / 等主进程重新出地址时为真，覆盖层显示「正在加载」。
    pub loading: bool,
    /// 画质切换中 / 切换成功提示，优先于普通加载卡片。
    pub quality_notice: Option<QualityNotice>,
    /// 播放错误原因（8/1 或 libvlc 报错），有值时覆盖层整块显示错误页。
    pub error: Option<String>,
    /// 播放结束（libvlc STATE_ENDED），覆盖层显示结束页。
    pub ended: bool,
    /// 是否已进入全屏（决定显示 fullScreen 还是 exitFullScreen 图标）
    pub fullscreen: bool,
    /// 片头/片尾跳转提示：(按钮文案, 目标秒)。
    pub skip: Option<(String, f64)>,
    /// (label, selected)
    pub qualities: Vec<(String, bool)>,
    pub audios: Vec<(String, bool)>,
    pub subtitles: Vec<(String, bool)>,
    /// 与 subtitles 行一一对应；NAS/外挂字幕可删除，内嵌与关闭行为 None。
    pub subtitle_delete: Vec<Option<i64>>,
    pub episodes: Vec<(String, bool)>,
    pub episode_files: Vec<String>,
    pub media_info: Vec<(String, String)>,
    pub engine_version: String,
    /// 在线字幕搜索结果：(主标题, 副标题, ID, URL, 阶段 1=影片/2=文件)
    pub subtitle_search_items: Vec<(String, String, String, String, u8)>,
    /// 在线字幕搜索状态/错误提示
    pub subtitle_search_status: String,
    /// 「调整」面板当前值：延迟秒、字号百分比、位置索引、颜色索引
    pub subtitle_offset: f64,
    pub subtitle_size: i32,
    pub subtitle_position: usize,
    pub subtitle_color: usize,
    /// 当前影片名（搜索框默认值）
    pub video_name: String,
    /// 设置面板当前状态（面板要按这些值画选中项与滑杆位置）
    pub set_audio_ch: usize,
    pub set_hdr: usize,
    pub set_decode: usize,
    pub set_demux: usize,
    /// 图像调节，显示单位 -100..=100：[亮度, 对比度, 色调, 饱和度]
    pub set_adjust: [i32; 4],
    pub set_seek_step: f64,
    pub set_seek_exact: bool,
    pub set_volume_step: i32,
    pub set_zoom_step: i32,
    pub shortcuts_enabled: bool,
    pub spherical_enabled: bool,
    pub spherical_supported: bool,
    pub spherical_view: [i32; 4],
    /// 循环播放模式：0 顺序 · 1 单视频 · 2 全部 · 3 随机
    pub set_loop_mode: usize,
    /// 连播集数：0 关闭 · N 播 N 集停 · 255 一直连播
    pub set_auto_next: u8,
    /// 引擎是否 VLC 4（带 libplacebo）。HDR/杜比页的底部说明按它选文案。
    pub engine_v4: bool,
    /// 12/3 的片头片尾设置。
    pub skip_previous: f64,
    pub skip_start: f64,
    pub skip_end: f64,
    pub skip_preview: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[allow(dead_code)]
enum Btn {
    PlayPause,
    Rewind,
    Forward,
    Prev,
    Next,
    Volume,
    VolumeSlider,
    Rate,
    Quality,
    Audio,
    Subtitle,
    Episode,
    Fullscreen,
    More,
    Seek,
    /// 弹层标题栏右侧的关闭叉
    MenuClose,
    MenuItem,
    /// 设置面板左栏分组
    MenuGroup,
    /// 设置面板右栏行
    MenuRow,
    /// 设置面板·图像调节滑杆轨道
    MenuSlider,
    /// 设置面板·图像调节「重置」
    MenuReset,
    /// 设置面板·个性化步进器（+ / −）
    MenuStep,
    /// 字幕弹层头部的三个按钮
    SubSearch,
    SubAdd,
    SubAdjust,
    /// 在线搜索：返回 / 搜索按钮 / 结果行
    SubBack,
    SubSearchGo,
    SubResult,
    /// 添加菜单：本地 / NAS / 在线搜索
    SubAddLocal,
    SubAddNas,
    SubAddOnline,
    /// 调整面板：±步进、位置/颜色循环、重置
    SubStep,
    SubCycle,
    SubReset,
    /// 字幕条目右侧垃圾桶。
    SubDelete,
    /// 选集弹层右上角的片头片尾设置。
    EpisodeSkip,
    EpisodeSort,
    EpisodeFile,
    /// 片头片尾设置步进与保存。
    SkipStep,
    SkipSave,
    InfoCopy,
}

/// Windows 版这几个按钮是「鼠标悬浮即开弹层」，其余（设置、全屏等）必须点。
/// Wine 真机实测：倍速/清晰度/字幕/音轨悬浮出 320×360 弹层，
/// 音量悬浮出 28×110 竖条；设置齿轮、选集、全屏悬浮都不出弹层。
fn hover_menu_kind(btn: Btn) -> Option<MenuKind> {
    match btn {
        Btn::Rate => Some(MenuKind::Speed),
        Btn::Quality => Some(MenuKind::Quality),
        Btn::Subtitle => Some(MenuKind::Subtitle),
        Btn::Audio => Some(MenuKind::Audio),
        Btn::Volume => Some(MenuKind::Volume),
        _ => None,
    }
}

#[derive(Clone, Copy)]
struct Hit {
    rect: (i16, i16, i16, i16),
    btn: Btn,
    index: usize,
}

#[derive(Clone, Copy)]
struct PanelDrag {
    root_x: i16,
    root_y: i16,
    x: i16,
    y: i16,
}

impl PanelDrag {
    fn moved(&self, root_x: i16, root_y: i16) -> (i16, i16) {
        let x = self.x as i32 + root_x as i32 - self.root_x as i32;
        let y = self.y as i32 + root_y as i32 - self.root_y as i32;
        (
            x.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
            y.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
        )
    }
}

/// 弹层里的一项。`sub` 有值时是双行（行高 74），否则单行（46）。
#[derive(Clone)]
struct MenuItem {
    label: String,
    sub: Option<String>,
    selected: bool,
}

fn row_h(it: &MenuItem) -> f64 {
    if it.sub.is_some() {
        ROW_2
    } else {
        ROW_1
    }
}

/// 小弹层按内容算高度：上下各留 POPUP_PAD，字幕弹层还要加头部 HEAD_H + POPUP_PAD。
/// 条目多时收到 POPUP_MAX_H，交给已有的滚动逻辑；至少留出一行的高度。
fn popup_auto_h(items: &[MenuItem], kind: MenuKind) -> u16 {
    if matches!(kind, MenuKind::SubtitleSearch | MenuKind::SubtitleAdjust) {
        return POPUP_MAX_H;
    }
    if kind == MenuKind::SubtitleAdd {
        return ADD_POPUP_H;
    }
    if kind == MenuKind::SkipSetting {
        return 300;
    }
    if kind == MenuKind::Info {
        return INFO_POPUP_H;
    }
    let top = if kind == MenuKind::Subtitle {
        HEAD_H + POPUP_PAD
    } else if kind == MenuKind::Episode {
        48.0
    } else {
        POPUP_PAD
    };
    let total: f64 = items.iter().map(row_h).sum();
    let desired = (top + total + POPUP_PAD).round() as u16;
    let min = (top + ROW_1 + POPUP_PAD).round() as u16;
    desired.clamp(min, POPUP_MAX_H)
}

/// 把 "主标题 - 副标题" / "主标题 · 副标题" 拆成两行（官方的双行弹层项）。
fn split_label(raw: &str) -> (String, Option<String>) {
    for sep in [" - ", " · "] {
        if let Some((a, b)) = raw.split_once(sep) {
            let sub = b.trim().trim_matches(|c| c == '[' || c == ']').to_string();
            if !a.trim().is_empty() && !sub.is_empty() {
                return (a.trim().to_string(), Some(sub));
            }
        }
    }
    (raw.to_string(), None)
}

struct MenuState {
    kind: MenuKind,
    items: Vec<MenuItem>,
    /// 显示行 → 原始数据索引；选集排序后不能把行号直接当剧集索引。
    indices: Vec<usize>,
    w: u16,
    h: u16,
}

pub struct ControlBar {
    win: Window,
    menu_win: Window,
    gc: Gcontext,
    scrub_started: bool,
    depth: u8,
    pub width: u16,
    pub height: u16,
    pub visible: bool,
    dragging: bool,
    /// 拖动进度条时的预览比例（0..1）。拖动中界面按它画，
    /// 不等播放器回报位置——否则手柄只在快照刷新时才挪，跟手感很差。
    drag_frac: Option<f64>,
    /// 上一次画出的拖动比例，只在指针位置变化时重绘控制栏。
    last_drag_frac: Option<f64>,
    /// 拖动期间的静态按钮命中区；进度条和时间码单独叠加，避免每帧重画全部图标。
    drag_base_hits: Option<Vec<Hit>>,
    drag_seek_surface: Option<ImageSurface>,
    drag_time_surface: Option<ImageSurface>,
    drag_time_sec: Option<i64>,
    hits: Vec<Hit>,
    menu_hits: Vec<Hit>,
    menu: Option<MenuState>,
    last: Option<Snapshot>,
    abs_x: i16,
    abs_y: i16,
    anchor_x: i16,
    pending_menu: Option<MenuKind>,
    /// 官方 controlbar 图标（从 UZPlayer.exe 提取的 2x png）
    icons: IconSet,
    /// 当前鼠标悬停的按钮，用来切 hover 态图标
    hover: Option<Btn>,
    /// 弹层里鼠标悬停的行号（官方 item:hover）
    menu_hover: Option<usize>,
    /// 「复制全部信息」点击后的短暂反馈：按钮文字变成「已复制」。
    info_copied_at: Option<Instant>,
    /// 弹层列表的滚动偏移（像素）与上限，重绘时按内容算出
    scroll: f64,
    scroll_max: f64,
    /// 设置面板当前分组（0..8）
    page: usize,
    /// 图像调节滑杆轨道：`(项号, x0, x1)`，重绘时刷新，拖拽时按它换算取值
    slider_tracks: Vec<(usize, f64, f64)>,
    /// 正在拖动的那根滑杆（项号）
    menu_drag: Option<usize>,
    panel_drag: Option<PanelDrag>,
    /// 滑杆拖动时整块面板重绘封顶 60Hz：否则每个 MotionNotify 都画
    /// 720x490 再 XPutImage 一次，控制栏会抢走视频线程的时间片。
    last_slider_draw: Option<Instant>,
    /// 音量条拖动中的当前值。拖动中用这个覆盖快照，
    /// 免得主进程回包慢一帧时手柄又跳回去。
    volume_drag: Option<i32>,
    /// 音量条是否处于「按下拖动」状态。松手或抓取丢事件后必须复位，
    /// 否则下一次单纯移动鼠标会被当成拖动，音量自己变。
    volume_active: bool,
    /// 松开音量条的时刻：引擎回包追上之前继续显示本地值，最多 300ms。
    volume_released_at: Option<Instant>,
    /// 当前弹层是不是「鼠标悬浮按钮」打开的（移开按钮就收起）。
    /// 点击打开的弹层不受这个标志影响，可以移进弹层里操作。
    hover_menu: bool,
    /// 指针刚离开控制栏的时刻：超时前还允许走进弹层，超时才真正收起。
    leave_at: Option<Instant>,
    /// 触发按钮命中区下沿（控制栏内坐标）。按钮和弹层之间那条通道要靠它算。
    anchor_bottom: i16,
    /// 弹层窗口左上角绝对坐标。LeaveWindow 时用来判断
    /// 指针是不是进了弹层——进了就不能收，否则选不中条目。
    menu_x: i16,
    menu_y: i16,
    /// 播放窗口高度（设置面板要在这个窗口里居中）
    pub window_height: u16,
    /// 在线字幕搜索框里的文字
    search_query: String,
    /// 「添加 NAS 字幕」路径输入框里的文字
    nas_path: String,
    /// 搜索框是否用片名预填过（打开后第一次显示才填）
    search_prefilled: bool,
    /// 选集弹层本地视图：降序与显示文件名，不改变协议里的原始索引。
    episode_desc: bool,
    episode_show_file: bool,
}

/// 官方控制栏高度（QSS 里没有，按原实现的 76px 保留）
impl ControlBar {
    pub fn new(conn: &RustConnection, depth: u8, x: i16, y: i16, width: u16) -> Result<Self, String> {
        let win = conn.generate_id().map_err(|e| e.to_string())?;
        let mask = EventMask::EXPOSURE
            | EventMask::BUTTON_PRESS
            | EventMask::BUTTON_RELEASE
            | EventMask::POINTER_MOTION
            | EventMask::LEAVE_WINDOW
            | EventMask::ENTER_WINDOW;
        let aux = CreateWindowAux::new()
            .override_redirect(1)
            .background_pixel(0x101010)
            .event_mask(mask);
        conn.create_window(
            depth,
            win,
            conn.setup().roots[0].root,
            x,
            y,
            width,
            BAR_H,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &aux,
        )
        .map_err(|e| format!("创建控制栏失败: {e}"))?;

        let menu_win = conn.generate_id().map_err(|e| e.to_string())?;
        // BUTTON_MOTION 是「按住键移动」，图像调节滑杆要靠它做拖动；
        // 只用 POINTER_MOTION 的话按住鼠标时收不到 MotionNotify。
        let mmask = mask | EventMask::BUTTON_MOTION;
        let maux = CreateWindowAux::new()
            .override_redirect(1)
            .background_pixel(0x030405)
            .event_mask(mmask);
        conn.create_window(
            depth,
            menu_win,
            conn.setup().roots[0].root,
            x,
            y,
            POPUP_W,
            40,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &maux,
        )
        .map_err(|e| format!("创建菜单失败: {e}"))?;

        let gc = conn.generate_id().map_err(|e| e.to_string())?;
        conn.create_gc(gc, win, &Default::default())
            .map_err(|e| e.to_string())?;
        Ok(ControlBar {
            win,
            menu_win,
            gc,
            scrub_started: false,
            depth,
            width,
            height: BAR_H,
            visible: false,
            dragging: false,
            drag_frac: None,
            last_drag_frac: None,
            drag_base_hits: None,
            drag_seek_surface: None,
            drag_time_surface: None,
            drag_time_sec: None,
            hits: Vec::new(),
            menu_hits: Vec::new(),
            menu: None,
            last: None,
            abs_x: x,
            abs_y: y,
            anchor_x: 0,
            pending_menu: None,
            icons: IconSet::load(),
            hover: None,
            menu_hover: None,
            info_copied_at: None,
            scroll: 0.0,
            scroll_max: 0.0,
            page: 0,
            slider_tracks: Vec::new(),
            menu_drag: None,
            panel_drag: None,
            last_slider_draw: None,
            volume_drag: None,
            volume_active: false,
            volume_released_at: None,
            hover_menu: false,
            leave_at: None,
            anchor_bottom: 0,
            menu_x: 0,
            menu_y: 0,
            window_height: 0,
            search_query: String::new(),
            nas_path: String::new(),
            search_prefilled: false,
            episode_desc: false,
            episode_show_file: false,
        })
    }

    pub fn id(&self) -> Window {
        self.win
    }

    pub fn menu_id(&self) -> Window {
        self.menu_win
    }

    /// 把控制栏抬到最上层（覆盖层刚映射时会压在它上面）。
    pub fn raise_menu(&self, conn: &RustConnection) {
        if self.menu.is_some() {
            let _ = conn.configure_window(
                self.menu_win,
                &x11rb::protocol::xproto::ConfigureWindowAux::new()
                    .stack_mode(x11rb::protocol::xproto::StackMode::ABOVE),
            );
        }
    }

    pub fn raise(&self, conn: &RustConnection) {
        let _ = conn.configure_window(
            self.win,
            &x11rb::protocol::xproto::ConfigureWindowAux::new()
                .stack_mode(x11rb::protocol::xproto::StackMode::ABOVE),
        );
        let _ = conn.flush();
    }

    pub fn menu_open(&self) -> bool {
        self.menu.is_some()
    }

    /// 当前打开的弹层类型；没开时是 None。
    pub fn menu_kind(&self) -> Option<MenuKind> {
        self.menu.as_ref().map(|m| m.kind)
    }

    /// 触发按钮的命中区中心（控制栏内坐标）。弹层按这个对齐按钮，
    /// 不能按点击落点——点在文字边缘会让弹层歪出去。
    fn button_center(&self, btn: Btn) -> Option<i16> {
        self.hits
            .iter()
            .find(|h| h.btn == btn)
            .map(|h| h.rect.0 + h.rect.2 / 2)
    }

    fn anchor_at_button(&mut self, btn: Btn) {
        if let Some(h) = self.hits.iter().find(|h| h.btn == btn) {
            self.anchor_x = h.rect.0 + h.rect.2 / 2;
            self.anchor_bottom = h.rect.1 + h.rect.3;
        }
    }

    fn coords_in_menu(&self, rx: i16, ry: i16) -> bool {
        let Some(menu) = self.menu.as_ref() else {
            return false;
        };
        rx >= self.menu_x
            && rx < self.menu_x + menu.w as i16
            && ry >= self.menu_y
            && ry < self.menu_y + menu.h as i16
    }

    fn pointer_in_menu(&self, conn: &RustConnection) -> bool {
        conn.query_pointer(self.win)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| self.coords_in_menu(r.root_x, r.root_y))
            .unwrap_or(false)
    }

    /// 触发按钮和弹层之间那条竖通道：进度条命中区横跨整条控制栏，
    /// 从倍速按钮往上走会先命中 Seek，不能把它当成「换按钮」把弹层收掉。
    /// 用 MotionNotify 自带的控制栏内坐标判断，不用 query_pointer：
    /// X 会把连续移动合并，事件坐标和「当前」指针位置可能差好几步。
    fn pointer_in_bridge(&self, x: i16, y: i16) -> bool {
        let Some(menu) = self.menu.as_ref() else {
            return false;
        };
        if !self.hover_menu {
            return false;
        }
        let rx = self.abs_x + x;
        let ry = self.abs_y + y;
        rx >= self.menu_x
            && rx < self.menu_x + menu.w as i16
            && ry >= self.menu_y + menu.h as i16
            && ry <= self.abs_y + self.anchor_bottom
    }

    /// 每帧调用：离开控制栏的宽限期到了才收起悬浮弹层。
    /// 指针已经进入弹层时立即取消，避免选不中条目。
    pub fn tick_leave(&mut self, conn: &RustConnection) {
        let Some(at) = self.leave_at else {
            return;
        };
        if Instant::now().duration_since(at) < MENU_LEAVE_GRACE {
            return;
        }
        self.leave_at = None;
        if self.hover_menu && self.menu.is_some() && !self.pointer_in_menu(conn) {
            self.close_menu(conn);
            self.hover = None;
        }
    }

    /// 「复制全部信息」的反馈到点后把按钮文字恢复。
    pub fn tick_info_copy(&mut self, conn: &RustConnection) {
        let Some(at) = self.info_copied_at else {
            return;
        };
        if at.elapsed() < Duration::from_millis(1500) {
            return;
        }
        self.info_copied_at = None;
        if self.menu.as_ref().map(|m| m.kind) == Some(MenuKind::Info) {
            self.draw_menu(conn);
        }
    }

    /// 列表右侧的细滚动条：只在内容超出可视区时出现。
    /// 官方弹层没这个控件（它是 Qt 的 QScrollArea），这里按同样的观感补一条 3px 的。
    fn draw_scrollbar(&self, ctx: &Context, mw: f64, top: f64, visible: f64, total: f64) {
        let x = mw - 6.0;
        ctx.new_path();
        style::rounded_rect(ctx, x, top + 2.0, 3.0, visible - 4.0, 1.5);
        ctx.set_source_rgba(1.0, 1.0, 1.0, 0.08);
        let _ = ctx.fill();
        let thumb_h = ((visible - 4.0) * visible / total).max(18.0);
        let travel = (visible - 4.0) - thumb_h;
        let t = if self.scroll_max > 0.0 {
            (self.scroll / self.scroll_max).clamp(0.0, 1.0)
        } else {
            0.0
        };
        ctx.new_path();
        style::rounded_rect(ctx, x, top + 2.0 + travel * t, 3.0, thumb_h, 1.5);
        ctx.set_source_rgba(1.0, 1.0, 1.0, 0.35);
        let _ = ctx.fill();
    }

    /// 滚轮：列表滚不动就返回 false，交给上层忽略。
    pub fn on_menu_wheel(&mut self, conn: &RustConnection, delta: f64) -> bool {
        if self.menu.is_none() || self.scroll_max <= 0.0 {
            return false;
        }
        let next = (self.scroll + delta).clamp(0.0, self.scroll_max);
        if (next - self.scroll).abs() < 0.5 {
            return false;
        }
        self.scroll = next;
        self.draw_menu(conn);
        true
    }

    /// 弹层窗口里的鼠标移动：更新 hover 行并重绘；拖动图像调节滑杆时返回新值。
    /// `button1` 是 X 事件里的左键状态：只有真的按着才允许改值，
    /// 这样即使 PointerGrab 丢了 Release，也不会出现「只移动鼠标滑杆自己走」。
    pub fn on_menu_motion(
        &mut self,
        conn: &RustConnection,
        x: i16,
        y: i16,
        root_x: i16,
        root_y: i16,
        button1: bool,
    ) -> Option<Command> {
        // 已经进弹层了，离开控制栏的倒计时作废。
        self.leave_at = None;
        if let Some(drag) = self.panel_drag {
            if !button1 {
                self.panel_drag = None;
                return None;
            }
            // 窗口移动后 event_x 会按新位置解释，排队的旧事件会重复累计；只用根坐标。
            let (nx, ny) = drag.moved(root_x, root_y);
            if (nx, ny) != (self.menu_x, self.menu_y) {
                self.menu_x = nx;
                self.menu_y = ny;
                let _ = conn.configure_window(
                    self.menu_win,
                    &x11rb::protocol::xproto::ConfigureWindowAux::new()
                        .x(nx as i32)
                        .y(ny as i32),
                );
                let _ = conn.flush();
            }
            return None;
        }
        let Some(menu) = self.menu.as_ref() else {
            return None;
        };
        if menu.kind == MenuKind::Volume {
            if !self.volume_active {
                return None;
            }
            if !button1 {
                // 抓取丢事件时兜底：没按键就不该再改音量。
                self.volume_active = false;
                self.volume_released_at = Some(Instant::now());
                return None;
            }
            let mh = menu.h;
            let v = volume_from_y(y, mh);
            if self.volume_drag == Some(v) {
                return None;
            }
            self.volume_drag = Some(v);
            if self.slider_redraw_due() {
                self.draw_menu(conn);
            }
            return Some(Command::SetVolume(v));
        }
        if let Some(i) = self.menu_drag {
            if !button1 {
                self.menu_drag = None;
                return None;
            }
            if let Some((_, x0, x1)) = self.slider_tracks.iter().find(|t| t.0 == i).copied() {
                // 拖动中：值先写进 last 快照，重绘时滑杆跟着手指走
                if let Some(v) = value_at(x, x0, x1) {
                    if self.last.as_ref().map(|s| s.set_adjust[i]) == Some(v) {
                        return None;
                    }
                    if let Some(last) = self.last.as_mut() {
                        last.set_adjust[i] = v;
                    }
                    if self.slider_redraw_due() {
                        self.draw_menu(conn);
                    }
                    return Some(Command::SetAdjust(i, v));
                }
            }
            return None;
        }
        let mut hovered = None;
        for h in &self.menu_hits {
            let (hx, hy, hw, hh) = h.rect;
            if x >= hx && x <= hx + hw && y >= hy && y <= hy + hh {
                hovered = Some(if h.btn == Btn::MenuClose {
                    usize::MAX
                } else {
                    h.index
                });
                break;
            }
        }
        if hovered != self.menu_hover {
            self.menu_hover = hovered;
            self.draw_menu(conn);
        }
        None
    }

    /// 拖动中整块面板最多 60Hz 重绘一次。
    fn slider_redraw_due(&mut self) -> bool {
        let due = self
            .last_slider_draw
            .map(|t| t.elapsed() >= Duration::from_millis(16))
            .unwrap_or(true);
        if due {
            self.last_slider_draw = Some(Instant::now());
        }
        due
    }

    /// 弹层窗口松开鼠标：结束滑杆拖动。返回松手那一刻的值。
    pub fn on_menu_release(&mut self, conn: &RustConnection, x: i16, y: i16) -> Option<Command> {
        self.last_slider_draw = None;
        if self.panel_drag.take().is_some() {
            let _ = conn.ungrab_pointer(0u32);
            eprintln!("[bar] 设置面板拖动结束");
            return None;
        }
        if self.volume_active {
            self.volume_active = false;
            self.volume_released_at = Some(Instant::now());
            let _ = conn.ungrab_pointer(0u32);
            let mh = self.menu.as_ref().map(|m| m.h).unwrap_or(VOL_POPUP_H);
            let v = volume_from_y(y, mh);
            self.volume_drag = Some(v);
            self.draw_menu(conn);
            return Some(Command::SetVolume(v));
        }
        let i = self.menu_drag.take()?;
        let (_, x0, x1) = self.slider_tracks.iter().find(|t| t.0 == i).copied()?;
        let v = value_at(x, x0, x1)?;
        if let Some(last) = self.last.as_mut() {
            last.set_adjust[i] = v;
        }
        // 补齐被 60Hz 节流跳过的最后一帧
        self.draw_menu(conn);
        Some(Command::SetAdjust(i, v))
    }

    pub fn close_menu(&mut self, conn: &RustConnection) {
        self.menu_hover = None;
        self.hover_menu = false;
        self.leave_at = None;
        self.menu_drag = None;
        self.last_slider_draw = None;
        self.volume_active = false;
        self.volume_released_at = None;
        self.info_copied_at = None;
        if self.volume_drag.take().is_some() || self.panel_drag.take().is_some() {
            let _ = conn.ungrab_pointer(0u32);
        }
        if self.menu.take().is_some() {
            let _ = conn.unmap_window(self.menu_win);
            let _ = conn.flush();
        }
    }

    pub fn dismiss_menu(&mut self, conn: &RustConnection) {
        if self.menu_kind() != Some(MenuKind::Info) {
            self.close_menu(conn);
        }
    }

    /// 指针离开控制栏：悬浮打开的弹层在宽限期后收起。
    /// 官方是立刻收，但真机上从按钮往上移会先穿过栏外的几像素间隙，
    /// 立即收会把弹层掐掉、条目根本点不到；进弹层后 on_menu_motion 会取消倒计时。
    pub fn on_leave(&mut self, conn: &RustConnection) {
        if !self.hover_menu || self.menu.is_none() {
            return;
        }
        if self.pointer_in_menu(conn) {
            self.leave_at = None;
            return;
        }
        self.leave_at = Some(Instant::now());
    }

    pub fn show(&mut self, conn: &RustConnection) {
        if !self.visible {
            let _ = conn.map_window(self.win);
            let _ = conn.configure_window(
                self.win,
                &x11rb::protocol::xproto::ConfigureWindowAux::new()
                    .stack_mode(x11rb::protocol::xproto::StackMode::ABOVE),
            );
            let _ = conn.flush();
            self.visible = true;
        }
    }

    pub fn hide(&mut self, conn: &RustConnection) {
        if self.visible {
            self.close_menu(conn);
            let _ = conn.unmap_window(self.win);
            let _ = conn.flush();
            self.visible = false;
        }
    }

    pub fn place(&mut self, conn: &RustConnection, x: i16, y: i16, width: u16) {
        self.close_menu(conn);
        self.drag_base_hits = None;
        self.drag_seek_surface = None;
        self.drag_time_surface = None;
        self.drag_time_sec = None;
        self.abs_x = x;
        self.abs_y = y;
        let aux = if width == self.width {
            x11rb::protocol::xproto::ConfigureWindowAux::new().x(x as i32).y(y as i32)
        } else {
            x11rb::protocol::xproto::ConfigureWindowAux::new()
                .x(x as i32)
                .y(y as i32)
                .width(width as u32)
                .height(self.height as u32)
        };
        let _ = conn.configure_window(self.win, &aux);
        self.width = width;
        let _ = conn.flush();
    }

    pub fn is_dragging(&self) -> bool {
        self.dragging
    }

    // ---------------------------------------------------------------- drawing

    pub fn draw(&mut self, conn: &RustConnection, snap: &Snapshot, force: bool) {
        // 音量条松手后继续显示本地最终值，直到引擎回包追上（最多 300ms）。
        // 否则主进程队列里的旧回声会让手柄在松手后自己往回走。
        if !self.volume_active {
            if let Some(v) = self.volume_drag {
                let caught_up = snap.volume == v;
                let timed_out = self
                    .volume_released_at
                    .map(|t| t.elapsed() >= Duration::from_millis(300))
                    .unwrap_or(true);
                if caught_up || timed_out {
                    self.volume_drag = None;
                    self.volume_released_at = None;
                }
            }
        }
        // 图像页开着时 set_adjust 的权威值是面板本地值：主进程回包只是自己
        // 命令的回声，慢一帧就会把正在拖的滑杆拽回去（看着像不跟手/惯性）。
        // 其它字段仍然照常吃新快照。
        let mut local_snap;
        let snap: &Snapshot =
            if self.page == 2 && self.menu.as_ref().map(|m| m.kind) == Some(MenuKind::More) {
                match self.last.as_ref() {
                    Some(prev) if prev.set_adjust != snap.set_adjust => {
                        local_snap = snap.clone();
                        local_snap.set_adjust = prev.set_adjust;
                        &local_snap
                    }
                    _ => snap,
                }
            } else {
                snap
            };
        let dragging = self.drag_frac.is_some();
        let drag_changed = self.drag_frac != self.last_drag_frac;
        let snapshot_changed = !dragging && self.last.as_ref() != Some(snap);
        let slider_dragging = self.menu_drag.is_some() || self.volume_active;
        if !force && !drag_changed && !snapshot_changed && self.volume_drag.is_none() {
            return;
        }
        self.last_drag_frac = self.drag_frac;
        if !dragging {
            self.drag_base_hits = None;
            self.drag_seek_surface = None;
            self.drag_time_surface = None;
            self.drag_time_sec = None;
            self.last = Some(snap.clone());
        }
        // 拖动中用鼠标位置覆盖进度，手柄和时码跟着指针走，不等播放器回报。
        let drag_snap;
        let snap = match self.drag_frac {
            Some(f) if snap.len_ms > 0 => {
                let mut s = snap.clone();
                s.pos_ms = (s.len_ms as f64 * f).round() as i64;
                drag_snap = s;
                &drag_snap
            }
            _ => snap,
        };
        let w = self.width as i32;
        let h = self.height as i32;
        if dragging && !force {
            if self.drag_base_hits.is_none() {
                self.drag_base_hits = Some(
                    self.hits
                        .iter()
                        .filter(|hit| hit.btn != Btn::Seek)
                        .copied()
                        .collect(),
                );
            }
            self.hits = self.drag_base_hits.as_ref().unwrap().clone();
            let mut seek_surface = match self.drag_seek_surface.take() {
                Some(surface) if surface.width() == w => surface,
                _ => match ImageSurface::create(Format::ARgb32, w, 14) {
                    Ok(surface) => surface,
                    Err(_) => return,
                },
            };
            {
                let ctx = Context::new(&seek_surface).unwrap_or_else(|_| panic!("cairo context"));
                style::draw_control_bg(&ctx, w as f64, 14.0);
                self.draw_seek(&ctx, snap, w);
            }
            self.blit_rect(conn, &mut seek_surface, 0, 0, 0, 0, self.width, 14);
            self.drag_seek_surface = Some(seek_surface);

            let time_sec = snap.pos_ms / 1000;
            if self.drag_time_sec != Some(time_sec) {
                let mut time_surface = match self.drag_time_surface.take() {
                    Some(surface) => surface,
                    None => match ImageSurface::create(Format::ARgb32, 164, 30) {
                        Ok(surface) => surface,
                        Err(_) => return,
                    },
                };
                {
                    let ctx = Context::new(&time_surface).unwrap_or_else(|_| panic!("cairo context"));
                    let _ = ctx.translate(-180.0, -20.0);
                    self.draw_time(&ctx, snap);
                }
                self.blit_rect(conn, &mut time_surface, 0, 0, 180, 20, 164, 30);
                self.drag_time_surface = Some(time_surface);
                self.drag_time_sec = Some(time_sec);
            }
            let _ = conn.flush();
        } else {
            let mut surface = match ImageSurface::create(Format::ARgb32, w, h) {
                Ok(surface) => surface,
                Err(_) => return,
            };
            {
                let ctx = Context::new(&surface).unwrap_or_else(|_| panic!("cairo context"));
                // 官方 QWidget#widControl：黑色渐变叠 #141620，不是一块纯色
                style::draw_control_bg(&ctx, w as f64, h as f64);
                self.hits.clear();
                self.draw_seek(&ctx, snap, w);
                self.draw_buttons(&ctx, snap, w, h);
            }
            self.blit(conn, &mut surface, self.win, self.width, self.height);
            if dragging {
                self.drag_base_hits = Some(
                    self.hits
                        .iter()
                        .filter(|hit| hit.btn != Btn::Seek)
                        .copied()
                        .collect(),
                );
                self.drag_seek_surface = None;
                self.drag_time_surface = None;
                self.drag_time_sec = Some(snap.pos_ms / 1000);
            }
        }

        // 面板是独立窗口、只在点击/hover 时重画，所以状态得在快照变化时补一次：
        // 否则点完「杜比模式」面板还显示「兼容模式」，看着就像点了没反应。
        let menu_needs_redraw = self
            .menu
            .as_ref()
            .map(|m| {
                matches!(
                    m.kind,
                    MenuKind::More
                        | MenuKind::Volume
                        | MenuKind::Speed
                        | MenuKind::Quality
                        | MenuKind::Audio
                        | MenuKind::Subtitle
                        | MenuKind::SubtitleSearch
                        | MenuKind::SubtitleAdd
                        | MenuKind::SubtitleAdjust
                        | MenuKind::SkipSetting
                        | MenuKind::Info
                )
            })
            .unwrap_or(false);
        // 拖动滑杆时由 on_menu_motion 按 60Hz 自己画，这里别再补一刀。
        if menu_needs_redraw && !slider_dragging {
            // 在线搜索结果是异步回包，open 时 items 还是空的；快照变了要重建列表。
            if let (Some(menu), Some(snap)) = (self.menu.as_mut(), self.last.as_ref()) {
                if menu.kind == MenuKind::SubtitleSearch {
                    menu.items = build_items(menu.kind, snap);
                } else if matches!(menu.kind, MenuKind::Speed | MenuKind::Quality | MenuKind::Audio | MenuKind::Subtitle) {
                    menu.items = build_items(menu.kind, snap);
                    let height = popup_auto_h(&menu.items, menu.kind);
                    if height != menu.h {
                        menu.h = height;
                        self.menu_y = self.abs_y - height as i16;
                        let _ = conn.configure_window(
                            self.menu_win,
                            &x11rb::protocol::xproto::ConfigureWindowAux::new()
                                .x(self.menu_x as i32)
                                .y(self.menu_y as i32)
                                .height(height as u32),
                        );
                    }
                }
            }
            self.draw_menu(conn);
        }
    }

    fn blit(&self, conn: &RustConnection, surface: &mut ImageSurface, win: Window, w: u16, h: u16) {
        let _ = surface.flush();
        let bytes = match surface.data() {
            Ok(d) => d.to_vec(),
            Err(_) => return,
        };
        let _ = conn.put_image(
            x11rb::protocol::xproto::ImageFormat::Z_PIXMAP,
            win,
            self.gc,
            w,
            h,
            0,
            0,
            0,
            self.depth,
            &bytes,
        );
        let _ = conn.flush();
    }

    fn blit_rect(
        &self,
        conn: &RustConnection,
        surface: &mut ImageSurface,
        src_x: i16,
        src_y: i16,
        dst_x: i16,
        dst_y: i16,
        w: u16,
        h: u16,
    ) {
        let _ = surface.flush();
        let stride = surface.stride() as usize;
        let data = match surface.data() {
            Ok(data) => data,
            Err(_) => return,
        };
        let row_bytes = w as usize * 4;
        let mut bytes = Vec::with_capacity(row_bytes * h as usize);
        for row in src_y as usize..src_y as usize + h as usize {
            let start = row * stride + src_x as usize * 4;
            bytes.extend_from_slice(&data[start..start + row_bytes]);
        }
        let _ = conn.put_image(
            x11rb::protocol::xproto::ImageFormat::Z_PIXMAP,
            self.win,
            self.gc,
            w,
            h,
            dst_x,
            dst_y,
            0,
            self.depth,
            &bytes,
        );
    }

    fn text_width(&self, ctx: &Context, s: &str, size: f64) -> f64 {
        ctx.select_font_face("Noto Sans CJK SC", FontSlant::Normal, FontWeight::Normal);
        ctx.set_font_size(size);
        ctx.text_extents(s).map(|e| e.x_advance()).unwrap_or(0.0)
    }

    fn draw_seek(&mut self, ctx: &Context, snap: &Snapshot, w: i32) {
        // Windows 版实测：左右边距 24，条在栏顶往下 5px，高 4px，
        // 轨迹圆角 2。静止时**不画滑块**，只有鼠标悬停进度条才浮出。
        let left = SEEK_PAD;
        let right = w as f64 - SEEK_PAD;
        let y = 5.0;
        let frac = if snap.len_ms > 0 {
            (snap.pos_ms as f64 / snap.len_ms as f64).clamp(0.0, 1.0)
        } else {
            0.0
        };
        ctx.new_path();
        style::rounded_rect(ctx, left, y, right - left, 4.0, 2.0);
        ctx.set_source_rgba(
            style::TRACK_ADD.0,
            style::TRACK_ADD.1,
            style::TRACK_ADD.2,
            style::TRACK_ADD.3,
        );
        let _ = ctx.fill();
        if frac > 0.0 {
            ctx.new_path();
            style::rounded_rect(ctx, left, y, (right - left) * frac, 4.0, 2.0);
            ctx.set_source_rgb(ACCENT.0, ACCENT.1, ACCENT.2);
            let _ = ctx.fill();
        }
        // hover 或拖动时才画一个 12px 的白点，跟官方一致（静态帧里没有滑块）
        if self.hover == Some(Btn::Seek) || self.dragging {
            let cx = left + (right - left) * frac;
            ctx.new_path();
            let _ = ctx.arc(cx, y + 2.0, 6.0, 0.0, std::f64::consts::TAU);
            ctx.set_source_rgb(1.0, 1.0, 1.0);
            let _ = ctx.fill();
        }
        self.hits.push(Hit {
            rect: (left as i16, (y - 6.0) as i16, (right - left) as i16, 16),
            btn: Btn::Seek,
            index: 0,
        });
    }

    fn draw_buttons(&mut self, ctx: &Context, snap: &Snapshot, w: i32, h: i32) {
        // 布局按 Windows 版实测：按钮位 56px、图标 24px、行中心距底 32px、
        // 左起第一个按钮中心距左边 36px（即 slot 从 8 开始）
        // 按钮行中心距栏顶 35px（实测 787..808 的中点 ≈ 797，栏顶 762）
        let cy = h as f64 - 31.0;
        let mut x = 8.0;

        let (play_k, play_h) = if snap.playing {
            ("pause", "pause_hover")
        } else {
            ("play", "play_hover")
        };
        self.icon_btn(ctx, &mut x, cy, Btn::PlayPause, play_k, play_h, None, true);
        self.icon_btn(ctx, &mut x, cy, Btn::Rewind, "rewind", "rewind_hover", None, true);
        self.icon_btn(ctx, &mut x, cy, Btn::Forward, "forward", "forward_hover", None, true);

        // 时间：官方 `HH:MM:SS / HH:MM:SS`，14px，紧跟快进按钮
        self.draw_time(ctx, snap);
        // 右簇（从右往左）：全屏 · 音量 · 设置 · 音轨 · 选集 · 原画 · 倍速
        // 官方控制栏没有关闭、没有字幕按钮、没有「⋯」，齿轮就是设置入口
        let mut rx = w as f64;
        let (fs_k, fs_h) = if snap.fullscreen {
            ("exit_full", "exit_full_hover")
        } else {
            ("full", "full_hover")
        };
        rx = self.icon_right(ctx, rx, cy, Btn::Fullscreen, fs_k, fs_h, None, true);
        let (vol_k, vol_h) = if snap.muted {
            ("mute", "mute_hover")
        } else {
            ("volume", "volume_hover")
        };
        rx = self.icon_right(ctx, rx, cy, Btn::Volume, vol_k, vol_h, None, true);
        rx = self.icon_right(ctx, rx, cy, Btn::More, "more", "more_hover", None, true);
        rx = self.icon_right(ctx, rx, cy, Btn::Audio, "audio", "audio_hover", None, true);
        // 实测顺序（右→左）：全屏 · 音量 · 齿轮(设置) · 音轨 · 字幕 · 清晰度 · 倍速
        rx = self.icon_right(ctx, rx, cy, Btn::Subtitle, "subtitle", "subtitle_hover", None, true);
        rx = self.text_btn_right(ctx, rx, cy, Btn::Quality, &label_or(&snap.quality, "原画"));
        rx = self.text_btn_right(ctx, rx, cy, Btn::Rate, &fmt_rate(snap.rate));
        let _ = rx;
    }

    fn draw_time(&self, ctx: &Context, snap: &Snapshot) {
        let x = 8.0 + BTN_SLOT * 3.0 + 9.0;
        // 拖动期在缓存底图上覆盖时码；先清掉旧数字，避免不同字宽留下残影。
        ctx.set_source_rgb(
            style::CONTROL_BASE.0,
            style::CONTROL_BASE.1,
            style::CONTROL_BASE.2,
        );
        ctx.rectangle(x - 5.0, 20.0, 164.0, 30.0);
        let _ = ctx.fill();
        let time = format!("{} / {}", fmt_time(snap.pos_ms), fmt_time(snap.len_ms));
        self.text_a(ctx, &time, x, self.height as f64 - 31.0 + FONT_SMALL / 2.8, FONT_SMALL, FG);
    }

    fn text_a(&self, ctx: &Context, s: &str, x: f64, y: f64, size: f64, color: (f64, f64, f64, f64)) {
        ctx.select_font_face("Noto Sans CJK SC", FontSlant::Normal, FontWeight::Normal);
        ctx.set_font_size(size);
        ctx.set_source_rgba(color.0, color.1, color.2, color.3);
        ctx.move_to(x, y);
        let _ = ctx.show_text(s);
    }

    fn icon_btn(
        &mut self,
        ctx: &Context,
        x: &mut f64,
        cy: f64,
        btn: Btn,
        normal: &str,
        hover: &str,
        disabled: Option<&str>,
        enabled: bool,
    ) {
        let cx = *x + BTN_SLOT / 2.0;
        if enabled {
            let key = if self.hover == Some(btn) { hover } else { normal };
            self.icons.draw_center(ctx, key, cx, cy, ICON_SIZE);
        } else if let Some(off) = disabled {
            self.icons.draw_center(ctx, off, cx, cy, ICON_SIZE);
        }
        self.hits.push(Hit {
            rect: (*x as i16, (cy - BTN_SLOT / 2.0) as i16, BTN_SLOT as i16, BTN_SLOT as i16),
            btn,
            index: 0,
        });
        *x += BTN_SLOT;
    }

    fn icon_right(
        &mut self,
        ctx: &Context,
        mut rx: f64,
        cy: f64,
        btn: Btn,
        normal: &str,
        hover: &str,
        disabled: Option<&str>,
        enabled: bool,
    ) -> f64 {
        rx -= BTN_SLOT;
        let cx = rx + BTN_SLOT / 2.0;
        if enabled {
            let key = if self.hover == Some(btn) { hover } else { normal };
            self.icons.draw_center(ctx, key, cx, cy, ICON_SIZE);
        } else if let Some(off) = disabled {
            self.icons.draw_center(ctx, off, cx, cy, ICON_SIZE);
        }
        self.hits.push(Hit {
            rect: (rx as i16, (cy - BTN_SLOT / 2.0) as i16, BTN_SLOT as i16, BTN_SLOT as i16),
            btn,
            index: 0,
        });
        rx
    }

    /// 右对齐的纯文字按钮（官方的倍速、清晰度都是这种：平时无底色，hover 才有淡块）
    fn text_btn_right(&mut self, ctx: &Context, rx: f64, cy: f64, btn: Btn, label: &str) -> f64 {
        let tw = self.text_width(ctx, label, FONT_CN);
        let bw = (tw + 32.0).max(BTN_SLOT);
        let x = rx - bw;
        let hovered = self.hover == Some(btn);
        if hovered {
            ctx.new_path();
            style::rounded_rect(ctx, x + 2.0, cy - 18.0, bw - 4.0, 36.0, 8.0);
            ctx.set_source_rgba(1.0, 1.0, 1.0, 0.10);
            let _ = ctx.fill();
        }
        let color = if hovered { (1.0, 1.0, 1.0, 1.0) } else { FG };
        self.text_a(ctx, label, x + (bw - tw) / 2.0, cy + FONT_CN / 2.8, FONT_CN, color);
        self.hits.push(Hit {
            rect: (x as i16, (cy - 18.0) as i16, bw as i16, 36),
            btn,
            index: 0,
        });
        x
    }

    fn episode_order(&self, snap: &Snapshot) -> Vec<usize> {
        let mut indices: Vec<usize> = (0..snap.episodes.len()).collect();
        if self.episode_desc {
            indices.reverse();
        }
        indices
    }

    fn episode_items(&self, snap: &Snapshot, indices: &[usize]) -> Vec<MenuItem> {
        indices.iter().filter_map(|&i| {
            let (label, selected) = snap.episodes.get(i)?;
            let shown = if self.episode_show_file {
                snap.episode_files.get(i).filter(|s| !s.is_empty()).unwrap_or(label)
            } else {
                label
            };
            let (label, sub) = split_label(shown);
            Some(MenuItem { label, sub, selected: *selected })
        }).collect()
    }

    // ------------------------------------------------------------------ menu

    pub fn open_menu(&mut self, conn: &RustConnection, kind: MenuKind, snap: &Snapshot) {
        let indices = if kind == MenuKind::Episode {
            self.episode_order(snap)
        } else {
            Vec::new()
        };
        let items = if kind == MenuKind::Episode {
            self.episode_items(snap, &indices)
        } else {
            build_items(kind, snap)
        };
        let indices = if indices.is_empty() && kind != MenuKind::Episode {
            (0..items.len()).collect()
        } else {
            indices
        };
        let (mw, mh) = match kind {
            MenuKind::More => (PANEL_W, PANEL_H),
            MenuKind::Info => (INFO_POPUP_W, self.info_height(snap)),
            MenuKind::Volume => (VOL_POPUP_W, VOL_POPUP_H),
            MenuKind::Speed | MenuKind::Quality => {
                (NARROW_POPUP_W, popup_auto_h(&items, kind))
            }
            _ => (POPUP_W, popup_auto_h(&items, kind)),
        };
        // 官方：小弹层底边贴控制栏顶、水平中心对准触发按钮中心；
        // 设置面板在窗口内居中。
        let (x, y) = if kind == MenuKind::More {
            let wh = self.window_height.max(self.height);
            (
                self.abs_x + (self.width as i16 - mw as i16) / 2,
                self.abs_y + self.height as i16 - wh as i16 + (wh as i16 - mh as i16) / 2,
            )
        } else if kind == MenuKind::Volume {
            // 对准喇叭按钮中心，而不是点击落点；不然点在图标边缘会歪出去。
            let center = self.button_center(Btn::Volume).unwrap_or(self.anchor_x);
            let max_x = (self.abs_x + self.width as i16 - mw as i16).max(self.abs_x);
            (
                (self.abs_x + center - mw as i16 / 2).clamp(self.abs_x, max_x),
                self.abs_y - mh as i16,
            )
        } else {
            (
                (self.abs_x + self.anchor_x - mw as i16 / 2)
                    .clamp(self.abs_x, self.abs_x + self.width as i16 - mw as i16),
                self.abs_y - mh as i16,
            )
        };
        self.menu_x = x;
        self.menu_y = y;
        let _ = conn.configure_window(
            self.menu_win,
            &x11rb::protocol::xproto::ConfigureWindowAux::new()
                .x(x as i32)
                .y(y as i32)
                .width(mw as u32)
                .height(mh as u32),
        );
        self.menu_hover = None;
        self.scroll = 0.0;
        self.scroll_max = 0.0;
        self.page = 0;
        self.panel_drag = None;
        self.menu_drag = None;
        self.last_slider_draw = None;
        self.volume_drag = None;
        self.volume_active = false;
        self.volume_released_at = None;
        self.info_copied_at = None;
        self.hover_menu = false;
        self.leave_at = None;
        if kind == MenuKind::SubtitleSearch && !self.search_prefilled {
            self.search_query = snap.video_name.clone();
            self.search_prefilled = true;
        }
        if kind == MenuKind::SubtitleAdd {
            self.nas_path.clear();
        }
        if kind == MenuKind::More {
            eprintln!("[bar] 设置面板打开（{}x{}）", PANEL_W, PANEL_H);
        } else if kind == MenuKind::Volume {
            eprintln!("[bar] 音量弹层打开（{}x{}）", mw, mh);
        }
        // 列表类弹层记一行实际标签，排查「全是字幕一/二」和条数时看这一行
        match kind {
            MenuKind::Subtitle => eprintln!(
                "[bar] 字幕弹层 {} 项：{:?}",
                items.len(),
                items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>()
            ),
            MenuKind::Audio => eprintln!(
                "[bar] 音轨弹层 {} 项：{:?}",
                items.len(),
                items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>()
            ),
            MenuKind::SubtitleSearch => eprintln!(
                "[bar] 在线字幕弹层打开（词={} 结果={} 条）",
                self.search_query,
                items.len()
            ),
            MenuKind::SubtitleAdd => eprintln!("[bar] 添加字幕菜单打开（本地 / NAS / 在线搜索）"),
            MenuKind::SubtitleAdjust => eprintln!(
                "[bar] 字幕调整面板打开（延迟={}s 字号={}%）",
                snap.subtitle_offset, snap.subtitle_size
            ),
            _ => {}
        }
        self.menu = Some(MenuState { kind, items, indices, w: mw, h: mh });
        let _ = conn.map_window(self.menu_win);
        let _ = conn.configure_window(
            self.menu_win,
            &x11rb::protocol::xproto::ConfigureWindowAux::new()
                .stack_mode(x11rb::protocol::xproto::StackMode::ABOVE),
        );
        let _ = conn.flush();
        self.draw_menu(conn);
    }

    fn draw_menu(&mut self, conn: &RustConnection) {
        let (mw, mh, kind) = match self.menu.as_ref() {
            Some(m) => (m.w as i32, m.h as i32, m.kind),
            None => return,
        };
        let mut surface = match ImageSurface::create(Format::ARgb32, mw, mh) {
            Ok(s) => s,
            Err(_) => return,
        };
        self.menu_hits.clear();
        {
            let ctx = Context::new(&surface).unwrap_or_else(|_| panic!("cairo context"));
            // 容器：官方 QWidget#widLiveBase —— rgba(0,0,0,0.85) 叠底、
            // 8px 圆角、1px rgba(179,193,205,0.15) 描边。
            // 视频信息面板按用户要求单独用 0.9 不透明度。
            let bg = if kind == MenuKind::Info {
                style::popup_bg_alpha(0.9)
            } else {
                style::popup_bg()
            };
            ctx.set_source_rgb(bg.0, bg.1, bg.2);
            let _ = ctx.paint();
            ctx.set_line_width(1.0);
            ctx.set_source_rgba(
                style::POPUP_BORDER.0,
                style::POPUP_BORDER.1,
                style::POPUP_BORDER.2,
                style::POPUP_BORDER.3,
            );
            style::rounded_rect(&ctx, 0.5, 0.5, mw as f64 - 1.0, mh as f64 - 1.0, style::POPUP_RADIUS);
            let _ = ctx.stroke();

            if kind == MenuKind::Volume {
                self.draw_volume_popup(&ctx, mw, mh);
            } else if kind == MenuKind::More {
                let snap = self.last.clone().unwrap_or_default();
                self.draw_config(&ctx, &snap, mw, mh);
            } else if kind == MenuKind::SubtitleSearch {
                let snap = self.last.clone().unwrap_or_default();
                self.draw_sub_search(&ctx, &snap, mw, mh);
            } else if kind == MenuKind::SubtitleAdd {
                self.draw_sub_add(&ctx, mw);
            } else if kind == MenuKind::SubtitleAdjust {
                let snap = self.last.clone().unwrap_or_default();
                self.draw_sub_adjust(&ctx, &snap, mw, mh);
            } else if kind == MenuKind::SkipSetting {
                let snap = self.last.clone().unwrap_or_default();
                self.draw_skip_setting(&ctx, &snap, mw, mh);
            } else if kind == MenuKind::Info {
                let snap = self.last.clone().unwrap_or_default();
                self.draw_info(&ctx, &snap, mw, mh);
            } else {
                let snap = self.last.clone().unwrap_or_default();
                let items = self.menu.as_ref().map(|m| m.items.clone()).unwrap_or_default();
                let mut top = POPUP_PAD;
                if kind == MenuKind::Subtitle {
                    top = self.draw_sub_header(&ctx, mw);
                } else if kind == MenuKind::Episode {
                    self.text_a(&ctx, "选集", 16.0, 27.0, FONT_CN, style::LABEL_HI);
                    self.small_button(&ctx, if self.episode_desc { "降序" } else { "升序" }, 92.0, 10.0, 52.0, 28.0, Btn::EpisodeSort, 0, false);
                    self.small_button(&ctx, if self.episode_show_file { "文件名" } else { "序号" }, 150.0, 10.0, 58.0, 28.0, Btn::EpisodeFile, 0, false);
                    self.small_button(&ctx, "片头片尾", 214.0, 10.0, 94.0, 28.0, Btn::EpisodeSkip, 0, false);
                    top = 48.0;
                }
                // 可见区：标题栏/搜索条以下到容器底，留 8px 内边距
                let bottom = mh as f64 - POPUP_PAD;
                let visible = (bottom - top).max(1.0);
                let total: f64 = items.iter().map(row_h).sum();
                self.scroll_max = (total - visible).max(0.0);
                if self.scroll > self.scroll_max {
                    self.scroll = self.scroll_max;
                }
                if self.scroll < 0.0 {
                    self.scroll = 0.0;
                }
                // 只在这个矩形里画，超出的部分被裁掉（以前是直接画出弹层外）
                ctx.save().ok();
                ctx.rectangle(0.0, top, mw as f64, visible);
                let _ = ctx.clip();
                let mut y = top - self.scroll;
                for (i, it) in items.iter().enumerate() {
                    let h = row_h(it);
                    // 完全在可视区外的行不用画
                    if y + h < top {
                        y += h;
                        continue;
                    }
                    if y > bottom {
                        break;
                    }
                    let hovered = self.menu_hover == Some(i);
                    if hovered {
                        ctx.new_path();
                        style::rounded_rect(&ctx, 6.0, y + 2.0, mw as f64 - 12.0, h - 4.0, 6.0);
                        ctx.set_source_rgba(1.0, 1.0, 1.0, 0.06);
                        let _ = ctx.fill();
                    }
                    let main_cy = if it.sub.is_some() { y + 23.5 } else { y + h / 2.0 };
                    let vis_top = y.max(top);
                    let vis_bot = (y + h).min(bottom);
                    radio(&ctx, RADIO_X, main_cy, it.selected);
                    let color = if it.selected || hovered {
                        (1.0, 1.0, 1.0, 1.0)
                    } else {
                        (0.91, 0.91, 0.91, 1.0)
                    };
                    let deletable = kind == MenuKind::Subtitle
                        && snap.subtitle_delete.get(i).copied().flatten().is_some();
                    let right_pad = if deletable { 48.0 } else { 16.0 };
                    let mut t = it.label.clone();
                    while self.text_width(&ctx, &t, FONT_CN) > mw as f64 - TEXT_X - right_pad
                        && t.chars().count() > 2
                    {
                        let cut = t
                            .char_indices()
                            .nth(t.chars().count().saturating_sub(2))
                            .map(|(c, _)| c)
                            .unwrap_or(0);
                        t.truncate(cut);
                        t.push('…');
                    }
                    self.text_a(&ctx, &t, TEXT_X, main_cy + FONT_CN / 2.8, FONT_CN, color);
                    if let Some(sub) = it.sub.as_ref() {
                        // 收窄后的弹层也要保证副标题不出界（画质码流串较长）。
                        let sub = self.fit_text(&ctx, sub, mw as f64 - TEXT_X - 16.0, FONT_SUB);
                        self.text_a(
                            &ctx,
                            &sub,
                            TEXT_X,
                            y + 50.5 + FONT_SUB / 2.8,
                            FONT_SUB,
                            style::SUB_FG,
                        );
                    }
                    if deletable {
                        let dx = mw as f64 - 28.0;
                        let cy = main_cy;
                        ctx.set_line_width(1.4);
                        ctx.set_source_rgba(0.75, 0.77, 0.82, 0.85);
                        ctx.rectangle(dx - 6.0, cy - 7.0, 12.0, 10.0);
                        let _ = ctx.stroke();
                        ctx.move_to(dx - 4.0, cy - 10.0);
                        ctx.line_to(dx + 4.0, cy - 10.0);
                        ctx.move_to(dx - 3.0, cy - 12.0);
                        ctx.line_to(dx + 3.0, cy - 12.0);
                        let _ = ctx.stroke();
                        self.menu_hits.push(Hit {
                            rect: ((dx - 18.0) as i16, vis_top as i16, 36, (vis_bot - vis_top) as i16),
                            btn: Btn::SubDelete,
                            index: i,
                        });
                    }
                    // 命中区也要裁：半截露出来的行只在下半部分可点，
                    // 否则点到标题栏/搜索条上会误选中第一行
                    if vis_bot > vis_top {
                        self.menu_hits.push(Hit {
                            rect: (6, vis_top as i16, (mw - 12 - if deletable { 42 } else { 0 }) as i16, (vis_bot - vis_top) as i16),
                            btn: Btn::MenuItem,
                            index: i,
                        });
                    }
                    y += h;
                }
                ctx.restore().ok();
                if self.scroll_max > 0.0 {
                    self.draw_scrollbar(&ctx, mw as f64, top, visible, total);
                }
            }
        }
        let (w, h) = match self.menu.as_ref() {
            Some(m) => (m.w, m.h),
            None => return,
        };
        self.blit(conn, &mut surface, self.menu_win, w, h);
    }

    fn info_height(&self, snap: &Snapshot) -> u16 {
        let Ok(surface) = ImageSurface::create(Format::ARgb32, 1, 1) else {
            return INFO_POPUP_H;
        };
        let Ok(ctx) = Context::new(&surface) else {
            return INFO_POPUP_H;
        };
        info_panel_height(&ctx, snap)
    }

    fn draw_info(&mut self, ctx: &Context, snap: &Snapshot, mw: i32, mh: i32) {
        self.small_button(ctx, "×", mw as f64 - 44.0, 12.0, 30.0, 30.0, Btn::MenuClose, 0, false);
        self.text_a(ctx, "视频信息", 20.0, 33.0, FONT_CN, style::LABEL_HI);
        let title = if snap.title.is_empty() { "未知视频" } else { &snap.title };
        let mut y = 64.0;
        for line in wrap(ctx, title, mw as f64 - 40.0, FONT_CN).iter().take(2) {
            self.text_a(ctx, line, 20.0, y, FONT_CN, FG);
            y += 22.0;
        }
        self.text_a(ctx, &snap.engine_version, 20.0, y, FONT_SUB, style::SUB_FG);
        y += 30.0;
        if snap.media_info.is_empty() {
            self.text_a(ctx, "引擎暂未报告编码信息", 20.0, y, FONT_SUB, style::SUB_FG);
        }
        for (label, value) in snap.media_info.iter().take(14) {
            self.text_a(ctx, label, 20.0, y, FONT_SUB, style::SUB_FG);
            let lines = wrap(ctx, value, mw as f64 - 146.0, FONT_CN);
            for (i, line) in lines.iter().enumerate() {
                self.text_a(ctx, line, 126.0, y, FONT_CN, FG);
                if i + 1 < lines.len() {
                    y += 22.0;
                }
            }
            y += 25.0;
        }
        let (bx, by, bw, bh) = (mw as f64 - 132.0, mh as f64 - 48.0, 112.0, 32.0);
        let copied = self
            .info_copied_at
            .map(|at| at.elapsed() < Duration::from_millis(1500))
            .unwrap_or(false);
        // Info 页只有关闭叉（MenuClose）和这个按钮；命中按钮时 index=0。
        let hovered = self.menu_hover == Some(0);
        ctx.new_path();
        style::rounded_rect(ctx, bx, by, bw, bh, 6.0);
        let alpha = if copied {
            1.0
        } else if hovered {
            0.92
        } else {
            0.75
        };
        ctx.set_source_rgba(ACCENT.0, ACCENT.1, ACCENT.2, alpha);
        let _ = ctx.fill();
        let label = if copied { "已复制" } else { "复制全部信息" };
        let tw = self.text_width(ctx, label, FONT_CN);
        self.text_a(
            ctx,
            label,
            bx + (bw - tw) / 2.0,
            by + bh / 2.0 + FONT_CN / 2.8,
            FONT_CN,
            (1.0, 1.0, 1.0, 1.0),
        );
        self.menu_hits.push(Hit { rect: (bx as i16, by as i16, bw as i16, bh as i16), btn: Btn::InfoCopy, index: 0 });
    }

    /// 音量弹层：窄面板中间一条竖轨，0% 在底、100% 在顶。
    /// 手柄和填充都优先用 `volume_drag`，拖动时不等主进程回包。
    fn draw_volume_popup(&mut self, ctx: &Context, mw: i32, mh: i32) {
        let volume = self
            .volume_drag
            .or_else(|| self.last.as_ref().map(|s| s.volume))
            .unwrap_or(0)
            .clamp(0, 100);
        let cx = mw as f64 / 2.0;
        let (top, bottom) = volume_track_y(mh as u16);

        let label = format!("{}%", volume);
        let tw = self.text_width(ctx, &label, FONT_SMALL);
        // 百分比基线和手柄顶端之间留 9px（42 - 16 - 7），别贴在一起。
        self.text_a(ctx, &label, cx - tw / 2.0, top - 16.0, FONT_SMALL, FG);

        ctx.new_path();
        style::rounded_rect(
            ctx,
            cx - VOL_TRACK_W / 2.0,
            top,
            VOL_TRACK_W,
            bottom - top,
            VOL_TRACK_W / 2.0,
        );
        ctx.set_source_rgba(1.0, 1.0, 1.0, 0.15);
        let _ = ctx.fill();

        let cy = volume_to_y(volume, mh as u16);
        if cy < bottom {
            ctx.new_path();
            style::rounded_rect(
                ctx,
                cx - VOL_TRACK_W / 2.0,
                cy,
                VOL_TRACK_W,
                bottom - cy,
                VOL_TRACK_W / 2.0,
            );
            ctx.set_source_rgb(ACCENT.0, ACCENT.1, ACCENT.2);
            let _ = ctx.fill();
        }

        ctx.new_path();
        let _ = ctx.arc(cx, cy, 7.0, 0.0, std::f64::consts::TAU);
        ctx.set_source_rgb(1.0, 1.0, 1.0);
        let _ = ctx.fill();

        self.menu_hits.push(Hit {
            rect: (
                (cx - 18.0) as i16,
                (top - 12.0) as i16,
                36,
                (bottom - top + 24.0) as i16,
            ),
            btn: Btn::VolumeSlider,
            index: 0,
        });
    }

    /// 字幕弹层头部：`搜索` 药丸 + `+ 添加` + `调整`，下方 1px 分隔线。
    /// 返回列表起始 y。
    fn draw_sub_header(&mut self, ctx: &Context, mw: i32) -> f64 {
        let (pw, ph, py) = (96.0, 30.0, 13.0);
        ctx.new_path();
        style::rounded_rect(ctx, 20.0, py, pw, ph, 15.0);
        ctx.set_source_rgba(1.0, 1.0, 1.0, 0.14);
        let _ = ctx.fill();
        self.text_a(ctx, "搜索", 50.0, py + ph / 2.0 + FONT_CN / 2.8, FONT_CN, (1.0, 1.0, 1.0, 1.0));
        self.text_a(ctx, "+ 添加", 136.0, py + ph / 2.0 + FONT_CN / 2.8, FONT_CN, style::LABEL_HI);
        self.text_a(ctx, "调整", 232.0, py + ph / 2.0 + FONT_CN / 2.8, FONT_CN, style::LABEL_HI);
        self.menu_hits.push(Hit { rect: (20, py as i16, pw as i16, ph as i16), btn: Btn::SubSearch, index: 0 });
        self.menu_hits.push(Hit { rect: (130, py as i16, 66, ph as i16), btn: Btn::SubAdd, index: 0 });
        self.menu_hits.push(Hit { rect: (226, py as i16, 60, ph as i16), btn: Btn::SubAdjust, index: 0 });
        ctx.set_source_rgba(
            style::DIVIDER.0,
            style::DIVIDER.1,
            style::DIVIDER.2,
            style::DIVIDER.3,
        );
        ctx.rectangle(0.0, HEAD_H, mw as f64, 1.0);
        let _ = ctx.fill();
        HEAD_H + POPUP_PAD
    }

    /// 按像素宽截断文字，弹层行/按钮都用同一套省略号规则。
    fn fit_text(&self, ctx: &Context, s: &str, max_w: f64, size: f64) -> String {
        let mut t = s.to_string();
        while self.text_width(ctx, &t, size) > max_w && t.chars().count() > 2 {
            let cut = t
                .char_indices()
                .nth(t.chars().count().saturating_sub(2))
                .map(|(c, _)| c)
                .unwrap_or(0);
            t.truncate(cut);
            t.push('…');
        }
        t
    }

    /// 通用小按钮（搜索 / 返回 / ± / 重置）。
    fn small_button(
        &mut self,
        ctx: &Context,
        label: &str,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        btn: Btn,
        index: usize,
        highlighted: bool,
    ) {
        ctx.new_path();
        style::rounded_rect(ctx, x, y, w, h, h / 2.0);
        ctx.set_source_rgba(
            1.0,
            1.0,
            1.0,
            if highlighted { 0.25 } else { 0.14 },
        );
        let _ = ctx.fill();
        let t = self.fit_text(ctx, label, w - 8.0, FONT_CN - 1.0);
        self.text_a(
            ctx,
            &t,
            x + (w - self.text_width(ctx, &t, FONT_CN - 1.0)) / 2.0,
            y + h / 2.0 + (FONT_CN - 1.0) / 2.8,
            FONT_CN - 1.0,
            (1.0, 1.0, 1.0, 1.0),
        );
        self.menu_hits.push(Hit {
            rect: (x as i16, y as i16, w as i16, h as i16),
            btn,
            index,
        });
    }

    /// 在线字幕搜索：返回 + 搜索框 + 搜索按钮 + 结果列表。
    fn draw_sub_search(&mut self, ctx: &Context, snap: &Snapshot, mw: i32, mh: i32) {
        let (px, py, pw, ph) = (44.0, 8.0, 164.0, 30.0);
        self.small_button(ctx, "‹", 10.0, py, 26.0, ph, Btn::SubBack, 0, self.menu_hover == Some(usize::MAX - 1));
        ctx.new_path();
        style::rounded_rect(ctx, px, py, pw, ph, 8.0);
        ctx.set_source_rgba(1.0, 1.0, 1.0, 0.10);
        let _ = ctx.fill();
        let shown = self.fit_text(ctx, &self.search_query, pw - 16.0, FONT_SMALL);
        self.text_a(ctx, &shown, px + 8.0, py + ph / 2.0 + FONT_SMALL / 2.8, FONT_SMALL, FG);
        // 光标：搜索框聚焦时给一条竖线，让「能打字」看得出来
        ctx.new_path();
        ctx.set_source_rgba(0.44, 0.55, 1.0, 0.9);
        ctx.rectangle(px + 8.0 + self.text_width(ctx, &shown, FONT_SMALL) + 1.0, py + 7.0, 1.5, ph - 14.0);
        let _ = ctx.fill();
        self.menu_hits.push(Hit {
            rect: (px as i16, py as i16, pw as i16, ph as i16),
            btn: Btn::SubSearchGo,
            index: usize::MAX - 1,
        });
        self.small_button(
            ctx,
            "搜索",
            238.0,
            py,
            66.0,
            ph,
            Btn::SubSearchGo,
            0,
            self.menu_hover == Some(0),
        );

        self.text_a(ctx, &snap.subtitle_search_status, 14.0, 53.0 + FONT_SUB / 2.8, FONT_SUB, style::SUB_FG);
        ctx.set_source_rgba(
            style::DIVIDER.0, style::DIVIDER.1, style::DIVIDER.2, style::DIVIDER.3,
        );
        ctx.rectangle(0.0, 68.0, mw as f64, 1.0);
        let _ = ctx.fill();

        let top = 76.0;
        let bottom = mh as f64 - POPUP_PAD;
        let items = self.menu.as_ref().map(|m| m.items.clone()).unwrap_or_default();
        ctx.save().ok();
        ctx.rectangle(0.0, top, mw as f64, bottom - top);
        let _ = ctx.clip();
        let mut y = top - self.scroll;
        for (i, it) in items.iter().enumerate() {
            let h = ROW_1;
            if y + h < top {
                y += h;
                continue;
            }
            if y > bottom {
                break;
            }
            let hovered = self.menu_hover == Some(i);
            if hovered {
                ctx.new_path();
                style::rounded_rect(ctx, 6.0, y + 2.0, mw as f64 - 12.0, h - 4.0, 6.0);
                ctx.set_source_rgba(1.0, 1.0, 1.0, 0.06);
                let _ = ctx.fill();
            }
            let label = self.fit_text(ctx, &it.label, mw as f64 - TEXT_X - 42.0, FONT_CN);
            self.text_a(ctx, &label, TEXT_X, y + 20.0 + FONT_CN / 2.8, FONT_CN, FG);
            if let Some(sub) = it.sub.as_ref() {
                let sub = self.fit_text(ctx, sub, mw as f64 - TEXT_X - 42.0, FONT_SUB);
                self.text_a(ctx, &sub, TEXT_X, y + 36.0 + FONT_SUB / 2.8, FONT_SUB, style::SUB_FG);
            }
            self.text_a(ctx, "›", mw as f64 - 24.0, y + h / 2.0 + FONT_CN / 2.8, FONT_CN, style::LABEL_HI);
            let vis_top = y.max(top);
            let vis_bot = (y + h).min(bottom);
            if vis_bot > vis_top {
                self.menu_hits.push(Hit {
                    rect: (6, vis_top as i16, (mw - 12) as i16, (vis_bot - vis_top) as i16),
                    btn: Btn::SubResult,
                    index: i,
                });
            }
            y += h;
        }
        ctx.restore().ok();
        let total = items.len() as f64 * ROW_1;
        let visible = bottom - top;
        self.scroll_max = (total - visible).max(0.0);
        if self.scroll_max > 0.0 {
            self.draw_scrollbar(ctx, mw as f64, top, visible, total);
        }
    }

    /// 「+ 添加」菜单：本地文件 / NAS 路径 / 在线搜索（官方三个入口）。
    fn draw_sub_add(&mut self, ctx: &Context, mw: i32) {
        self.text_a(ctx, "添加字幕", 16.0, 27.0, FONT_CN, style::LABEL_HI);
        let rows = [
            ("电脑字幕文件", Btn::SubAddLocal, 0usize),
            ("NAS 字幕文件", Btn::SubAddNas, 1),
            ("在线搜索字幕", Btn::SubAddOnline, 2),
        ];
        let ys = [48.0, 88.0, 168.0];
        for ((label, btn, idx), y) in rows.iter().zip(ys.iter()) {
            let hovered = self.menu_hover == Some(*idx);
            if hovered {
                ctx.new_path();
                style::rounded_rect(ctx, 8.0, *y, mw as f64 - 16.0, 36.0, 6.0);
                ctx.set_source_rgba(1.0, 1.0, 1.0, 0.08);
                let _ = ctx.fill();
            }
            self.text_a(ctx, label, 20.0, *y + 18.0 + FONT_CN / 2.8, FONT_CN, FG);
            self.menu_hits.push(Hit {
                rect: (8, *y as i16, (mw - 16) as i16, 36),
                btn: *btn,
                index: *idx,
            });
        }
        // NAS 路径输入框：官方走 NAS 文件选择器，这里按同一条 10/2 协议让用户填路径
        ctx.new_path();
        style::rounded_rect(ctx, 12.0, 132.0, mw as f64 - 24.0, 30.0, 6.0);
        ctx.set_source_rgba(1.0, 1.0, 1.0, 0.10);
        let _ = ctx.fill();
        let placeholder = if self.nas_path.is_empty() {
            "输入 NAS 字幕路径（如 /影视/第01集.chs.srt）"
        } else {
            &self.nas_path
        };
        let shown = self.fit_text(ctx, placeholder, mw as f64 - 48.0, FONT_SMALL);
        self.text_a(ctx, &shown, 20.0, 147.0 + FONT_SMALL / 2.8, FONT_SMALL, style::SUB_FG);
        self.menu_hits.push(Hit {
            rect: (12, 132, (mw - 24) as i16, 30),
            btn: Btn::SubAddNas,
            index: 1,
        });
        let _ = mw;
    }

    /// 字幕「调整」：延迟 / 字号 / 位置 / 颜色，布局对应官方 SubtitleSetPopup。
    fn draw_sub_adjust(&mut self, ctx: &Context, snap: &Snapshot, mw: i32, _mh: i32) {
        self.small_button(ctx, "‹", 10.0, 8.0, 26.0, 30.0, Btn::SubBack, 0, false);
        self.text_a(ctx, "字幕调整", 52.0, 23.0 + FONT_CN / 2.8, FONT_CN, style::LABEL_HI);
        ctx.set_source_rgba(
            style::DIVIDER.0, style::DIVIDER.1, style::DIVIDER.2, style::DIVIDER.3,
        );
        ctx.rectangle(0.0, 50.0, mw as f64, 1.0);
        let _ = ctx.fill();

        let rows = [
            ("字幕延迟", format!("{:.1}s", snap.subtitle_offset)),
            ("字幕字号", format!("{}%", snap.subtitle_size)),
        ];
        for (row, (label, value)) in rows.iter().enumerate() {
            let y = 62.0 + row as f64 * 54.0;
            self.text_a(ctx, label, 18.0, y + 12.0 + FONT_CN / 2.8, FONT_CN, FG);
            self.small_button(ctx, "−", 150.0, y, 38.0, 34.0, Btn::SubStep, row * 2, self.menu_hover == Some(row * 2));
            self.text_a(ctx, value, 196.0, y + 17.0 + FONT_CN / 2.8, FONT_CN, FG);
            self.small_button(ctx, "+", 252.0, y, 38.0, 34.0, Btn::SubStep, row * 2 + 1, self.menu_hover == Some(row * 2 + 1));
        }
        let pos = ["顶部", "居中", "底部"][snap.subtitle_position.min(2)];
        self.text_a(ctx, "字幕位置", 18.0, 176.0 + FONT_CN / 2.8, FONT_CN, FG);
        self.small_button(ctx, pos, 148.0, 164.0, 142.0, 34.0, Btn::SubCycle, 2, self.menu_hover == Some(2));

        let color = ["白色", "黄色", "青色", "绿色"][snap.subtitle_color.min(3)];
        self.text_a(ctx, "字幕颜色", 18.0, 226.0 + FONT_CN / 2.8, FONT_CN, FG);
        self.small_button(ctx, color, 148.0, 214.0, 142.0, 34.0, Btn::SubCycle, 3, self.menu_hover == Some(3));

        self.small_button(ctx, "恢复默认", 18.0, 274.0, 120.0, 34.0, Btn::SubReset, 0, self.menu_hover == Some(usize::MAX - 2));
        self.text_a(ctx, "字幕设置会随播放进度保存到 NAS", 18.0, 330.0 + FONT_SUB / 2.8, FONT_SUB, style::SUB_FG);
    }

    /// 片头片尾设置：对应官方 VideoListPopup 的 IntroOutroSetting。
    fn draw_skip_setting(&mut self, ctx: &Context, snap: &Snapshot, mw: i32, _mh: i32) {
        self.small_button(ctx, "‹", 10.0, 8.0, 26.0, 30.0, Btn::SubBack, 0, false);
        self.text_a(ctx, "片头片尾", 52.0, 23.0 + FONT_CN / 2.8, FONT_CN, style::LABEL_HI);
        ctx.set_source_rgba(
            style::DIVIDER.0, style::DIVIDER.1, style::DIVIDER.2, style::DIVIDER.3,
        );
        ctx.rectangle(0.0, 50.0, mw as f64, 1.0);
        let _ = ctx.fill();
        let rows = [
            ("片头之前", snap.skip_previous),
            ("片头结束", snap.skip_start),
            ("片尾开始", snap.skip_end),
        ];
        for (row, (label, value)) in rows.iter().enumerate() {
            let y = 66.0 + row as f64 * 52.0;
            self.text_a(ctx, label, 18.0, y + 17.0 + FONT_CN / 2.8, FONT_CN, FG);
            self.small_button(ctx, "−", 142.0, y, 34.0, 34.0, Btn::SkipStep, row * 2, false);
            self.text_a(ctx, &format!("{value:.0}s"), 188.0, y + 17.0 + FONT_CN / 2.8, FONT_CN, FG);
            self.small_button(ctx, "+", 252.0, y, 34.0, 34.0, Btn::SkipStep, row * 2 + 1, false);
        }
        self.text_a(ctx, "显示预览", 18.0, 239.0, FONT_CN, FG);
        self.small_button(
            ctx,
            if snap.skip_preview { "开" } else { "关" },
            220.0,
            218.0,
            66.0,
            34.0,
            Btn::SkipStep,
            6,
            snap.skip_preview,
        );
        self.small_button(ctx, "保存", 112.0, 266.0, 96.0, 30.0, Btn::SkipSave, 0, false);
    }

    /// 官方设置面板：720×490，左栏 178 九分组 + 右栏内容。
    fn draw_config(&mut self, ctx: &Context, snap: &Snapshot, mw: i32, mh: i32) {
        let pw = mw as f64;
        // 标题栏
        self.text_a(ctx, "播放设置", 25.0, HEAD_H / 2.0 + FONT_CN / 2.8, FONT_CN, style::LABEL_HI);
        ctx.set_source_rgba(
            style::DIVIDER.0,
            style::DIVIDER.1,
            style::DIVIDER.2,
            style::DIVIDER.3,
        );
        ctx.rectangle(0.0, HEAD_H, pw, 1.0);
        let _ = ctx.fill();
        let close_hover = self.menu_hover == Some(usize::MAX);
        let (cx, cy) = (pw - 30.0, HEAD_H / 2.0);
        if close_hover {
            ctx.new_path();
            let _ = ctx.arc(cx, cy, 12.0, 0.0, std::f64::consts::TAU);
            ctx.set_source_rgba(1.0, 1.0, 1.0, 0.10);
            let _ = ctx.fill();
        }
        ctx.new_path();
        ctx.set_line_width(1.6);
        ctx.set_source_rgba(1.0, 1.0, 1.0, if close_hover { 1.0 } else { 0.78 });
        ctx.move_to(cx - 6.0, cy - 6.0);
        ctx.line_to(cx + 6.0, cy + 6.0);
        ctx.move_to(cx + 6.0, cy - 6.0);
        ctx.line_to(cx - 6.0, cy + 6.0);
        let _ = ctx.stroke();
        self.menu_hits.push(Hit {
            rect: ((pw - 46.0) as i16, 10, 32, (HEAD_H - 20.0) as i16),
            btn: Btn::MenuClose,
            index: 0,
        });

        // 左栏
        let mut y = 95.5;
        let group_h = ITEM_H.min((mh as f64 - 130.0) / GROUPS.len() as f64);
        for (i, name) in GROUPS.iter().enumerate() {
            let selected = i == self.page;
            if selected {
                ctx.new_path();
                style::rounded_rect(ctx, 12.0, y - group_h / 2.0 + 2.0, SIDE_W - 25.0, group_h - 4.0, 6.0);
                ctx.set_source_rgba(ACCENT.0, ACCENT.1, ACCENT.2, 0.16);
                let _ = ctx.fill();
            }
            let color = if selected {
                (0.44, 0.55, 1.0, 1.0)
            } else {
                (0.91, 0.91, 0.91, 1.0)
            };
            self.text_a(ctx, name, 25.0, y + FONT_CN / 2.8, FONT_CN, color);
            self.menu_hits.push(Hit {
                rect: (8, (y - group_h / 2.0 + 1.0) as i16, (SIDE_W - 16.0) as i16, (group_h - 2.0) as i16),
                btn: Btn::MenuGroup,
                index: i,
            });
            y += group_h;
        }
        ctx.set_source_rgba(
            style::DIVIDER.0,
            style::DIVIDER.1,
            style::DIVIDER.2,
            style::DIVIDER.3,
        );
        ctx.rectangle(SIDE_W, HEAD_H, 1.0, mh as f64 - HEAD_H);
        let _ = ctx.fill();

        // 右栏标题 + 分隔线
        self.text_a(
            ctx,
            GROUPS[self.page.min(GROUPS.len() - 1)],
            SIDE_W + CONTENT_PAD,
            95.0 + FONT_CN / 2.8,
            FONT_CN,
            (1.0, 1.0, 1.0, 1.0),
        );
        ctx.rectangle(SIDE_W + 1.0, 117.0, pw - SIDE_W - 2.0, 1.0);
        let _ = ctx.fill();

        match self.page {
            0 => self.page_radios(ctx, &AUDIO_CH, 155.0, pw, snap.set_audio_ch),
            1 => self.page_hdr(ctx, snap.set_hdr, pw, snap.engine_v4, snap.engine_version.starts_with("mpv")),
            2 => self.page_sliders(ctx, snap, pw, mh),
            3 => self.page_desc_radios(ctx, DECODE_OPTS, snap.set_decode, pw, None),
            4 => self.page_desc_radios(ctx, DEMUX_OPTS, snap.set_demux, pw, None),
            5 => self.page_steppers(ctx, snap),
            6 => self.page_shortcuts(ctx, snap, pw),
            7 => self.page_desc_radios(ctx, LOOP_OPTS, snap.set_loop_mode, pw, None),
            8 => self.page_timer(ctx, snap, pw),
            10 => self.page_spherical(ctx, snap, pw),
            _ => self.page_timer(ctx, snap, pw),
        }
    }

    /// `HDR/杜比` 页：说明当前后端的真实差异与 SDR 输出限制。
    fn page_hdr(&mut self, ctx: &Context, sel: usize, pw: f64, v4: bool, mpv: bool) {
        let note = if mpv {
            HDR_NOTE_MPV
        } else if v4 {
            HDR_NOTE_V4
        } else {
            HDR_NOTE_V3
        };
        self.page_desc_radios(ctx, HDR_OPTS, sel, pw, Some(note));
    }

    /// 单选列表（无副文案）：首行中心 y0，行距 52。
    fn page_radios(&mut self, ctx: &Context, items: &[&str], y0: f64, pw: f64, sel: usize) {
        for (i, name) in items.iter().enumerate() {
            let cy = y0 + i as f64 * 52.0;
            let selected = i == sel;
            radio(ctx, SIDE_W + 39.0, cy, selected);
            self.text_a(
                ctx,
                name,
                SIDE_W + 63.0,
                cy + FONT_CN / 2.8,
                FONT_CN,
                if selected { (1.0, 1.0, 1.0, 1.0) } else { (0.88, 0.88, 0.88, 1.0) },
            );
            self.menu_hits.push(Hit {
                rect: ((SIDE_W + 20.0) as i16, (cy - 22.0) as i16, (pw - SIDE_W - 50.0) as i16, 44),
                btn: Btn::MenuRow,
                index: 1000 + i,
            });
        }
    }

    /// 单选 + 说明文字（HDR / 解码 / 解封装 / 循环播放）。
    fn page_desc_radios(
        &mut self,
        ctx: &Context,
        items: &[(&str, &str)],
        sel: usize,
        pw: f64,
        note: Option<&str>,
    ) {
        let mut y = 132.0;
        for (i, (label, desc)) in items.iter().enumerate() {
            let selected = i == sel;
            radio(ctx, SIDE_W + 39.0, y, selected);
            self.text_a(
                ctx,
                label,
                SIDE_W + 63.0,
                y + FONT_CN / 2.8,
                FONT_CN,
                if selected { (1.0, 1.0, 1.0, 1.0) } else { (0.88, 0.88, 0.88, 1.0) },
            );
            let lines = wrap(ctx, desc, pw - SIDE_W - CONTENT_PAD - 40.0, FONT_SUB);
            for (li, line) in lines.iter().take(2).enumerate() {
                self.text_a(
                    ctx,
                    line,
                    SIDE_W + 63.0,
                    y + 24.0 + li as f64 * 19.0 + FONT_SUB / 2.8,
                    FONT_SUB,
                    style::SUB_FG,
                );
            }
            let h = 44.0 + lines.len().min(2) as f64 * 19.0;
            self.menu_hits.push(Hit {
                rect: ((SIDE_W + 20.0) as i16, (y - 22.0) as i16, (pw - SIDE_W - 50.0) as i16, h as i16),
                btn: Btn::MenuRow,
                index: 1000 + i,
            });
            y += h + 12.0;
        }
        if let Some(note) = note {
            let lines = wrap(ctx, note, pw - SIDE_W - CONTENT_PAD * 2.0, FONT_SUB);
            let mut ny = y + 6.0;
            for line in lines.iter().take(2) {
                self.text_a(ctx, line, SIDE_W + 26.0, ny, FONT_SUB, style::LABEL_HI);
                ny += 19.0;
            }
        }
    }

    /// 图像调节：四根滑杆 + 重置。滑杆值 -100..=100，中点 0 = 不变。
    fn page_sliders(&mut self, ctx: &Context, snap: &Snapshot, pw: f64, mh: i32) {
        self.slider_tracks.clear();
        let names = ["亮度", "对比度", "色调", "饱和度"];
        let mut y = 160.0;
        for (i, name) in names.iter().enumerate() {
            let v = snap.set_adjust[i].clamp(-100, 100);
            self.text_a(ctx, name, SIDE_W + 26.0, y + FONT_CN / 2.8, FONT_CN, (0.9, 0.9, 0.9, 1.0));
            let (x0, x1) = (SIDE_W + 120.0, pw - 60.0);
            ctx.new_path();
            style::rounded_rect(ctx, x0, y - 2.0, x1 - x0, 4.0, 2.0);
            ctx.set_source_rgba(1.0, 1.0, 1.0, 0.15);
            let _ = ctx.fill();
            // -100..100 线性映射到整条轨道，0 落在正中（官方默认值）
            let cx = x0 + (x1 - x0) * (v as f64 + 100.0) / 200.0;
            // 已经填过的部分用主色，和官方 sub-page 一致
            if v != 0 {
                let (fx0, fx1) = if v > 0 { (x0 + (x1 - x0) / 2.0, cx) } else { (cx, x0 + (x1 - x0) / 2.0) };
                ctx.new_path();
                style::rounded_rect(ctx, fx0, y - 2.0, (fx1 - fx0).max(1.0), 4.0, 2.0);
                ctx.set_source_rgba(ACCENT.0, ACCENT.1, ACCENT.2, 0.85);
                let _ = ctx.fill();
            }
            ctx.new_path();
            let _ = ctx.arc(cx, y, 7.0, 0.0, std::f64::consts::TAU);
            ctx.set_source_rgb(1.0, 1.0, 1.0);
            let _ = ctx.fill();
            self.text_a(
                ctx,
                &format!("{v}"),
                x1 + 14.0,
                y + FONT_CN / 2.8,
                FONT_CN,
                (0.85, 0.85, 0.85, 1.0),
            );
            self.slider_tracks.push((i, x0, x1));
            // 命中区比 4px 轨道宽，鼠标好点
            self.menu_hits.push(Hit {
                rect: ((x0 - 10.0) as i16, (y - 16.0) as i16, (x1 - x0 + 20.0) as i16, 32),
                btn: Btn::MenuSlider,
                index: 5000 + i,
            });
            y += 46.0;
        }
        let (bw, bh) = (76.0, 30.0);
        let bx = pw - 24.0 - bw;
        let by = mh as f64 - 30.0 - bh;
        ctx.new_path();
        style::rounded_rect(ctx, bx, by, bw, bh, 6.0);
        ctx.set_source_rgba(1.0, 1.0, 1.0, 0.10);
        let _ = ctx.fill();
        self.text_a(ctx, "重置", bx + 26.0, by + bh / 2.0 + FONT_CN / 2.8, FONT_CN, (0.95, 0.95, 0.95, 1.0));
        self.menu_hits.push(Hit {
            rect: (bx as i16, by as i16, bw as i16, bh as i16),
            btn: Btn::MenuReset,
            index: 5100,
        });
    }

    /// 个性化：步长设置。左右箭头快进快退、上下箭头音量都能真改。
    fn page_steppers(&mut self, ctx: &Context, snap: &Snapshot) {
        let rows = [
            ("左右箭头快进快退", format!("{:.0}s", snap.set_seek_step)),
            ("上下箭头音量调整", format!("{}%", snap.set_volume_step)),
            ("ctrl+加减号缩放窗体", format!("{}%", snap.set_zoom_step)),
        ];
        let mut y = 150.0;
        for (i, (name, val)) in rows.iter().enumerate() {
            self.text_a(ctx, name, SIDE_W + 26.0, y + FONT_CN / 2.8, FONT_CN, (0.9, 0.9, 0.9, 1.0));
            let bx = 470.0;
            let (bw, bh) = (92.0, 30.0);
            ctx.new_path();
            style::rounded_rect(ctx, bx, y - bh / 2.0, bw, bh, 6.0);
            ctx.set_source_rgba(1.0, 1.0, 1.0, 0.10);
            let _ = ctx.fill();
            self.text_a(ctx, val, bx + 40.0, y + FONT_CN / 2.8, FONT_CN, (0.95, 0.95, 0.95, 1.0));
            for (k, sign) in ["−", "+"].iter().enumerate() {
                let mx = bx + bw + 12.0 + k as f64 * 34.0;
                ctx.new_path();
                style::rounded_rect(ctx, mx, y - bh / 2.0, 30.0, bh, 6.0);
                ctx.set_source_rgba(1.0, 1.0, 1.0, 0.10);
                let _ = ctx.fill();
                self.text_a(
                    ctx,
                    sign,
                    mx + 12.0,
                    y + FONT_CN / 2.8,
                    FONT_CN,
                    (0.95, 0.95, 0.95, 1.0),
                );
                self.menu_hits.push(Hit {
                    rect: (mx as i16, (y - bh / 2.0) as i16, 30, bh as i16),
                    btn: Btn::MenuStep,
                    // 5200+ : 加；5300+ : 减
                    index: if k == 1 { 5200 + i } else { 5300 + i },
                });
            }
            y += 54.0;
        }
        self.text_a(
            ctx,
            "进度条定位",
            SIDE_W + 26.0,
            326.0 + FONT_CN / 2.8,
            FONT_CN,
            style::LABEL_HI,
        );
        for (i, label) in ["流畅（关键帧，推荐）", "精确（可能等待）"].iter().enumerate() {
            let cy = 366.0 + i as f64 * 44.0;
            let selected = snap.set_seek_exact == (i == 1);
            radio(ctx, SIDE_W + 39.0, cy, selected);
            self.text_a(
                ctx,
                label,
                SIDE_W + 63.0,
                cy + FONT_CN / 2.8,
                FONT_CN,
                if selected { (1.0, 1.0, 1.0, 1.0) } else { (0.88, 0.88, 0.88, 1.0) },
            );
            self.menu_hits.push(Hit {
                rect: ((SIDE_W + 20.0) as i16, (cy - 22.0) as i16, 440, 44),
                btn: Btn::MenuRow,
                index: 2000 + i,
            });
        }
    }

    fn page_shortcuts(&mut self, ctx: &Context, snap: &Snapshot, pw: f64) {
        let rows = SHORTCUTS;
        self.text_a(ctx, "启用快捷键", SIDE_W + 26.0, 143.0, FONT_CN, style::LABEL_HI);
        let (tx, ty, tw, th) = (pw - 82.0, 128.0, 54.0, 24.0);
        ctx.new_path();
        style::rounded_rect(ctx, tx, ty, tw, th, 12.0);
        ctx.set_source_rgb(if snap.shortcuts_enabled { ACCENT.0 } else { 0.25 }, if snap.shortcuts_enabled { ACCENT.1 } else { 0.27 }, if snap.shortcuts_enabled { ACCENT.2 } else { 0.30 });
        let _ = ctx.fill();
        let cx = if snap.shortcuts_enabled { tx + tw - 13.0 } else { tx + 13.0 };
        ctx.new_path();
        let _ = ctx.arc(cx, ty + th / 2.0, 9.0, 0.0, std::f64::consts::TAU);
        ctx.set_source_rgb(1.0, 1.0, 1.0);
        let _ = ctx.fill();
        self.menu_hits.push(Hit { rect: (tx as i16, ty as i16, tw as i16, th as i16), btn: Btn::MenuRow, index: 4000 });
        let mut y = 178.0;
        for (name, key) in rows.iter() {
            self.text_a(ctx, name, SIDE_W + 26.0, y + FONT_CN / 2.8, FONT_CN, (0.88, 0.88, 0.88, 1.0));
            self.text_a(ctx, key, 470.0, y + FONT_CN / 2.8, FONT_CN, style::SUB_FG);
            y += 30.0;
        }
    }

    fn page_spherical(&mut self, ctx: &Context, snap: &Snapshot, pw: f64) {
        self.text_a(ctx, "360° 投影", SIDE_W + 26.0, 145.0, FONT_CN, style::LABEL_HI);
        self.text_a(ctx, if snap.spherical_supported { "mpv v360 可用" } else { "当前引擎不支持" }, 460.0, 145.0, FONT_SUB, style::SUB_FG);
        let (tx, ty, tw, th) = (pw - 82.0, 158.0, 54.0, 24.0);
        ctx.new_path();
        style::rounded_rect(ctx, tx, ty, tw, th, 12.0);
        ctx.set_source_rgb(if snap.spherical_enabled { ACCENT.0 } else { 0.25 }, if snap.spherical_enabled { ACCENT.1 } else { 0.27 }, if snap.spherical_enabled { ACCENT.2 } else { 0.30 });
        let _ = ctx.fill();
        let cx = if snap.spherical_enabled { tx + tw - 13.0 } else { tx + 13.0 };
        ctx.new_path();
        let _ = ctx.arc(cx, ty + th / 2.0, 9.0, 0.0, std::f64::consts::TAU);
        ctx.set_source_rgb(1.0, 1.0, 1.0);
        let _ = ctx.fill();
        self.menu_hits.push(Hit { rect: (tx as i16, ty as i16, tw as i16, th as i16), btn: Btn::MenuRow, index: 4001 });
        let rows = [("航向", "°"), ("俯仰", "°"), ("水平视角", "°"), ("垂直视角", "°")];
        let mut y = 215.0;
        for (i, (name, unit)) in rows.iter().enumerate() {
            self.text_a(ctx, name, SIDE_W + 26.0, y + FONT_CN / 2.8, FONT_CN, (0.9, 0.9, 0.9, 1.0));
            self.text_a(ctx, &format!("{}{unit}", snap.spherical_view[i]), 470.0, y + FONT_CN / 2.8, FONT_CN, FG);
            for (k, sign) in ["−", "+"].iter().enumerate() {
                let mx = 548.0 + k as f64 * 58.0;
                ctx.new_path();
                style::rounded_rect(ctx, mx, y - 15.0, 44.0, 30.0, 6.0);
                ctx.set_source_rgba(1.0, 1.0, 1.0, 0.10);
                let _ = ctx.fill();
                self.text_a(ctx, sign, mx + 16.0, y + FONT_CN / 2.8, FONT_CN, FG);
                self.menu_hits.push(Hit {
                    rect: (mx as i16, (y - 15.0) as i16, 44, 30),
                    btn: Btn::MenuStep,
                    index: if k == 1 { 5400 + i } else { 5500 + i },
                });
            }
            y += 45.0;
        }
        self.small_button(ctx, "重置视角", 548.0, 402.0, 102.0, 30.0, Btn::MenuReset, 5200, false);
        self.text_a(ctx, "开启后拖动画面改变航向/俯仰；自动识别需主进程提供投影标记。", SIDE_W + 26.0, 458.0, FONT_SUB, style::SUB_FG);
    }

    fn page_timer(&mut self, ctx: &Context, snap: &Snapshot, pw: f64) {
        let by_ep: [&str; 4] = ["播放完本集", "播放2集", "播放3集", "播放5集"];
        let by_min: [&str; 4] = ["10分钟", "15分钟", "30分钟", "60分钟"];
        self.text_a(ctx, "按集数", SIDE_W + 26.0, 150.0, FONT_CN, style::LABEL_HI);
        for (i, name) in by_ep.iter().enumerate() {
            let col = i % 2;
            let row = i / 2;
            let cx = SIDE_W + 39.0 + col as f64 * 250.0;
            let cy = 186.0 + row as f64 * 50.0;
            // 选中＝当前连播集数就是这一档（「播放完本集」= 1 集）
            let selected = snap.set_auto_next == [1u8, 2, 3, 5][i];
            radio(ctx, cx, cy, selected);
            self.text_a(ctx, name, cx + 24.0, cy + FONT_CN / 2.8, FONT_CN, (0.88, 0.88, 0.88, 1.0));
            self.menu_hits.push(Hit {
                rect: ((cx - 16.0) as i16, (cy - 20.0) as i16, 220, 40),
                btn: Btn::MenuRow,
                index: 3000 + i,
            });
        }
        self.text_a(ctx, "按时长", SIDE_W + 26.0, 300.0, FONT_CN, style::LABEL_HI);
        for (i, name) in by_min.iter().enumerate() {
            let col = i % 2;
            let row = i / 2;
            let cx = SIDE_W + 39.0 + col as f64 * 250.0;
            let cy = 336.0 + row as f64 * 50.0;
            let mins = [10u32, 15, 30, 60][i];
            let selected = snap.sleep_min == Some(mins);
            radio(ctx, cx, cy, selected);
            self.text_a(ctx, name, cx + 24.0, cy + FONT_CN / 2.8, FONT_CN, (0.88, 0.88, 0.88, 1.0));
            self.menu_hits.push(Hit {
                rect: ((cx - 16.0) as i16, (cy - 20.0) as i16, 220, 40),
                btn: Btn::MenuRow,
                index: 3100 + i,
            });
        }
        let _ = pw;
    }

    /// 弹层/面板里的点击。小弹层选完即关；设置面板保持打开（除关闭叉）。
    pub fn on_menu_click(
        &mut self,
        conn: &RustConnection,
        x: i16,
        y: i16,
        root_x: i16,
        root_y: i16,
    ) -> Option<Command> {
        let mut hit = None;
        if let Some(menu) = self.menu.as_ref() {
            for h in &self.menu_hits {
                let (hx, hy, hw, hh) = h.rect;
                if x >= hx && x <= hx + hw && y >= hy && y <= hy + hh {
                    hit = Some((menu.kind, h.btn, h.index));
                    break;
                }
            }
        }
        let kind = self.menu.as_ref().map(|m| m.kind);
        if kind == Some(MenuKind::More)
            && y >= 0
            && y < HEAD_H as i16
            && !matches!(hit, Some((_, Btn::MenuClose, _)))
        {
            self.panel_drag = Some(PanelDrag {
                root_x,
                root_y,
                x: self.menu_x,
                y: self.menu_y,
            });
            eprintln!("[bar] 设置面板拖动开始");
            let _ = conn.grab_pointer(
                false,
                self.menu_win,
                EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION | EventMask::BUTTON_MOTION,
                x11rb::protocol::xproto::GrabMode::ASYNC,
                x11rb::protocol::xproto::GrabMode::ASYNC,
                x11rb::NONE,
                0u32,
                0u32,
            );
            let _ = conn.flush();
            return None;
        }
        let Some((kind, btn, idx)) = hit else {
            if !matches!(kind, Some(MenuKind::More | MenuKind::Info)) {
                self.close_menu(conn);
            }
            return None;
        };
        if kind == MenuKind::Volume {
            if btn != Btn::VolumeSlider {
                self.close_menu(conn);
                return None;
            }
            let mh = self.menu.as_ref().map(|m| m.h).unwrap_or(VOL_POPUP_H);
            let v = volume_from_y(y, mh);
            self.volume_drag = Some(v);
            self.volume_active = true;
            self.volume_released_at = None;
            self.last_slider_draw = None;
            // 抓指针：拖出手柄范围也继续跟手，松手再放开。
            let _ = conn.grab_pointer(
                false,
                self.menu_win,
                EventMask::BUTTON_PRESS
                    | EventMask::BUTTON_RELEASE
                    | EventMask::POINTER_MOTION
                    | EventMask::BUTTON_MOTION,
                x11rb::protocol::xproto::GrabMode::ASYNC,
                x11rb::protocol::xproto::GrabMode::ASYNC,
                x11rb::NONE,
                0u32,
                0u32,
            );
            let _ = conn.flush();
            self.draw_menu(conn);
            return Some(Command::SetVolume(v));
        }
        if kind == MenuKind::More {
            match btn {
                Btn::MenuClose => self.close_menu(conn),
                Btn::MenuGroup => {
                    if idx == 9 {
                        let snap = self.last.clone().unwrap_or_default();
                        self.open_menu(conn, MenuKind::Info, &snap);
                        return None;
                    }
                    self.page = idx;
                    eprintln!(
                        "[bar] 设置面板分组 → {}（{idx}）",
                        GROUPS.get(idx).copied().unwrap_or("?")
                    );
                    self.draw_menu(conn);
                }
                Btn::MenuSlider => {
                    // 按下轨道＝跳到该位置，随后拖动由 on_menu_motion 接手
                    let track = idx.checked_sub(5000).and_then(|i| {
                        self.slider_tracks.iter().find(|t| t.0 == i).copied()
                    });
                    if let Some((i, x0, x1)) = track {
                        self.menu_drag = Some(i);
                        self.last_slider_draw = None;
                        if let (Some(last), Some(v)) = (self.last.as_mut(), value_at(x, x0, x1)) {
                            last.set_adjust[i] = v;
                        }
                        self.draw_menu(conn);
                        return value_at(x, x0, x1).map(|v| Command::SetAdjust(i, v));
                    }
                }
                Btn::MenuReset => {
                    if self.page == 10 {
                        self.draw_menu(conn);
                        return Some(Command::ResetSpherical);
                    }
                    // 图像页的本地值才是权威值（见 draw 里的合并），重置必须同步清零，
                    // 否则主进程回了 0 也会被本地旧值盖回去。
                    if let Some(last) = self.last.as_mut() {
                        last.set_adjust = [0; 4];
                    }
                    self.draw_menu(conn);
                    return Some(Command::ResetAdjust);
                }
                Btn::MenuStep => {
                    self.draw_menu(conn);
                    // 5200+ 加、5300+ 减；行号 0 = 快进步长，1 = 音量步长，2 = 缩放步长
                    let (row, dir) = if idx >= 5500 {
                        (idx - 5500, -1)
                    } else if idx >= 5400 {
                        (idx - 5400, 1)
                    } else if idx >= 5300 {
                        (idx - 5300, -1)
                    } else {
                        (idx - 5200, 1)
                    };
                    if self.page == 10 {
                        let value = self.last.as_ref().map(|s| s.spherical_view[row]).unwrap_or(0) + dir * 5;
                        self.draw_menu(conn);
                        return Some(Command::SetSphericalView(row, value));
                    }
                    return Some(Command::StepSetting(row, dir));
                }
                Btn::MenuRow if self.page == 10 => {
                    self.draw_menu(conn);
                    return Some(Command::SetSpherical(!self.last.as_ref().map(|s| s.spherical_enabled).unwrap_or(false)));
                }
                Btn::MenuRow if self.page == 6 => {
                    self.draw_menu(conn);
                    return Some(Command::ToggleShortcuts);
                }
                Btn::MenuRow => {
                    if idx >= 2000 && idx < 2002 {
                        self.draw_menu(conn);
                        return Some(Command::SetSeekExact(idx == 2001));
                    }
                    // 3000+ 按集数（暂无实现）、3100+ 按时长（接睡眠定时）
                    if idx >= 3100 {
                        let mins = [10u32, 15, 30, 60][idx - 3100];
                        self.draw_menu(conn);
                        return Some(Command::SetSleepTimer(mins));
                    }
                    if idx >= 3000 {
                        // 「按集数」：播放完本集 / 2 集 / 3 集 / 5 集
                        let n = [1u8, 2, 3, 5][idx - 3000];
                        self.draw_menu(conn);
                        return Some(Command::SetAutoNext(n));
                    }
                    let row = idx - 1000;
                    eprintln!(
                        "[bar] 设置面板点击 分组={} 行={row}",
                        GROUPS.get(self.page).copied().unwrap_or("?")
                    );
                    let cmd = match self.page {
                        // 声道：libvlc 运行时接口，立即生效
                        0 => Some(Command::SetAudioChannel(row)),
                        // HDR/杜比：切换色彩处理参数，需重开媒体
                        1 => Some(Command::SetHdrMode(row)),
                        // 解码：硬解/软解，需重开媒体
                        3 => Some(Command::SetDecodeMode(row)),
                        // 解封装：默认/原生，需重开媒体
                        4 => Some(Command::SetDemuxMode(row)),
                        // 循环播放：四档真实语义（顺序/单视频/全部/随机）
                        7 => Some(Command::SetLoopMode(row)),
                        _ => None,
                    };
                    self.draw_menu(conn);
                    return cmd;
                }
                _ => self.close_menu(conn),
            }
            return None;
        }
        if kind == MenuKind::Info {
            if btn == Btn::MenuClose {
                self.close_menu(conn);
            } else if btn == Btn::InfoCopy {
                // 先给本地反馈：按钮变「已复制」并加亮，1.5s 后由 tick_info_copy 恢复。
                self.info_copied_at = Some(Instant::now());
                self.draw_menu(conn);
                let text = info_text(&self.last.clone().unwrap_or_default());
                return Some(Command::CopyInfo(text));
            }
            return None;
        }
        if matches!(btn, Btn::SubSearch | Btn::SubAdd | Btn::SubAdjust) {
            let snap = self.last.clone().unwrap_or_default();
            let next = match btn {
                Btn::SubSearch => MenuKind::SubtitleSearch,
                Btn::SubAdd => MenuKind::SubtitleAdd,
                _ => MenuKind::SubtitleAdjust,
            };
            eprintln!("[bar] 字幕弹层头部按钮 → {next:?}");
            self.open_menu(conn, next, &snap);
            return None;
        }
        let cur = self.last.clone().unwrap_or_default();
        if kind == MenuKind::SubtitleSearch {
            match btn {
                Btn::SubBack => {
                    self.open_menu(conn, MenuKind::Subtitle, &cur);
                }
                // 点输入框只取焦点，不真的发搜索
                Btn::SubSearchGo if idx == usize::MAX - 1 => self.draw_menu(conn),
                Btn::SubSearchGo => {
                    let q = self.search_query.clone();
                    if q.trim().is_empty() {
                        self.draw_menu(conn);
                    } else {
                        return Some(Command::SearchSubtitle(q));
                    }
                }
                Btn::SubResult => {
                    if let Some((_, _, id, url, stage)) =
                        cur.subtitle_search_items.get(idx)
                    {
                        if *stage == 1 {
                            return Some(Command::OpenSubtitleFiles(id.clone()));
                        }
                        if !url.is_empty() {
                            return Some(Command::DownloadSubtitle {
                                url: url.clone(),
                                file_name: cur.subtitle_search_items[idx].0.clone(),
                            });
                        }
                        eprintln!("[bar] 在线字幕条目没有 download_url，忽略");
                    }
                }
                _ => self.close_menu(conn),
            }
            return None;
        }
        if kind == MenuKind::SubtitleAdd {
            match btn {
                Btn::SubAddLocal => {
                    self.close_menu(conn);
                    return Some(Command::LoadLocalSubtitle);
                }
                Btn::SubAddNas => {
                    let path = self.nas_path.trim().to_string();
                    if path.is_empty() {
                        // 第一次点 NAS 只是聚焦输入框；填完再点一次才发 10/2
                        self.draw_menu(conn);
                    } else {
                        self.close_menu(conn);
                        return Some(Command::AddNasSubtitle(path));
                    }
                }
                Btn::SubAddOnline => {
                    self.open_menu(conn, MenuKind::SubtitleSearch, &cur);
                }
                _ => self.close_menu(conn),
            }
            return None;
        }
        if kind == MenuKind::SubtitleAdjust {
            match btn {
                Btn::SubBack => self.open_menu(conn, MenuKind::Subtitle, &cur),
                Btn::SubStep => {
                    let row = idx / 2;
                    let dir = if idx % 2 == 0 { -1 } else { 1 };
                    return Some(Command::StepSubtitleSetting(row, dir));
                }
                Btn::SubCycle => {
                    let next = if idx == 2 {
                        (cur.subtitle_position + 1) % 3
                    } else {
                        (cur.subtitle_color + 1) % 4
                    };
                    return Some(Command::SetSubtitleSetting(idx, next));
                }
                Btn::SubReset => return Some(Command::ResetSubtitleSetting),
                _ => self.close_menu(conn),
            }
            return None;
        }
        if kind == MenuKind::SkipSetting {
            let mut previous = cur.skip_previous;
            let mut start = cur.skip_start;
            let mut end = cur.skip_end;
            let mut preview = cur.skip_preview;
            match btn {
                Btn::SubBack => {
                    self.open_menu(conn, MenuKind::Episode, &cur);
                    return None;
                }
                Btn::SkipSave => {
                    eprintln!("[bar] 片头片尾 → 保存 previous={previous} start={start} end={end} preview={preview}");
                    self.close_menu(conn);
                    return Some(Command::SetSkip { previous, start, end, preview });
                }
                Btn::SkipStep if idx == 6 => preview = !preview,
                Btn::SkipStep => {
                    let row = idx / 2;
                    let dir = if idx % 2 == 0 { -5.0 } else { 5.0 };
                    match row {
                        0 => previous = (previous + dir).clamp(0.0, 600.0),
                        1 => start = (start + dir).clamp(0.0, 3600.0),
                        _ => end = (end + dir).clamp(0.0, 3600.0),
                    }
                }
                _ => {}
            }
            self.draw_menu(conn);
            return Some(Command::PreviewSkip { previous, start, end, preview });
        }
        if kind == MenuKind::Episode && matches!(btn, Btn::EpisodeSort | Btn::EpisodeFile) {
            if btn == Btn::EpisodeSort {
                self.episode_desc = !self.episode_desc;
            } else {
                self.episode_show_file = !self.episode_show_file;
            }
            self.open_menu(conn, kind, &cur);
            return None;
        }
        if kind == MenuKind::Episode && btn == Btn::EpisodeSkip {
            self.open_menu(conn, MenuKind::SkipSetting, &cur);
            return None;
        }
        if kind == MenuKind::Subtitle && btn == Btn::SubDelete {
            if let Some(Some(index)) = cur.subtitle_delete.get(idx) {
                return Some(Command::DeleteSubtitle(*index));
            }
            return None;
        }
        let cmd = match (kind, btn) {
            (MenuKind::Speed, Btn::MenuItem) => {
                RATES.iter().rev().nth(idx).map(|r| Command::SetRate(*r))
            }
            (MenuKind::Quality, _) => Some(Command::SelectQuality(idx)),
            (MenuKind::Audio, _) => Some(Command::SelectAudio(idx)),
            (MenuKind::Subtitle, _) => Some(Command::SelectSubtitle(idx as i64)),
            (MenuKind::Episode, _) => self
                .menu
                .as_ref()
                .and_then(|m| m.indices.get(idx).copied())
                .map(Command::PlayEpisode),
            _ => None,
        };
        self.close_menu(conn);
        cmd
    }

    /// 搜索 / NAS 路径输入框收到一个可打印字符。
    pub fn on_menu_char(&mut self, conn: &RustConnection, ch: char) {
        match self.menu.as_ref().map(|m| m.kind) {
            Some(MenuKind::SubtitleSearch) => self.search_query.push(ch),
            Some(MenuKind::SubtitleAdd) => self.nas_path.push(ch),
            _ => return,
        }
        self.draw_menu(conn);
    }

    pub fn on_menu_backspace(&mut self, conn: &RustConnection) {
        let changed = match self.menu.as_ref().map(|m| m.kind) {
            Some(MenuKind::SubtitleSearch) => self.search_query.pop().is_some(),
            Some(MenuKind::SubtitleAdd) => self.nas_path.pop().is_some(),
            _ => false,
        };
        if changed {
            self.draw_menu(conn);
        }
    }

    /// 搜索框回车＝点「搜索」；NAS 路径回车＝发 10/2。
    pub fn on_menu_enter(&mut self, _conn: &RustConnection) -> Option<Command> {
        match self.menu.as_ref().map(|m| m.kind) {
            Some(MenuKind::SubtitleSearch) => {
                let q = self.search_query.trim().to_string();
                if q.is_empty() { None } else { Some(Command::SearchSubtitle(q)) }
            }
            Some(MenuKind::SubtitleAdd) => {
                let p = self.nas_path.trim().to_string();
                if p.is_empty() { None } else { Some(Command::AddNasSubtitle(p)) }
            }
            _ => None,
        }
    }

    // ----------------------------------------------------------------- input

    pub fn on_button(
        &mut self,
        conn: &RustConnection,
        x: i16,
        y: i16,
        snap: &Snapshot,
    ) -> Option<Command> {
        // 弹层锚点用按钮中心，不用点击落点：点在「1.0x」文字边缘时
        // 弹窗也得稳稳压在按钮正上方。
        let center = self
            .hits
            .iter()
            .find(|h| x >= h.rect.0 && x <= h.rect.0 + h.rect.2 && y >= h.rect.1 && y <= h.rect.1 + h.rect.3)
            .map(|h| h.rect.0 + h.rect.2 / 2);
        if let Some(cx) = center {
            self.anchor_x = cx;
        }
        self.leave_at = None;
        for h in &self.hits {
            let (hx, hy, hw, hh) = h.rect;
            if x >= hx && x <= hx + hw && y >= hy && y <= hy + hh {
                match h.btn {
                    Btn::Seek => {
                        self.dragging = true;
                        self.scrub_started = false;
                        self.drag_frac = self.frac_at(x, snap);
                        // 抓指针：拖的时候手往上抬出控制栏也不丢事件。
                        // owner_events=false 让事件始终以控制栏为参照，
                        // 于是 event_x 一直是栏内坐标。
                        let _ = conn.grab_pointer(
                            false,
                            self.win,
                            EventMask::BUTTON_PRESS
                                | EventMask::BUTTON_RELEASE
                                | EventMask::POINTER_MOTION
                                | EventMask::BUTTON_MOTION,
                            x11rb::protocol::xproto::GrabMode::ASYNC,
                            x11rb::protocol::xproto::GrabMode::ASYNC,
                            x11rb::NONE,
                            0u32,
                            0u32,
                        );
                        let _ = conn.flush();
                        return None;
                    }
                    Btn::Volume => {
                        self.pending_menu = Some(MenuKind::Volume);
                        return None;
                    }
                    Btn::Rate => {
                        self.pending_menu = Some(MenuKind::Speed);
                        return None;
                    }
                    Btn::Quality => {
                        self.pending_menu = Some(MenuKind::Quality);
                        return None;
                    }
                    Btn::Audio => {
                        self.pending_menu = Some(MenuKind::Audio);
                        return None;
                    }
                    Btn::Subtitle => {
                        self.pending_menu = Some(MenuKind::Subtitle);
                        return None;
                    }
                    Btn::Episode => {
                        self.pending_menu = Some(MenuKind::Episode);
                        return None;
                    }
                    Btn::More => {
                        self.pending_menu = Some(MenuKind::More);
                        return None;
                    }
                    Btn::Prev if !snap.has_prev => return None,
                    Btn::Next if !snap.has_next => return None,
                    other => return Some(map_btn(other)),
                }
            }
        }
        None
    }

    pub fn take_pending_menu(&mut self) -> Option<MenuKind> {
        self.pending_menu.take()
    }

    pub fn on_release(
        &mut self,
        conn: &RustConnection,
        x: i16,
        _y: i16,
        snap: &Snapshot,
    ) -> Option<Command> {
        if self.dragging {
            self.dragging = false;
            self.drag_frac = None;
            let scrubbed = self.scrub_started;
            self.scrub_started = false;
            let _ = conn.ungrab_pointer(0u32);
            let _ = conn.flush();
            return match (scrubbed, self.seek_at(x, snap)) {
                (true, Some(Command::SeekTo(sec))) => Some(Command::ScrubEnd(sec)),
                (_, command) => command,
            };
        }
        None
    }

    pub fn on_pointer_position(
        &mut self,
        root_x: i16,
        _root_y: i16,
        snap: &Snapshot,
    ) -> Option<Command> {
        if !self.dragging {
            return None;
        }
        let x = (root_x as i32 - self.abs_x as i32).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
        let Some(frac) = self.frac_at(x, snap) else {
            return None;
        };
        let changed = Some(frac) != self.drag_frac;
        self.drag_frac = Some(frac);
        if changed && !self.scrub_started {
            self.scrub_started = true;
            return Some(Command::ScrubStart);
        }
        None
    }

    pub fn on_motion(
        &mut self,
        conn: &RustConnection,
        x: i16,
        y: i16,
        snap: &Snapshot,
    ) -> Option<Command> {
        // 又回到控制栏了，离开倒计时作废。
        self.leave_at = None;
        // 官方按钮有 hover 态图标，这里按命中区切图并重绘
        let mut hovered = None;
        for h in &self.hits {
            let (hx, hy, hw, hh) = h.rect;
            if x >= hx && x <= hx + hw && y >= hy && y <= hy + hh {
                hovered = Some(h.btn);
                break;
            }
        }
        if hovered != self.hover {
            // 悬浮开的弹层：从按钮往上走会先经过按钮命中区上方的空白，
            // 那一段还在控制栏内，但已经不算 hover 任何按钮。立刻收会把弹层掐掉，
            // 所以这里和「离开控制栏」一样走宽限期；进了弹层会被 on_menu_motion 取消。
            // 移到另一个按钮则照旧：换弹层，或者收起。
            let in_bridge = self.pointer_in_bridge(x, y);
            let leaving_hover_menu = self.hover_menu && hovered.is_none();
            if in_bridge {
                // 还在「按钮 → 弹层」的通道里（多半是命中了进度条那一行），
                // 保持弹层，也不要让离开倒计时把它收掉。
                self.leave_at = None;
            } else if leaving_hover_menu && self.menu.is_some() {
                if !self.coords_in_menu(self.abs_x + x, self.abs_y + y) {
                    self.leave_at = Some(Instant::now());
                }
            } else if self.hover_menu && self.menu.is_some() {
                self.close_menu(conn);
            }
            self.hover = hovered;
            self.draw(conn, snap, true);
            if self.hover_menu || self.menu.is_none() {
                if let Some(btn) = hovered {
                    if let Some(kind) = hover_menu_kind(btn) {
                        // 悬浮打开也要锚到按钮中心；以前只在点击时更新，
                        // 结果弹窗留在上次点击的位置（截图里跑到画面左边）。
                        if self.menu.is_some() {
                            self.close_menu(conn);
                        }
                        self.anchor_at_button(btn);
                        self.open_menu(conn, kind, snap);
                        self.hover_menu = true;
                        eprintln!("[bar] 悬浮打开弹层：{:?}", kind);
                    }
                }
            }
        }
        None
    }

    fn frac_at(&self, x: i16, snap: &Snapshot) -> Option<f64> {
        if snap.len_ms <= 0 || self.width <= 48 {
            return None;
        }
        // 与 draw_seek 完全同一套边距（之前是 18 对 24，点下去手柄会跳开几像素）
        let left = SEEK_PAD;
        let right = self.width as f64 - SEEK_PAD;
        Some(((x as f64 - left) / (right - left)).clamp(0.0, 1.0))
    }

    fn seek_at(&self, x: i16, snap: &Snapshot) -> Option<Command> {
        let frac = self.frac_at(x, snap)?;
        Some(Command::SeekTo(snap.len_ms as f64 / 1000.0 * frac))
    }

}

/// 官方倍速文案是 `1.0x` / `1.25x` 这种，不强行两位小数。
fn fmt_rate(rate: f32) -> String {
    let pct = (rate * 100.0).round();
    if (pct as i64) % 10 == 0 {
        format!("{:.1}x", rate)
    } else {
        format!("{:.2}x", rate)
    }
}

fn map_btn(btn: Btn) -> Command {
    match btn {
        Btn::PlayPause => Command::TogglePause,
        Btn::Rewind => Command::SeekBy(-10.0),
        Btn::Forward => Command::SeekBy(30.0),
        Btn::Prev => Command::PrevEpisode,
        Btn::Next => Command::NextEpisode,
        Btn::Fullscreen => Command::ToggleFullscreen,
        _ => Command::TogglePause,
    }
}

/// 弹层标题（官方 popup 有独立标题栏，文字走 QLabel 14px 55% 白）
fn menu_title(kind: MenuKind) -> &'static str {
    match kind {
        MenuKind::Volume => "音量",
        MenuKind::Speed => "播放速度",
        MenuKind::Quality => "清晰度",
        MenuKind::Audio => "音轨",
        MenuKind::Subtitle => "字幕",
        MenuKind::SubtitleSearch => "在线字幕",
        MenuKind::SubtitleAdd => "添加字幕",
        MenuKind::SubtitleAdjust => "字幕调整",
        MenuKind::SkipSetting => "片头片尾",
        MenuKind::Episode => "选集",
        MenuKind::More => "播放设置",
        MenuKind::Info => "视频信息",
    }
}

fn label_or(s: &str, fallback: &str) -> String {
    if s.is_empty() {
        fallback.to_string()
    } else {
        s.to_string()
    }
}

fn fmt_time(ms: i64) -> String {
    let total = (ms.max(0) / 1000) as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    // 官方时间轴是 `00:25:33 / 01:40:50`，小时位即使是 0 也带前导零
    format!("{h:02}:{m:02}:{s:02}")
}

// ------------------------------------------------------------------ helpers

fn build_items(kind: MenuKind, snap: &Snapshot) -> Vec<MenuItem> {
    let conv = |v: &Vec<(String, bool)>| -> Vec<MenuItem> {
        v.iter()
            .map(|(l, sel)| {
                let (label, sub) = split_label(l);
                MenuItem { label, sub, selected: *sel }
            })
            .collect()
    };
    match kind {
        // 音量条不是列表，画法在 draw_volume_popup 里单独处理
        MenuKind::Volume => Vec::new(),
        // 官方倍速列表是降序：2.0x 在最上面
        MenuKind::Speed => RATES
            .iter()
            .rev()
            .map(|r| MenuItem {
                label: fmt_rate(*r),
                sub: None,
                selected: (snap.rate - r).abs() < 0.01,
            })
            .collect(),
        MenuKind::Quality => conv(&snap.qualities),
        MenuKind::Audio => conv(&snap.audios),
        MenuKind::Subtitle => conv(&snap.subtitles),
        MenuKind::SubtitleSearch => snap
            .subtitle_search_items
            .iter()
            .map(|(label, sub, _, _, _)| MenuItem {
                label: label.clone(),
                sub: if sub.is_empty() { None } else { Some(sub.clone()) },
                selected: false,
            })
            .collect(),
        MenuKind::SubtitleAdd | MenuKind::SubtitleAdjust | MenuKind::SkipSetting | MenuKind::Info | MenuKind::More => Vec::new(),
        MenuKind::Episode => conv(&snap.episodes),
    }
}

fn info_text(snap: &Snapshot) -> String {
    let mut lines = vec![
        format!("标题：{}", if snap.title.is_empty() { "未知视频" } else { &snap.title }),
        format!("引擎：{}", snap.engine_version),
        format!("时长：{}", fmt_time(snap.len_ms)),
    ];
    lines.extend(snap.media_info.iter().map(|(label, value)| format!("{label}：{value}")));
    lines.join("\n")
}

/// 滑杆轨道上的 x 换算成 -100..=100（中点 0 = 不变）。
fn value_at(x: i16, x0: f64, x1: f64) -> Option<i32> {
    if x1 <= x0 {
        return None;
    }
    let t = ((x as f64 - x0) / (x1 - x0)).clamp(0.0, 1.0);
    Some(((t * 200.0 - 100.0).round() as i32).clamp(-100, 100))
}

/// 竖轨两端的 y（局部坐标）：顶端 100%，底端 0%。
fn volume_track_y(h: u16) -> (f64, f64) {
    (VOL_TRACK_TOP, h as f64 - VOL_TRACK_BOTTOM_PAD)
}

fn volume_to_y(volume: i32, h: u16) -> f64 {
    let (top, bottom) = volume_track_y(h);
    let t = (volume.clamp(0, 100) as f64) / 100.0;
    bottom - (bottom - top) * t
}

fn volume_from_y(y: i16, h: u16) -> i32 {
    let (top, bottom) = volume_track_y(h);
    let t = 1.0 - ((y as f64 - top) / (bottom - top)).clamp(0.0, 1.0);
    (t * 100.0).round() as i32
}

/// 官方单选圆圈：直径 16，选中 = 主色实心 + 白点，未选 = 1.4px 空心圈。
fn radio(ctx: &Context, cx: f64, cy: f64, selected: bool) {
    ctx.new_path();
    let _ = ctx.arc(cx, cy, 8.0, 0.0, std::f64::consts::TAU);
    if selected {
        ctx.set_source_rgb(ACCENT.0, ACCENT.1, ACCENT.2);
        let _ = ctx.fill();
        ctx.new_path();
        let _ = ctx.arc(cx, cy, 3.2, 0.0, std::f64::consts::TAU);
        ctx.set_source_rgba(1.0, 1.0, 1.0, 0.95);
        let _ = ctx.fill();
    } else {
        ctx.set_line_width(1.4);
        ctx.set_source_rgba(1.0, 1.0, 1.0, 0.35);
        let _ = ctx.stroke();
    }
}

/// 按像素宽度折行。
fn wrap(ctx: &Context, text: &str, max_w: f64, size: f64) -> Vec<String> {
    ctx.select_font_face("Noto Sans CJK SC", FontSlant::Normal, FontWeight::Normal);
    ctx.set_font_size(size);
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in text.chars() {
        cur.push(ch);
        let w = ctx.text_extents(&cur).map(|e| e.x_advance()).unwrap_or(0.0);
        if w > max_w {
            cur.pop();
            if let Some(pos) = cur.rfind(' ') {
                if pos > 6 {
                    let rest = cur.split_off(pos + 1);
                    out.push(cur.clone());
                    cur = rest;
                    cur.push(ch);
                    continue;
                }
            }
            out.push(cur.clone());
            cur.clear();
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

fn info_panel_height(ctx: &Context, snap: &Snapshot) -> u16 {
    let title = if snap.title.is_empty() { "未知视频" } else { &snap.title };
    let mut y = 64.0 + wrap(ctx, title, INFO_POPUP_W as f64 - 40.0, FONT_CN)
        .iter().take(2).count() as f64 * 22.0 + 30.0;
    if snap.media_info.is_empty() {
        y += 25.0;
    }
    for (_, value) in snap.media_info.iter().take(14) {
        let lines = wrap(ctx, value, INFO_POPUP_W as f64 - 146.0, FONT_CN).len();
        y += 25.0 + lines.saturating_sub(1) as f64 * 22.0;
    }
    (y + 72.0).round().max(INFO_POPUP_H as f64) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copied_info_contains_only_reported_metadata() {
        let snap = Snapshot {
            title: "测试影片".into(),
            engine_version: "mpv (test)".into(),
            len_ms: 65_000,
            media_info: vec![("视频编码".into(), "h264".into())],
            ..Snapshot::default()
        };
        let text = info_text(&snap);
        assert!(text.contains("标题：测试影片"));
        assert!(text.contains("视频编码：h264"));
        assert!(text.contains("时长：00:01:05"));
        assert!(!text.contains("分辨率"));
    }

    #[test]
    fn info_panel_wraps_long_codec_names_and_grows() {
        let surface = ImageSurface::create(Format::ARgb32, 1, 1).unwrap();
        let ctx = Context::new(&surface).unwrap();
        let codec = "H.265 / HEVC (High Efficiency Video Coding)";
        let lines = wrap(&ctx, codec, INFO_POPUP_W as f64 - 146.0, FONT_CN);
        assert!(lines.len() > 1);
        assert_eq!(lines.concat(), codec);
        for line in lines {
            assert!(ctx.text_extents(&line).map(|e| e.x_advance()).unwrap_or(0.0)
                <= INFO_POPUP_W as f64 - 146.0);
        }
        let snap = Snapshot {
            media_info: (0..8).map(|i| (format!("字段{i}"), codec.into())).collect(),
            ..Snapshot::default()
        };
        assert!(info_panel_height(&ctx, &snap) > INFO_POPUP_H);
    }

    #[test]
    fn panel_drag_keeps_pointer_offset() {
        let drag = PanelDrag {
            root_x: 300,
            root_y: 200,
            x: 100,
            y: 80,
        };
        assert_eq!(drag.moved(350, 170), (150, 50));
        assert_eq!(drag.moved(280, 260), (80, 140));
        assert_eq!(drag.moved(300, 200), (100, 80));
    }

    #[test]
    fn volume_track_ends_match_0_and_100() {
        let (top, bottom) = volume_track_y(VOL_POPUP_H);
        assert_eq!(volume_from_y(bottom as i16, VOL_POPUP_H), 0);
        assert_eq!(volume_from_y(top as i16, VOL_POPUP_H), 100);
        // 超出轨道的点击也夹在 0..100，不会画出轨外。
        assert_eq!(volume_from_y(0, VOL_POPUP_H), 100);
        assert_eq!(volume_from_y(VOL_POPUP_H as i16 - 1, VOL_POPUP_H), 0);
    }

    #[test]
    fn volume_y_roundtrip_is_stable() {
        let (top, bottom) = volume_track_y(VOL_POPUP_H);
        let mid = ((top + bottom) / 2.0).round() as i16;
        assert_eq!(volume_from_y(mid, VOL_POPUP_H), 50);
        for v in [0, 25, 50, 75, 100] {
            let y = volume_to_y(v, VOL_POPUP_H).round() as i16;
            assert_eq!(volume_from_y(y, VOL_POPUP_H), v, "volume={v}");
        }
    }

    fn row(label: &str, sub: Option<&str>) -> MenuItem {
        MenuItem {
            label: label.into(),
            sub: sub.map(str::to_string),
            selected: false,
        }
    }

    #[test]
    fn hover_buttons_match_windows() {
        // Wine 真机实测：这五个悬浮即开，其余必须点
        for (btn, kind) in [
            (Btn::Rate, MenuKind::Speed),
            (Btn::Quality, MenuKind::Quality),
            (Btn::Subtitle, MenuKind::Subtitle),
            (Btn::Audio, MenuKind::Audio),
            (Btn::Volume, MenuKind::Volume),
        ] {
            assert_eq!(hover_menu_kind(btn), Some(kind), "btn={btn:?}");
        }
        for btn in [
            Btn::PlayPause,
            Btn::Rewind,
            Btn::Forward,
            Btn::Prev,
            Btn::Next,
            Btn::Seek,
            Btn::Episode,
            Btn::More,
            Btn::Fullscreen,
        ] {
            assert_eq!(hover_menu_kind(btn), None, "btn={btn:?}");
        }
    }

    #[test]
    fn popup_height_fits_content_and_caps() {
        // 4 项单行（清晰度）：8 + 4*46 + 8
        let quality: Vec<_> = (0..4).map(|i| row(&format!("画质{i}"), None)).collect();
        assert_eq!(popup_auto_h(&quality, MenuKind::Quality), 200);
        // 6 项单行（倍速）：8 + 6*46 + 8
        let speed: Vec<_> = (0..6).map(|i| row(&format!("{i}x"), None)).collect();
        assert_eq!(popup_auto_h(&speed, MenuKind::Speed), 292);
        // 双行项用 ROW_2
        let two_lines = vec![row("原画", Some("hevc flac 8.60Mbps"))];
        assert_eq!(popup_auto_h(&two_lines, MenuKind::Quality), 90);
        // 字幕弹层加头部：56 + 8 + 74 + 8
        assert_eq!(popup_auto_h(&two_lines, MenuKind::Subtitle), 146);
        // 内容过多时封顶，由滚动条接管；空列表也至少留一行
        let many: Vec<_> = (0..20).map(|i| row(&format!("字幕{i}"), None)).collect();
        assert_eq!(popup_auto_h(&many, MenuKind::Subtitle), POPUP_MAX_H);
        assert_eq!(popup_auto_h(&[], MenuKind::Quality), 62);
        // 字幕头部三个按钮打开的专用面板
        assert_eq!(popup_auto_h(&[], MenuKind::SubtitleAdd), ADD_POPUP_H);
        assert_eq!(popup_auto_h(&[], MenuKind::SubtitleSearch), POPUP_MAX_H);
        assert_eq!(popup_auto_h(&[], MenuKind::SubtitleAdjust), POPUP_MAX_H);
    }
}
