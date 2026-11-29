//! 覆盖层：结束页 / 错误页（整块暗底）与加载卡片 / 片头片尾浮层（小卡片）。
//!
//! 和 `bar.rs` 一样走 cairo + X11 override-redirect 窗口，不引入 UI 工具包。
//! 窗口本身没有 ARGB visual（根窗口 depth 24），所以这里不用半透明蒙版：
//! 结束/错误用不透明暗底盖住画面（官方同样是暗底结束页），
//! 加载与跳过提示用小尺寸卡片，只占画面中间/一角，不遮住整幅视频。

use crate::bar::QualityNotice;
use crate::{Command, Snapshot};
use cairo::{Context, FontSlant, FontWeight, Format, ImageSurface};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    ConnectionExt as _, CreateGCAux, CreateWindowAux, EventMask, Gcontext, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;

const ACCENT: (f64, f64, f64) = (0.29, 0.56, 1.0);
const FG: (f64, f64, f64) = (0.92, 0.92, 0.94);
const FG_DIM: (f64, f64, f64) = (0.62, 0.62, 0.66);
const BG: (f64, f64, f64) = (0.06, 0.06, 0.07);

const CARD_W: u16 = 152;
const CARD_H: u16 = 44;
const NOTICE_W: u16 = 320;
const NOTICE_H: u16 = 44;
const SKIP_W: u16 = 136;
const SKIP_H: u16 = 34;
const PAUSE_SIZE: u16 = 96;

/// 覆盖层当前该画什么。内容变化才重绘，避免每帧 put_image。
#[derive(Clone, PartialEq)]
enum Mode {
    Hidden,
    Ended { has_next: bool },
    Error(String),
    Loading,
    Notice(QualityNotice),
    Volume(i32),
    Skip { label: String },
}

struct Hit {
    rect: (i16, i16, u16, u16),
    cmd: Command,
}

pub struct Overlay {
    /// 整块画面区域：结束页 / 错误页。
    big: Window,
    /// 小卡片：加载提示 / 跳过片头片尾。
    small: Window,
    /// 暂停时居中的大按钮。
    pause: Window,
    pause_visible: bool,
    pause_hovered: bool,
    gc: Gcontext,
    depth: u8,
    /// 画面区域几何（不含控制栏）。
    x: i16,
    y: i16,
    w: u16,
    h: u16,
    big_mode: Option<Mode>,
    small_mode: Option<Mode>,
    hits: Vec<Hit>,
    small_rect: (i16, i16, u16, u16),
    skip_target: f64,
}

impl Overlay {
    pub fn new(
        conn: &RustConnection,
        depth: u8,
        x: i16,
        y: i16,
        w: u16,
        h: u16,
    ) -> Result<Self, String> {
        let mask = EventMask::EXPOSURE | EventMask::BUTTON_PRESS;
        let pause_mask = mask | EventMask::POINTER_MOTION | EventMask::LEAVE_WINDOW;
        let mk = |name: &str| -> Result<Window, String> {
            let win = conn.generate_id().map_err(|e| e.to_string())?;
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
                w,
                h,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &aux,
            )
            .map_err(|e| format!("创建{name}失败: {e}"))?;
            Ok(win)
        };
        let big = mk("结束页窗口")?;
        let small = mk("提示窗口")?;
        let pause = conn.generate_id().map_err(|e| e.to_string())?;
        conn.create_window(
            depth,
            pause,
            conn.setup().roots[0].root,
            x,
            y,
            PAUSE_SIZE,
            PAUSE_SIZE,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new()
                .override_redirect(1)
                .background_pixel(0x101010)
                .event_mask(pause_mask),
        )
        .map_err(|e| format!("创建暂停按钮失败: {e}"))?;
        let gc = conn.generate_id().map_err(|e| e.to_string())?;
        conn.create_gc(gc, big, &CreateGCAux::new())
            .map_err(|e| e.to_string())?;
        let _ = conn.flush();
        Ok(Overlay {
            big,
            small,
            pause,
            pause_visible: false,
            pause_hovered: false,
            gc,
            depth,
            x,
            y,
            w,
            h,
            big_mode: None,
            small_mode: None,
            hits: Vec::new(),
            small_rect: (x, y, CARD_W, CARD_H),
            skip_target: 0.0,
        })
    }

    pub fn big_id(&self) -> Window {
        self.big
    }

    pub fn small_id(&self) -> Window {
        self.small
    }

    pub fn pause_id(&self) -> Window {
        self.pause
    }

    /// 画面区域变化时重新摆放（只盖视频区域，底部控制栏单独一条，互不重叠）。
    pub fn place(&mut self, conn: &RustConnection, x: i16, y: i16, w: u16, h: u16) {
        self.x = x;
        self.y = y;
        self.w = w;
        self.h = h;
        let _ = conn.configure_window(
            self.big,
            &x11rb::protocol::xproto::ConfigureWindowAux::new()
                .x(x as i32)
                .y(y as i32)
                .width(w as u32)
                .height(h as u32),
        );
        // 小卡片位置取决于内容，交给下一次 sync 重排。
        self.big_mode = None;
        self.small_mode = None;
        if self.pause_visible {
            let cx = x + (w as i16 - PAUSE_SIZE as i16) / 2;
            let cy = y + (h as i16 - PAUSE_SIZE as i16) / 2;
            let _ = conn.configure_window(
                self.pause,
                &x11rb::protocol::xproto::ConfigureWindowAux::new()
                    .x(cx as i32)
                    .y(cy as i32),
            );
        }
        let _ = conn.flush();
    }

    /// 按状态显示/隐藏并重绘。返回本轮是否有窗口被新映射（调用方据此重排层级）。
    ///
    /// `active` 是硬条件：覆盖层也是 override-redirect 窗口，播放器失焦时
    /// 必须和底下的控制栏/弹层一起收起来，否则「跳过片头」小卡片会一直
    /// 压在别的应用上面（它就是被 raise 到最上层后忘了撤）。
    pub fn sync(&mut self, conn: &RustConnection, snap: &Snapshot, active: bool) -> bool {
        let (big, small) = modes_for(snap, active);
        if let Some((_, target)) = &snap.skip {
            self.skip_target = *target;
        }
        let mapped = self.apply(conn, big, small);
        self.sync_pause(conn, snap, active) || mapped
    }

    /// 覆盖层上的点击。返回要执行的命令。
    pub fn on_click(&mut self, win: Window, x: i16, y: i16) -> Option<Command> {
        if win == self.pause && self.pause_visible {
            return Some(Command::TogglePause);
        }
        if win == self.small {
            if matches!(self.small_mode, Some(Mode::Skip { .. })) {
                return Some(Command::SeekTo(self.skip_target));
            }
            return None;
        }
        if win != self.big {
            return None;
        }
        for h in &self.hits {
            let (hx, hy, hw, hh) = h.rect;
            if x >= hx && x <= hx + hw as i16 && y >= hy && y <= hy + hh as i16 {
                return Some(h.cmd.clone());
            }
        }
        None
    }

    pub fn on_motion(&mut self, conn: &RustConnection, win: Window, x: i16, y: i16) {
        if win != self.pause || !self.pause_visible {
            return;
        }
        let cx = PAUSE_SIZE as f64 / 2.0;
        let hovered = (x as f64 - cx).powi(2) + (y as f64 - cx).powi(2) <= 44.0_f64.powi(2);
        if hovered != self.pause_hovered {
            self.pause_hovered = hovered;
            self.draw_pause(conn);
        }
    }

    pub fn on_leave(&mut self, conn: &RustConnection, win: Window) {
        if win == self.pause && self.pause_hovered {
            self.pause_hovered = false;
            self.draw_pause(conn);
        }
    }

    pub fn on_expose(&mut self, conn: &RustConnection, win: Window) {
        if win == self.pause && self.pause_visible {
            self.draw_pause(conn);
        }
    }

    fn sync_pause(&mut self, conn: &RustConnection, snap: &Snapshot, active: bool) -> bool {
        let visible = pause_should_show(snap, active);
        if visible == self.pause_visible {
            return false;
        }
        self.pause_visible = visible;
        self.pause_hovered = false;
        if visible {
            let cx = self.x + (self.w as i16 - PAUSE_SIZE as i16) / 2;
            let cy = self.y + (self.h as i16 - PAUSE_SIZE as i16) / 2;
            let _ = conn.configure_window(
                self.pause,
                &x11rb::protocol::xproto::ConfigureWindowAux::new()
                    .x(cx as i32)
                    .y(cy as i32)
                    .width(PAUSE_SIZE as u32)
                    .height(PAUSE_SIZE as u32),
            );
            let _ = conn.map_window(self.pause);
            raise(conn, self.pause);
            self.draw_pause(conn);
        } else {
            let _ = conn.unmap_window(self.pause);
        }
        let _ = conn.flush();
        visible
    }

    fn apply(&mut self, conn: &RustConnection, big_mode: Mode, small_mode: Mode) -> bool {
        let mut mapped = false;
        if self.big_mode.as_ref() != Some(&big_mode) {
            crate::log(format!("覆盖层: {}", describe(&big_mode)));
            match &big_mode {
                Mode::Hidden => {
                    let _ = conn.unmap_window(self.big);
                }
                _ => {
                    let _ = conn.map_window(self.big);
                    raise(conn, self.big);
                    self.draw_big(conn, &big_mode);
                    mapped = true;
                }
            }
            self.big_mode = Some(big_mode);
        }

        if self.small_mode.as_ref() != Some(&small_mode) {
            crate::log(format!("提示卡片: {}", describe(&small_mode)));
            match &small_mode {
                Mode::Hidden => {
                    let _ = conn.unmap_window(self.small);
                }
                Mode::Loading => {
                    let cx = self.x + (self.w as i16 - CARD_W as i16) / 2;
                    let cy = self.y + (self.h as i16 - CARD_H as i16) / 2;
                    self.resize_small(conn, cx, cy, CARD_W, CARD_H);
                    // 必须先映射再写入像素：X11 不保留未映射窗口的内容，
                    // 先 put_image 再 map 会被清成 background_pixel(#101010)，
                    // 表现为中间只有一块灰底、圆弧和「正在加载…」全丢。
                    // big 窗口和 bar.rs 都是这个顺序，这里之前写反了。
                    let _ = conn.map_window(self.small);
                    raise(conn, self.small);
                    self.draw_loading(conn);
                    mapped = true;
                }
                Mode::Notice(notice) => {
                    let notice = notice.clone();
                    let cx = self.x + (self.w as i16 - NOTICE_W as i16) / 2;
                    let cy = self.y + (self.h as i16 - NOTICE_H as i16) / 2;
                    self.resize_small(conn, cx, cy, NOTICE_W, NOTICE_H);
                    let _ = conn.map_window(self.small);
                    raise(conn, self.small);
                    self.draw_notice(conn, &notice);
                    mapped = true;
                }
                Mode::Volume(percent) => {
                    let percent = *percent;
                    let cx = self.x + (self.w as i16 - CARD_W as i16) / 2;
                    let cy = self.y + (self.h as i16 - CARD_H as i16) / 2;
                    self.resize_small(conn, cx, cy, CARD_W, CARD_H);
                    let _ = conn.map_window(self.small);
                    raise(conn, self.small);
                    self.draw_volume(conn, percent);
                    mapped = true;
                }
                Mode::Skip { label } => {
                    let label = label.clone();
                    let cx = self.x + self.w as i16 - SKIP_W as i16 - 24;
                    let cy = self.y + self.h as i16 - SKIP_H as i16 - 18;
                    self.resize_small(conn, cx, cy, SKIP_W, SKIP_H);
                    let _ = conn.map_window(self.small);
                    raise(conn, self.small);
                    self.draw_skip(conn, &label);
                    mapped = true;
                }
                _ => {}
            }
            self.small_mode = Some(small_mode);
        }
        let _ = conn.flush();
        mapped
    }

    fn resize_small(&mut self, conn: &RustConnection, x: i16, y: i16, w: u16, h: u16) {
        self.small_rect = (x, y, w, h);
        let _ = conn.configure_window(
            self.small,
            &x11rb::protocol::xproto::ConfigureWindowAux::new()
                .x(x as i32)
                .y(y as i32)
                .width(w as u32)
                .height(h as u32),
        );
    }

    // ------------------------------------------------------------------ 绘制

    fn draw_pause(&self, conn: &RustConnection) {
        let size = PAUSE_SIZE as i32;
        let mut surface = match ImageSurface::create(Format::ARgb32, size, size) {
            Ok(s) => s,
            Err(_) => return,
        };
        {
            let ctx = Context::new(&surface).expect("cairo context");
            ctx.set_source_rgb(BG.0, BG.1, BG.2);
            rounded(&ctx, 0.0, 0.0, size as f64, size as f64, 24.0);
            ctx.fill().ok();
            ctx.arc(size as f64 / 2.0, size as f64 / 2.0, 44.0, 0.0, 2.0 * std::f64::consts::PI);
            if self.pause_hovered {
                ctx.set_source_rgb(0.16, 0.20, 0.34);
            } else {
                ctx.set_source_rgb(0.09, 0.09, 0.11);
            }
            ctx.fill_preserve().ok();
            ctx.set_line_width(1.5);
            if self.pause_hovered {
                ctx.set_source_rgb(ACCENT.0, ACCENT.1, ACCENT.2);
            } else {
                ctx.set_source_rgba(1.0, 1.0, 1.0, 0.22);
            }
            ctx.stroke().ok();
            ctx.set_source_rgb(0.96, 0.96, 0.98);
            if self.pause_hovered {
                ctx.move_to(40.0, 28.0);
                ctx.line_to(40.0, 68.0);
                ctx.line_to(68.0, 48.0);
                ctx.close_path();
                ctx.fill().ok();
            } else {
                rounded(&ctx, 33.0, 29.0, 11.0, 38.0, 2.0);
                ctx.fill().ok();
                rounded(&ctx, 52.0, 29.0, 11.0, 38.0, 2.0);
                ctx.fill().ok();
            }
        }
        self.blit(conn, &mut surface, self.pause, PAUSE_SIZE, PAUSE_SIZE);
    }

    fn draw_big(&mut self, conn: &RustConnection, mode: &Mode) {
        self.hits.clear();
        let w = self.w as i32;
        let h = self.h as i32;
        let mut surface = match ImageSurface::create(Format::ARgb32, w, h) {
            Ok(s) => s,
            Err(_) => return,
        };
        {
            let ctx = Context::new(&surface).expect("cairo context");
            ctx.set_source_rgb(BG.0, BG.1, BG.2);
            ctx.paint().ok();
            let (title, sub): (&str, String) = match mode {
                Mode::Ended { has_next } => (
                    "播放结束",
                    if *has_next { "接着看下一集".to_string() } else { "这是最后一集".to_string() },
                ),
                Mode::Error(reason) => ("播放失败", reason.clone()),
                _ => ("", String::new()),
            };
            let title_size = (h as f64 / 18.0).clamp(20.0, 30.0);
            centered(&ctx, title, w, (h as f64 / 2.0) - title_size * 0.9, title_size, FG);
            let sub = clip(&ctx, &sub, w as f64 - 160.0, 13.0);
            centered(&ctx, &sub, w, (h as f64 / 2.0) - 4.0, 13.0, FG_DIM);

            if let Mode::Ended { has_next } = mode {
                let by = (h as f64 / 2.0) + 22.0;
                let bx = (w as f64 / 2.0) - 108.0;
                let replay = (bx, by, 96.0, 34.0);
                draw_button(&ctx, replay, "重播", true);
                self.hits.push(Hit { rect: rect_i16(replay), cmd: Command::Replay });
                if *has_next {
                    let next = (bx + 108.0, by, 108.0, 34.0);
                    draw_button(&ctx, next, "下一集", false);
                    self.hits.push(Hit { rect: rect_i16(next), cmd: Command::NextEpisode });
                }
            }
        }
        self.blit(conn, &mut surface, self.big, self.w, self.h);
    }

    fn draw_loading(&mut self, conn: &RustConnection) {
        let mut surface = match ImageSurface::create(Format::ARgb32, CARD_W as i32, CARD_H as i32) {
            Ok(s) => s,
            Err(_) => return,
        };
        {
            let ctx = Context::new(&surface).expect("cairo context");
            ctx.set_source_rgb(0.11, 0.11, 0.13);
            rounded(&ctx, 0.0, 0.0, CARD_W as f64, CARD_H as f64, 8.0);
            ctx.fill().ok();
            ctx.set_source_rgb(ACCENT.0, ACCENT.1, ACCENT.2);
            ctx.set_line_width(2.0);
            ctx.arc(30.0, CARD_H as f64 / 2.0, 9.0, 0.5, 5.5);
            ctx.stroke().ok();
            text(&ctx, "正在加载…", 52.0, CARD_H as f64 / 2.0 + 4.5, 13.0, FG);
        }
        self.blit(conn, &mut surface, self.small, CARD_W, CARD_H);
    }

    fn draw_notice(&mut self, conn: &RustConnection, notice: &QualityNotice) {
        let mut surface = match ImageSurface::create(Format::ARgb32, NOTICE_W as i32, NOTICE_H as i32) {
            Ok(s) => s,
            Err(_) => return,
        };
        {
            let ctx = Context::new(&surface).expect("cairo context");
            ctx.set_source_rgb(0.11, 0.11, 0.13);
            rounded(&ctx, 0.0, 0.0, NOTICE_W as f64, NOTICE_H as f64, 8.0);
            ctx.fill().ok();
            ctx.set_source_rgb(ACCENT.0, ACCENT.1, ACCENT.2);
            ctx.set_line_width(2.0);
            if notice.success {
                ctx.move_to(22.0, 22.0);
                ctx.line_to(28.0, 28.0);
                ctx.line_to(39.0, 16.0);
                ctx.stroke().ok();
            } else {
                ctx.arc(30.0, NOTICE_H as f64 / 2.0, 9.0, 0.5, 5.5);
                ctx.stroke().ok();
            }
            let message = clip(&ctx, &notice.message, NOTICE_W as f64 - 64.0, 13.0);
            text(&ctx, &message, 52.0, NOTICE_H as f64 / 2.0 + 4.5, 13.0, FG);
        }
        self.blit(conn, &mut surface, self.small, NOTICE_W, NOTICE_H);
    }

    fn draw_volume(&mut self, conn: &RustConnection, percent: i32) {
        let mut surface = match ImageSurface::create(Format::ARgb32, CARD_W as i32, CARD_H as i32) {
            Ok(s) => s,
            Err(_) => return,
        };
        {
            let ctx = Context::new(&surface).expect("cairo context");
            ctx.set_source_rgb(0.11, 0.11, 0.13);
            rounded(&ctx, 0.0, 0.0, CARD_W as f64, CARD_H as f64, 8.0);
            ctx.fill().ok();
            let label = format!("音量 {percent}%");
            centered(&ctx, &label, CARD_W as i32, CARD_H as f64 / 2.0 + 5.0, 15.0, FG);
        }
        self.blit(conn, &mut surface, self.small, CARD_W, CARD_H);
    }

    fn draw_skip(&mut self, conn: &RustConnection, label: &str) {
        let mut surface = match ImageSurface::create(Format::ARgb32, SKIP_W as i32, SKIP_H as i32) {
            Ok(s) => s,
            Err(_) => return,
        };
        {
            let ctx = Context::new(&surface).expect("cairo context");
            ctx.set_source_rgb(0.11, 0.11, 0.13);
            rounded(&ctx, 0.0, 0.0, SKIP_W as f64, SKIP_H as f64, 8.0);
            ctx.fill().ok();
            ctx.set_source_rgb(ACCENT.0, ACCENT.1, ACCENT.2);
            ctx.set_line_width(1.0);
            rounded(&ctx, 0.5, 0.5, SKIP_W as f64 - 1.0, SKIP_H as f64 - 1.0, 8.0);
            ctx.stroke().ok();
            let label = clip(&ctx, label, SKIP_W as f64 - 24.0, 13.0);
            centered(&ctx, &label, SKIP_W as i32, SKIP_H as f64 / 2.0 + 4.5, 13.0, FG);
        }
        self.blit(conn, &mut surface, self.small, SKIP_W, SKIP_H);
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
}

fn describe(mode: &Mode) -> String {
    match mode {
        Mode::Hidden => "隐藏".to_string(),
        Mode::Ended { has_next } => format!("结束页(下一集={has_next})"),
        Mode::Error(reason) => format!("错误页({reason})"),
        Mode::Loading => "加载中".to_string(),
        Mode::Notice(notice) => notice.message.clone(),
        Mode::Volume(percent) => format!("音量 {percent}%"),
        Mode::Skip { label } => format!("跳过提示({label})"),
    }
}

/// 播放器不是活动窗口时，两个覆盖层窗口一律收起。
/// 和控制栏/弹层一样：override-redirect 不归 WM 管，不主动 unmap 就会盖住别的应用。
fn modes_for(snap: &Snapshot, active: bool) -> (Mode, Mode) {
    if !active {
        return (Mode::Hidden, Mode::Hidden);
    }
    decide(snap)
}

/// 覆盖层优先级：错误 > 结束 > 画质提示 > 加载 > 跳过提示。错误/结束独占整块画面，
/// 画质提示、加载与跳过共用小卡片（画质提示优先，避免切换反馈被加载卡片盖掉）。
fn pause_should_show(snap: &Snapshot, active: bool) -> bool {
    active
        && snap.paused
        && !snap.loading
        && !snap.ended
        && snap.error.is_none()
        && snap.quality_notice.is_none()
        && snap.volume_percent.is_none()
}

fn decide(snap: &Snapshot) -> (Mode, Mode) {
    if let Some(err) = snap.error.clone() {
        return (Mode::Error(err), Mode::Hidden);
    }
    if snap.ended {
        return (Mode::Ended { has_next: snap.has_next }, Mode::Hidden);
    }
    if let Some(notice) = &snap.quality_notice {
        return (Mode::Hidden, Mode::Notice(notice.clone()));
    }
    if let Some(percent) = snap.volume_percent {
        return (Mode::Hidden, Mode::Volume(percent));
    }
    if snap.loading {
        return (Mode::Hidden, Mode::Loading);
    }
    match snap.skip.clone() {
        Some((label, _)) => (Mode::Hidden, Mode::Skip { label }),
        None => (Mode::Hidden, Mode::Hidden),
    }
}

fn raise(conn: &RustConnection, win: Window) {
    let _ = conn.configure_window(
        win,
        &x11rb::protocol::xproto::ConfigureWindowAux::new()
            .stack_mode(x11rb::protocol::xproto::StackMode::ABOVE),
    );
}

fn draw_button(ctx: &Context, rect: (f64, f64, f64, f64), label: &str, primary: bool) {
    let (x, y, w, h) = rect;
    if primary {
        ctx.set_source_rgb(ACCENT.0, ACCENT.1, ACCENT.2);
    } else {
        ctx.set_source_rgba(1.0, 1.0, 1.0, 0.14);
    }
    rounded(ctx, x, y, w, h, 6.0);
    ctx.fill().ok();
    let tw = text_width(ctx, label, 13.0);
    text(ctx, label, x + (w - tw) / 2.0, y + h / 2.0 + 4.5, 13.0, FG);
}

fn rect_i16(r: (f64, f64, f64, f64)) -> (i16, i16, u16, u16) {
    (r.0 as i16, r.1 as i16, r.2 as u16, r.3 as u16)
}

fn text(ctx: &Context, s: &str, x: f64, y: f64, size: f64, color: (f64, f64, f64)) {
    ctx.select_font_face("Noto Sans CJK SC", FontSlant::Normal, FontWeight::Normal);
    ctx.set_source_rgb(color.0, color.1, color.2);
    ctx.set_font_size(size);
    ctx.move_to(x, y);
    ctx.show_text(s).ok();
}

fn text_width(ctx: &Context, s: &str, size: f64) -> f64 {
    ctx.select_font_face("Noto Sans CJK SC", FontSlant::Normal, FontWeight::Normal);
    ctx.set_font_size(size);
    ctx.text_extents(s).map(|e| e.x_advance()).unwrap_or(0.0)
}

fn centered(ctx: &Context, s: &str, w: i32, baseline: f64, size: f64, color: (f64, f64, f64)) {
    let tw = text_width(ctx, s, size);
    text(ctx, s, (w as f64 - tw) / 2.0, baseline, size, color);
}

/// 超宽时截断加省略号（错误原因可能很长）。
fn clip(ctx: &Context, s: &str, max_w: f64, size: f64) -> String {
    let mut out = s.to_string();
    while text_width(ctx, &out, size) > max_w && out.chars().count() > 4 {
        let cut = out
            .char_indices()
            .nth(out.chars().count().saturating_sub(2))
            .map(|(i, _)| i)
            .unwrap_or(0);
        out.truncate(cut);
        out.push('…');
    }
    out
}

fn rounded(ctx: &Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w / 2.0).min(h / 2.0);
    ctx.new_sub_path();
    ctx.arc(x + w - r, y + r, r, -std::f64::consts::FRAC_PI_2, 0.0);
    ctx.arc(x + w - r, y + h - r, r, 0.0, std::f64::consts::FRAC_PI_2);
    ctx.arc(x + r, y + h - r, r, std::f64::consts::FRAC_PI_2, std::f64::consts::PI);
    ctx.arc(x + r, y + r, r, std::f64::consts::PI, 1.5 * std::f64::consts::PI);
    ctx.close_path();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap_with_skip() -> Snapshot {
        let mut snap = Snapshot::default();
        snap.skip = Some(("跳过片头 10s".into(), 10.0));
        snap
    }

    #[test]
    fn skip_card_shows_only_when_active() {
        let snap = snap_with_skip();
        assert!(matches!(modes_for(&snap, true).1, Mode::Skip { .. }));
        let (big, small) = modes_for(&snap, false);
        assert!(matches!(big, Mode::Hidden));
        assert!(matches!(small, Mode::Hidden));
    }

    #[test]
    fn pause_icon_only_shows_for_active_paused_playback() {
        let mut snap = Snapshot::default();
        snap.paused = true;
        snap.pos_ms = 5_000;
        assert!(pause_should_show(&snap, true));
        assert!(!pause_should_show(&snap, false));

        snap.loading = true;
        assert!(!pause_should_show(&snap, true));
        snap.loading = false;
        snap.ended = true;
        assert!(!pause_should_show(&snap, true));
        snap.ended = false;
        snap.error = Some("播放失败".into());
        assert!(!pause_should_show(&snap, true));
    }

    #[test]
    fn quality_notice_precedes_loading_and_skip() {
        let mut snap = snap_with_skip();
        snap.loading = true;
        snap.quality_notice = Some(QualityNotice {
            message: "切换成功，已切换到 1080P".into(),
            success: true,
        });
        let (big, small) = decide(&snap);
        assert!(matches!(big, Mode::Hidden));
        assert!(matches!(small, Mode::Notice(QualityNotice { success: true, .. })));
        let (_, small) = modes_for(&snap, false);
        assert!(matches!(small, Mode::Hidden));
    }

    #[test]
    fn inactive_hides_every_overlay_kind() {
        for snap in [
            Snapshot::default(),
            snap_with_skip(),
            { let mut s = Snapshot::default(); s.loading = true; s },
            { let mut s = Snapshot::default(); s.ended = true; s },
            { let mut s = Snapshot::default(); s.error = Some("播放失败".into()); s },
        ] {
            let (big, small) = modes_for(&snap, false);
            assert!(matches!(big, Mode::Hidden));
            assert!(matches!(small, Mode::Hidden));
        }
    }
}
