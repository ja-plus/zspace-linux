//! `zspace-player` — 协议兼容的极空间播放器进程（Linux 原生，libvlc 后端）。
//!
//! 启动参数与官方 `UZPlayer.exe` 一致：
//!
//! ```text
//! zspace-player "%7B%22server%22%3A%7B%22ip%22%3A%22127.0.0.1%22%2C%22port%22%3A13612%7D%7D" \
//!                "1" "715,451" "zspace" zh "username=foo"
//! ```
//!
//! 第一个参数是 `encodeURIComponent(JSON.stringify({server:{ip,port}}))`。

mod bar;
mod lang;
mod mpv;
mod overlay;
mod protocol;
mod settings;
mod style;
mod ui;
mod vlc;

use protocol::FrameReader;
use serde_json::{json, Value};
use settings::Settings;
use std::collections::VecDeque;
use std::env;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::process::ExitCode;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// 渲染后端。
///
/// 默认走 mpv + gpu-next：VLC 4 的 libplacebo 输出没有接上 Dolby Vision 的
/// dovi 元数据（Netflix DV Profile 5 会整体发绿）。设置页的兼容/HDR/杜比
/// 三档通过 libplacebo 参数区分；VLC 仅作为回退。细节见 `src/mpv.rs`。
enum Backend {
    Vlc(vlc::Engine),
    Mpv(mpv::Engine),
}

#[derive(Debug, Clone, Copy, Default)]
struct SeekStatus {
    seekable: Option<bool>,
    seeking: bool,
    paused_for_cache: bool,
    seek_seq: u64,
    restart_seq: u64,
    displayed_restart_seq: u64,
}

/// 是否优先用 mpv。
///
/// 现在**默认全部走 mpv**：只有 mpv 的 libplacebo 会真正处理 Dolby Vision
/// 的 dovi 元数据（VLC 4 的 libplacebo 输出实测不处理，DV P5 会整体发绿），
/// 而且它不再依赖 libvlc 的 ABI 适配。
///
/// 设 `ZSPACE_BACKEND=vlc` 可以切回 libvlc 后端 —— VLC 那条路的代码完整保留，
/// 用来回退或对照测试。
fn prefers_mpv() -> bool {
    !std::env::var("ZSPACE_BACKEND")
        .map(|v| v.eq_ignore_ascii_case("vlc"))
        .unwrap_or(false)
}

impl Backend {
    fn new(paths: &vlc::VlcPaths, window_id: Option<u32>) -> Result<Self, String> {
        if prefers_mpv() {
            match mpv::Engine::new(window_id) {
                Ok(e) => {
                    log("使用 mpv 后端（libplacebo 渲染）");
                    return Ok(Backend::Mpv(e));
                }
                Err(e) => log(format!("mpv 后端不可用，回落 VLC: {e}")),
            }
        }
        let engine = vlc::Engine::new(paths)?;
        if let Some(id) = window_id {
            engine.set_xwindow(id);
        }
        Ok(Backend::Vlc(engine))
    }

    fn is_mpv(&self) -> bool {
        matches!(self, Backend::Mpv(_))
    }

    fn is_v4(&self) -> bool {
        match self {
            Backend::Vlc(e) => e.is_v4(),
            Backend::Mpv(e) => e.is_v4(),
        }
    }

    fn version(&self) -> String {
        match self {
            Backend::Vlc(e) => e.version(),
            Backend::Mpv(e) => e.version(),
        }
    }

    fn set_spherical_async(&mut self, enabled: bool, view: [i32; 4]) {
        if let Backend::Mpv(e) = self {
            e.set_spherical_async(enabled, view);
        }
    }

    fn set_spherical(&mut self, enabled: bool, view: [i32; 4]) -> Result<(), String> {
        match self {
            Backend::Vlc(_) => Err("VLC 回退引擎不支持 360° 投影".into()),
            Backend::Mpv(e) => e.set_spherical(enabled, view),
        }
    }

    fn media_info(&mut self) -> Vec<(String, String)> {
        match self {
            Backend::Vlc(_) => Vec::new(),
            Backend::Mpv(e) => e.media_info(),
        }
    }

    fn set_xwindow(&mut self, id: u32) {
        match self {
            Backend::Vlc(e) => e.set_xwindow(id),
            Backend::Mpv(e) => e.set_xwindow(id),
        }
    }

    fn open(&mut self, uri: &str, options: &[String]) -> Result<(), String> {
        match self {
            Backend::Vlc(e) => e.open(uri, options),
            Backend::Mpv(e) => e.open(uri, options),
        }
    }

    fn play(&mut self) -> i32 {
        match self {
            Backend::Vlc(e) => e.play(),
            Backend::Mpv(e) => e.play(),
        }
    }

    fn stop(&mut self) {
        match self {
            Backend::Vlc(e) => e.stop(),
            Backend::Mpv(e) => e.stop(),
        }
    }

    fn set_pause(&mut self, paused: bool) {
        match self {
            Backend::Vlc(e) => e.set_pause(paused),
            Backend::Mpv(e) => e.set_pause(paused),
        }
    }

    fn state(&mut self) -> i32 {
        match self {
            Backend::Vlc(e) => e.state(),
            Backend::Mpv(e) => e.state(),
        }
    }

    fn playback_ready(&mut self) -> bool {
        match self {
            Backend::Vlc(e) => e.state() == vlc::STATE_PLAYING && e.time_ms() > 0,
            Backend::Mpv(e) => e.playback_ready(),
        }
    }

    fn is_playing(&mut self) -> bool {
        match self {
            Backend::Vlc(e) => e.is_playing(),
            Backend::Mpv(e) => e.is_playing(),
        }
    }

    fn time_ms(&mut self) -> i64 {
        match self {
            Backend::Vlc(e) => e.time_ms(),
            Backend::Mpv(e) => e.time_ms(),
        }
    }

    fn length_ms(&mut self) -> i64 {
        match self {
            Backend::Vlc(e) => e.length_ms(),
            Backend::Mpv(e) => e.length_ms(),
        }
    }

    fn seek_ms(&mut self, ms: i64) {
        match self {
            Backend::Vlc(e) => e.seek_ms(ms),
            Backend::Mpv(e) => e.seek_ms(ms),
        }
    }

    fn seek_keyframe_ms(&mut self, ms: i64) {
        match self {
            Backend::Vlc(e) => e.seek_keyframe_ms(ms),
            Backend::Mpv(e) => e.seek_keyframe_ms(ms),
        }
    }

    fn seek_state(&mut self) -> SeekStatus {
        match self {
            Backend::Vlc(_) => SeekStatus::default(),
            Backend::Mpv(e) => {
                let (seekable, seeking, paused_for_cache, seek_seq, restart_seq, displayed_restart_seq) =
                    e.seek_state();
                SeekStatus {
                    seekable,
                    seeking,
                    paused_for_cache,
                    seek_seq,
                    restart_seq,
                    displayed_restart_seq,
                }
            }
        }
    }

    fn volume(&mut self) -> i32 {
        match self {
            Backend::Vlc(e) => e.volume(),
            Backend::Mpv(e) => e.volume(),
        }
    }

    fn set_volume(&mut self, volume: i32) -> i32 {
        match self {
            Backend::Vlc(e) => e.set_volume(volume),
            Backend::Mpv(e) => e.set_volume(volume),
        }
    }

    fn rate(&mut self) -> f32 {
        match self {
            Backend::Vlc(e) => e.rate(),
            Backend::Mpv(e) => e.rate(),
        }
    }

    fn set_rate(&mut self, rate: f32) -> f32 {
        match self {
            Backend::Vlc(e) => e.set_rate(rate),
            Backend::Mpv(e) => e.set_rate(rate),
        }
    }

    fn audio_tracks(&mut self) -> Vec<vlc::Track> {
        match self {
            Backend::Vlc(e) => e.audio_tracks(),
            Backend::Mpv(e) => e.audio_tracks(),
        }
    }

    fn subtitle_tracks(&mut self) -> Vec<vlc::Track> {
        match self {
            Backend::Vlc(e) => e.subtitle_tracks(),
            Backend::Mpv(e) => e.subtitle_tracks(),
        }
    }

    fn set_audio_ordinal(&mut self, ordinal: Option<usize>) -> Result<(), String> {
        match self {
            Backend::Vlc(e) => e.set_audio_ordinal(ordinal),
            Backend::Mpv(e) => e.set_audio_ordinal(ordinal),
        }
    }

    fn set_subtitle_ordinal(&mut self, ordinal: Option<usize>) -> Result<(), String> {
        match self {
            Backend::Vlc(e) => e.set_subtitle_ordinal(ordinal),
            Backend::Mpv(e) => e.set_subtitle_ordinal(ordinal),
        }
    }

    #[allow(dead_code)]
    fn add_subtitle(&mut self, uri: &str) -> Result<(), String> {
        match self {
            Backend::Vlc(e) => e.add_subtitle(uri),
            Backend::Mpv(e) => e.add_subtitle(uri),
        }
    }

    fn set_audio_channel(&mut self, channel: Option<i32>) -> i32 {
        match self {
            Backend::Vlc(e) => e.set_audio_channel(channel),
            Backend::Mpv(e) => e.set_audio_channel(channel),
        }
    }

    fn set_adjust(&mut self, option: i32, value: f32) {
        match self {
            Backend::Vlc(e) => e.set_adjust(option, value),
            Backend::Mpv(e) => e.set_adjust(option, value),
        }
    }

    fn set_adjust_enabled(&mut self, on: bool) {
        match self {
            Backend::Vlc(e) => e.set_adjust_enabled(on),
            Backend::Mpv(e) => e.set_adjust_enabled(on),
        }
    }

    /// 字幕延迟，微秒。VLC 有 spu-delay，mpv 用 sub-delay（秒）。
    fn set_subtitle_delay(&mut self, us: i64) -> Result<(), String> {
        match self {
            Backend::Vlc(e) => e.set_subtitle_delay(us),
            Backend::Mpv(e) => e.set_subtitle_delay(us),
        }
    }
    /// 字幕字号倍率：1.0 = 默认。
    fn set_subtitle_scale(&mut self, scale: f32) -> Result<(), String> {
        match self {
            Backend::Vlc(e) => e.set_subtitle_scale(scale),
            Backend::Mpv(e) => e.set_subtitle_scale(scale),
        }
    }
    /// 字幕位置：0 顶部 / 1 居中 / 2 底部。
    fn set_subtitle_position(&mut self, pos: usize) -> Result<(), String> {
        match self {
            Backend::Vlc(e) => e.set_subtitle_position(pos),
            Backend::Mpv(e) => e.set_subtitle_position(pos),
        }
    }
    /// 字幕颜色：0 白 / 1 黄 / 2 青 / 3 绿。
    fn set_subtitle_color(&mut self, color: usize) -> Result<(), String> {
        match self {
            Backend::Vlc(e) => e.set_subtitle_color(color),
            Backend::Mpv(e) => e.set_subtitle_color(color),
        }
    }

    fn adjust(&mut self, option: i32) -> f32 {
        match self {
            Backend::Vlc(e) => e.adjust(option),
            Backend::Mpv(e) => e.adjust(option),
        }
    }

    fn is_ended(&mut self) -> bool {
        match self {
            Backend::Vlc(e) => e.is_ended(),
            Backend::Mpv(e) => e.is_ended(),
        }
    }

    fn note_playing(&mut self) {
        match self {
            Backend::Vlc(e) => e.note_playing(),
            Backend::Mpv(e) => e.note_playing(),
        }
    }

    /// 每轮 tick 调一次：mpv 要读 IPC 里的属性变更。
    fn pump(&mut self) {
        if let Backend::Mpv(e) = self {
            e.pump();
        }
    }
}

impl settings::Adjustable for Backend {
    fn set_audio_channel(&mut self, channel: Option<i32>) -> i32 {
        Backend::set_audio_channel(self, channel)
    }
    fn set_adjust(&mut self, option: i32, value: f32) {
        Backend::set_adjust(self, option, value)
    }
    fn set_adjust_enabled(&mut self, on: bool) {
        Backend::set_adjust_enabled(self, on)
    }
}
use bar::{QualityNotice, Snapshot};
use ui::{AppWindow, UiOptions};

/// 循环播放模式名（日志与面板一致）
pub const LOOP_NAMES: [&str; 4] = ["顺序播放", "单视频循环", "全部循环", "随机循环"];

/// 控制栏弹层类型（bar.rs 与 main.rs 共用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuKind {
    /// 喇叭点开后向上浮出的垂直音量条
    Volume,
    Speed,
    Quality,
    Audio,
    Subtitle,
    /// 字幕弹层「搜索」：搜索框 + 在线结果 + 下载
    SubtitleSearch,
    /// 字幕弹层「+ 添加」：本地 / NAS / 在线搜索三个入口
    SubtitleAdd,
    /// 字幕弹层「调整」：延迟 / 字号 / 位置 / 颜色
    SubtitleAdjust,
    /// 选集弹层里的片头片尾设置。
    SkipSetting,
    Info,
    Episode,
    More,
}

#[derive(Debug, Clone)]
pub enum Command {
    TogglePause,
    SeekBy(f64),
    VolumeBy(i32),
    MuteToggle,
    AudioNext,
    SubtitleNext,
    NextEpisode,
    PrevEpisode,
    LoadLocalSubtitle,
    QualityNext,
    RateBy(f32),
    SeekTo(f64),
    ScrubStart,
    ScrubEnd(f64),
    SetRate(f32),
    SetVolume(i32),
    SelectQuality(usize),
    SelectAudio(usize),
    SelectSubtitle(i64),
    /// 字幕弹层头部「搜索」：9/1 在线搜索（`info` 为搜索词）
    SearchSubtitle(String),
    /// 9/2 取某个结果的字幕文件列表
    OpenSubtitleFiles(String),
    /// 9/3 下载在线字幕
    DownloadSubtitle { url: String, file_name: String },
    /// 10/2 添加 NAS 字幕文件（主进程上传并回 10/2）
    AddNasSubtitle(String),
    /// 「调整」面板：0=延迟 1=字号，dir=±1
    StepSubtitleSetting(usize, i32),
    /// 「调整」面板：2=位置 3=颜色，直接设索引
    SetSubtitleSetting(usize, usize),
    /// 「调整」面板恢复默认
    ResetSubtitleSetting,
    /// 删除一条 NAS/外挂字幕（官方 9/4，path/url 由主进程删除）。
    DeleteSubtitle(i64),
    PreviewSkip { previous: f64, start: f64, end: f64, preview: bool },
    /// 片头片尾设置：previous/start/end 秒，preview 是否显示预览。
    SetSkip { previous: f64, start: f64, end: f64, preview: bool },
    SetSpherical(bool),
    SetSphericalView(usize, i32),
    SetSphericalAngles(i32, i32),
    ResetSpherical,
    CopyInfo(String),
    PlayEpisode(usize),
    ToggleLoop,
    /// 循环播放模式（设置面板 4 项）：0 顺序 · 1 单视频 · 2 全部 · 3 随机
    SetLoopMode(usize),
    /// 连播集数：0 关闭 · N 播完 N 集停 · 255 一直连播
    SetAutoNext(u8),
    /// 睡眠定时循环：关闭 → 30 分钟 → 60 分钟 → 关闭。
    CycleSleepTimer,
    /// 直接设定睡眠定时（分钟），0 = 关闭
    SetSleepTimer(u32),
    /// 设置面板：声道（`AUDIO_CHANNELS` 索引），立即生效
    SetAudioChannel(usize),
    /// 设置面板：0 兼容 / 1 HDR / 2 杜比，需重开媒体
    SetHdrMode(usize),
    /// 设置面板：0 硬解 / 1 软解，需重开媒体
    SetDecodeMode(usize),
    /// 设置面板：0 默认解封装 / 1 原生解封装，需重开媒体
    SetDemuxMode(usize),
    /// 设置面板：图像调节第 `usize` 项改成 `i32`（-100..=100）
    SetAdjust(usize, i32),
    /// 设置面板：图像调节全部回 0
    ResetAdjust,
    /// 设置面板·个性化：步进器，`usize` 行号（0 快进 1 音量 2 缩放），`i32` 方向 ±1
    StepSetting(usize, i32),
    /// 快捷键总开关。
    ToggleShortcuts,
    /// 松手后是否精确到目标帧；关闭时只落关键帧以尽快恢复。
    SetSeekExact(bool),
    /// 结束页「重播」：回到 0 秒重新播。
    Replay,
    ToggleFullscreen,
    ToggleMaximized,
    ToggleSmallWindow,
    ZoomWindow(i32),
    BossKey,
    Quit,
}

pub enum Event {
    Command(Command),
    Net(Value),
    NetClosed(String),
}

// ---------------------------------------------------------------------------
// logging（只写 stderr；自测用重定向收集）
// ---------------------------------------------------------------------------

fn local_now() -> (String, String) {
    unsafe {
        let mut now: libc::time_t = 0;
        libc::time(&mut now);
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        let date = format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec
        );
        let ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .subsec_millis();
        let clock = format!("{:02}:{:02}:{:02}.{:03}", tm.tm_hour, tm.tm_min, tm.tm_sec, ms);
        (date, clock)
    }
}

pub fn log(msg: impl AsRef<str>) {
    let (_, clock) = local_now();
    let line = format!("[{clock}] [player] {}", msg.as_ref());
    eprintln!("{line}");
    // Electron pipes the player's stderr away, so also append to the log the
    // launcher documents (~/.config/zspace/logs/player.log).
    if let Some(home) = std::env::var_os("HOME") {
        let dir = std::path::PathBuf::from(home).join(".config/zspace/logs");
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("player.log"))
        {
            use std::io::Write as _;
            let _ = writeln!(f, "{line}");
        }
    }
}

// ---------------------------------------------------------------------------
// args
// ---------------------------------------------------------------------------

struct Args {
    encoded: Option<String>,
    zoom: f64,
    center: Option<(i16, i16)>,
    app_name: String,
    lang: String,
    username: Option<String>,
}

impl Default for Args {
    fn default() -> Self {
        Args {
            encoded: None,
            zoom: 1.0,
            center: None,
            app_name: "zspace".into(),
            lang: "zh".into(),
            username: None,
        }
    }
}

impl Args {
    /// 只接受官方 `UZPlayer.exe` 的 6 个位置参数，不引入额外命令行选项。
    fn parse() -> Args {
        let mut args = Args::default();
        let mut positional: Vec<String> = Vec::new();
        for arg in env::args().skip(1) {
            match arg.as_str() {
                other if other.starts_with("--") => {
                    log(format!("忽略未知参数 {other}（原版播放器同样不使用额外参数）"));
                }
                _ => positional.push(arg),
            }
        }

        if let Some(first) = positional.first() {
            args.encoded = Some(first.clone());
        }
        if let Some(zoom) = positional.get(1) {
            if let Ok(z) = zoom.parse::<f64>() {
                if z > 0.1 && z < 5.0 {
                    args.zoom = z;
                }
            }
        }
        if let Some(center) = positional.get(2) {
            if let Some((x, y)) = center.split_once(',') {
                if let (Ok(x), Ok(y)) = (x.parse::<i16>(), y.parse::<i16>()) {
                    args.center = Some((x, y));
                }
            }
        }
        if let Some(app) = positional.get(3) {
            if !app.is_empty() && !app.starts_with("username=") {
                args.app_name = app.clone();
            }
        }
        if let Some(lang) = positional.get(4) {
            if !lang.starts_with("username=") {
                args.lang = lang.clone();
            }
        }
        for p in positional.iter().skip(4) {
            if let Some(name) = p.strip_prefix("username=") {
                args.username = Some(name.to_string());
            }
        }
        args
    }

    fn server_from_cmd(&self) -> Option<(String, u16)> {
        let encoded = self.encoded.as_deref()?;
        let decoded = percent_decode(encoded);
        let v: Value = serde_json::from_str(&decoded).ok()?;
        let server = v.get("server")?;
        let ip = server.get("ip").and_then(|x| x.as_str()).unwrap_or("127.0.0.1");
        let port = server.get("port").and_then(|x| x.as_u64())? as u16;
        Some((ip.to_string(), port))
    }
}

fn percent_decode(s: &str) -> String {
    fn hex(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push(h << 4 | l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn port_from_conf(app_name: &str) -> Option<u16> {
    let mut dirs = Vec::new();
    if let Ok(xdg) = env::var("XDG_CONFIG_HOME") {
        dirs.push(std::path::PathBuf::from(xdg));
    }
    if let Ok(home) = env::var("HOME") {
        dirs.push(std::path::PathBuf::from(home).join(".config"));
    }
    for dir in dirs {
        for candidate in [dir.join(app_name).join("zspace.conf"), dir.join("zspace").join("zspace.conf")] {
            if let Ok(text) = std::fs::read_to_string(&candidate) {
                if let Ok(v) = serde_json::from_str::<Value>(&text) {
                    if let Some(port) = v.get("playerPort").and_then(|x| x.as_u64()) {
                        log(format!("从 {} 读取 playerPort={port}", candidate.display()));
                        return Some(port as u16);
                    }
                }
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// TCP
// ---------------------------------------------------------------------------

struct Socket {
    stream: TcpStream,
    client: Value,
    last_write: Instant,
}

impl Socket {
    fn new(stream: TcpStream) -> Result<Self, String> {
        let local = stream.local_addr().map_err(|e| e.to_string())?;
        let pid = std::process::id();
        let client = json!({
            "ip": "127.0.0.1",
            "pid": pid,
            "port": local.port().to_string(),
        });
        Ok(Socket { stream, client, last_write: Instant::now() })
    }

    /// One message per `write`, with a small gap so the Electron side never
    /// receives two JSON documents inside one `data` event (it does a bare
    /// `JSON.parse(chunk)`).
    fn send(&mut self, mut value: Value) {
        value["client"] = self.client.clone();
        let text = serde_json::to_string(&value).unwrap_or_default();
        let gap = self.last_write.elapsed();
        if gap < Duration::from_millis(25) {
            std::thread::sleep(Duration::from_millis(25) - gap);
        }
        if let Err(e) = self.stream.write_all(text.as_bytes()) {
            log(format!("发送消息失败: {e} ({text})"));
        } else {
            log(format!("发送 {text}"));
        }
        self.last_write = Instant::now();
    }
}

fn spawn_reader(mut stream: TcpStream, tx: Sender<Event>) {
    std::thread::spawn(move || {
        let mut reader = FrameReader::new();
        let mut buf = [0u8; 16 * 1024];
        loop {
            match stream.read(&mut buf) {
                Ok(0) => {
                    let _ = tx.send(Event::NetClosed("主进程关闭了连接".into()));
                    return;
                }
                Ok(n) => {
                    reader.feed(&buf[..n]);
                    loop {
                        match reader.next() {
                            Ok(Some(v)) => {
                                if tx.send(Event::Net(v)).is_err() {
                                    return;
                                }
                            }
                            Ok(None) => break,
                            Err(e) => {
                                let _ = tx.send(Event::NetClosed(format!("协议解析失败: {e}")));
                                return;
                            }
                        }
                    }
                }
                Err(e) => {
                    let _ = tx.send(Event::NetClosed(format!("读取失败: {e}")));
                    return;
                }
            }
        }
    });
}

fn connect_with_retry(addr: SocketAddr, timeout: Duration) -> Result<TcpStream, String> {
    let deadline = Instant::now() + timeout;
    let mut last = String::new();
    while Instant::now() < deadline {
        match TcpStream::connect_timeout(&addr, Duration::from_millis(300)) {
            Ok(stream) => {
                stream.set_nodelay(true).ok();
                return Ok(stream);
            }
            Err(e) => {
                last = e.to_string();
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
    Err(format!("连接 {addr} 失败: {last}"))
}

/// The Deepin VLC bundle (`/opt/apps/org.videolan.www.vlc/files`) ships its own
/// FFmpeg under `ffmpeg445/lib`; plugins link `libavcodec.so.58` etc. Those
/// directories must be on `LD_LIBRARY_PATH` *before* the process starts, so the
/// player re-executes itself once with the bundle layout added.
fn maybe_reexec_for_bundled_vlc(paths: &vlc::VlcPaths) -> Result<(), String> {
    if env::var_os("ZSPACE_PLAYER_ENV_READY").is_some() {
        return Ok(());
    }
    let plugins = match &paths.plugins {
        Some(p) => p,
        None => return Ok(()),
    };
    // <root>/lib/vlc/plugins -> <root>
    let root = match plugins.parent().and_then(|p| p.parent()).and_then(|p| p.parent()) {
        Some(root) => root,
        None => return Ok(()),
    };
    let ffmpeg_lib = root.join("ffmpeg445/lib");
    if !ffmpeg_lib.is_dir() {
        return Ok(());
    }
    let lib_dir = root.join("lib");
    let arch_dir = root.join("lib").join(match std::env::consts::ARCH {
        "x86_64" => "x86_64-linux-gnu",
        "aarch64" => "aarch64-linux-gnu",
        _ => "x86_64-linux-gnu",
    });

    let mut additions: Vec<String> = Vec::new();
    for dir in [&lib_dir, &arch_dir, &ffmpeg_lib] {
        if dir.is_dir() {
            additions.push(dir.display().to_string());
        }
    }
    let current = env::var("LD_LIBRARY_PATH").unwrap_or_default();
    let missing = additions
        .iter()
        .any(|dir| !current.split(':').any(|existing| existing == dir));
    if !missing {
        return Ok(());
    }

    let mut combined = additions.clone();
    if !current.is_empty() {
        combined.push(current);
    }
    env::set_var("LD_LIBRARY_PATH", combined.join(":"));
    env::set_var("ZSPACE_PLAYER_ENV_READY", "1");
    log(format!(
        "为 VLC 捆绑 FFmpeg 重启自身: LD_LIBRARY_PATH={}",
        env::var("LD_LIBRARY_PATH").unwrap_or_default()
    ));

    use std::os::unix::process::CommandExt;
    let exe = env::current_exe().map_err(|e| e.to_string())?;
    let err = std::process::Command::new(exe)
        .args(env::args_os().skip(1))
        .exec();
    Err(err.to_string())
}

// ---------------------------------------------------------------------------
// player state machine
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SubtitleTarget {
    Off,
    Embedded { ordinal: usize, nas_index: Option<i64> },
    Nas(i64),
}

impl SubtitleTarget {
    fn protocol_index(self) -> i64 {
        match self {
            Self::Off => -1,
            Self::Embedded { ordinal, nas_index } => nas_index.unwrap_or(ordinal as i64),
            Self::Nas(index) => index,
        }
    }

    fn is_off(self) -> bool {
        matches!(self, Self::Off)
    }
}

#[derive(Debug, Clone, Copy)]
enum PendingKind {
    /// 等主进程用 `11/3` 回新的播放地址（转码流 seek）。
    Seek { target: f64 },
    /// 等主进程用 `6/3` 回新的播放地址（转码流切音轨）。
    Audio { index: usize },
    /// 等主进程用 `11/3` 回字幕索引（`11/2`，不重新出地址）。
    Subtitle { target: SubtitleTarget },
    /// 等主进程用 `7/3` 回新码流地址（`7/1`）。
    Quality { index: usize },
}

struct Pending {
    kind: PendingKind,
    sent_at: Instant,
}

struct PlayState {
    api_host: String,
    current: Option<Value>,
    current_uri: Option<String>,
    /// 当前剧集标签（"第6集"）。换集时更新；切码流/seek 不会把它冲掉。
    episode_label: String,
    audio_ordinal: Option<usize>,
    subtitle_target: SubtitleTarget,
    subtitle_list: Vec<Value>,
    track_preference: Option<TrackPreference>,
    /// 9/4 删除成功后刷新一次 12/2 列表。
    subtitle_refresh_at: Option<Instant>,
    episode_list: Vec<Value>,
    episode_index: Option<usize>,
    collection_info: Option<Value>,
    /// 5/5 / 5/3 的 playList（版本/码流来源）。
    play_list: Vec<Value>,
    /// 7/5 或 playList item 里的码流列表。
    format_list: Vec<Value>,
    format_index: Option<usize>,
    /// 已发出、还没等到 7/3 的码流切换。转码可能要十几秒，pending 超时后
    /// 迟到的 7/3 仍要靠它补成功提示和选中态。
    quality_request: Option<(usize, Instant)>,
    /// 9/x 返回的在线字幕搜索结果：1=影片列表，2=该影片的字幕文件列表。
    online_subs: Vec<Value>,
    online_sub_stage: u8,
    online_sub_status: String,
    subtitle_search_query: String,
    subtitle_download_pending: bool,
    tracks_applied: bool,
    tracks_deadline: Instant,
    tracks_retry_at: Option<Instant>,
    started_ack: bool,
    subtitle_hash: String,
    subtitle_setting: Value,
    chapter: String,
    last_progress: Instant,
    last_heartbeat: Instant,
    finished: bool,
    looping: bool,
    /// 睡眠定时：剩余分钟数（None = 关闭）与到点时刻。
    sleep_min: Option<u32>,
    sleep_deadline: Option<Instant>,
    /// 音量百分比浮层：(百分比, 开始时刻)。
    volume_notice: Option<(i32, Instant)>,
    /// 首帧未输出/等主进程重新出地址时为真（覆盖层「正在加载」）。
    loading: bool,
    /// 画质提示与展示时刻；切换中不自动消失，成功提示停留 3 秒。
    quality_notice: Option<(QualityNotice, Instant)>,
    /// seek 期间单独的加载标记：和 `loading` 分开，免得 tick 里
    /// 「已在播放就清 loading」把刚弹出的卡片瞬间抹掉。
    seek_loading: bool,
    /// 播放错误原因（8/1 或 libvlc 报错），覆盖层整块显示错误页。
    error: Option<String>,
    stop_sent: bool,
    pending: Option<Pending>,
    /// 设置面板里真正生效的那些项（声道/硬软解/解封装/HDR/图像/步长/连播）
    settings: Settings,
    /// 本地 seek 之后等待播放器确认恢复的一次任务。
    seek_watch: Option<SeekWatch>,
    scrubbing: bool,
    scrub_resume: bool,
    /// 本次连播已经播完的集数（「按集数」定时用）
    episodes_played: u32,
    /// 已经在请求下一集，等新地址期间不要再触发一次
    advancing: bool,
    /// 本次会话的 `adjust` 是否已落到 vout 上（vout 建好之前写不进去）
    adjust_applied: bool,
    adjust_retry_at: Option<Instant>,
    adjust_tries: u8,
}

impl PlayState {
    fn new() -> Self {
        let now = Instant::now();
        PlayState {
            api_host: String::new(),
            current: None,
            current_uri: None,
            episode_label: String::new(),
            audio_ordinal: None,
            subtitle_target: SubtitleTarget::Off,
            subtitle_list: Vec::new(),
            track_preference: None,
            subtitle_refresh_at: None,
            episode_list: Vec::new(),
            episode_index: None,
            collection_info: None,
            play_list: Vec::new(),
            format_list: Vec::new(),
            format_index: None,
            quality_request: None,
            online_subs: Vec::new(),
            online_sub_stage: 0,
            online_sub_status: String::new(),
            subtitle_search_query: String::new(),
            subtitle_download_pending: false,
            tracks_applied: false,
            tracks_deadline: now,
            tracks_retry_at: None,
            started_ack: false,
            subtitle_hash: String::new(),
            subtitle_setting: json!({"offset": "0.0", "position": "", "colour": "", "size": ""}),
            chapter: String::new(),
            last_progress: now,
            last_heartbeat: now,
            finished: false,
            looping: false,
            sleep_min: None,
            sleep_deadline: None,
            volume_notice: None,
            loading: true,
            quality_notice: None,
            seek_loading: false,
            error: None,
            stop_sent: false,
            pending: None,
            settings: Settings::default(),
            seek_watch: None,
            scrubbing: false,
            scrub_resume: false,
            episodes_played: 0,
            advancing: false,
            adjust_applied: false,
            adjust_retry_at: None,
            adjust_tries: 0,
        }
    }
}

/// 本地 seek 的核对任务：mpv 用 seeking/playback-restart 与实际输出帧确认恢复，
/// VLC 没有对应事件，退化为核对位置是否变化。
#[derive(Clone, Copy)]
struct SeekWatch {
    target: f64,
    at: Instant,
    before_ms: i64,
    seek_seq: u64,
    restart_seq: u64,
}

/// 覆盖层「正在加载」：首帧/重新出地址，或本地 seek 还没确认落位。
/// 两者分开保存，避免 tick 里「已经恢复就清 loading」把 seek 卡片秒关。
fn loading_for(st: &PlayState) -> bool {
    (st.loading || st.seek_loading) && !st.finished
}

fn mpv_seek_landed(status: SeekStatus, watch: SeekWatch) -> bool {
    status.seek_seq > watch.seek_seq
        && status.restart_seq > watch.restart_seq
        && status.displayed_restart_seq >= status.restart_seq
        && !status.seeking
}

fn seek_settled_by_playback(
    status: SeekStatus,
    watch: SeekWatch,
    time_ms: i64,
    elapsed: Duration,
) -> bool {
    if status.seeking || status.paused_for_cache || elapsed < Duration::from_millis(1500) {
        return false;
    }
    let current_s = time_ms as f64 / 1000.0;
    let moved = (time_ms - watch.before_ms).abs() >= 200;
    (current_s - watch.target).abs() <= 2.5 || moved
}

fn set_quality_notice(st: &mut PlayState, success: bool, target: &str) {
    let message = if success {
        format!("切换成功，已切换到 {target}")
    } else {
        "正在切换画质中".to_string()
    };
    st.quality_notice = Some((QualityNotice { message, success }, Instant::now()));
}

fn expire_quality_notice(st: &mut PlayState) {
    let expired = st.quality_notice.as_ref().is_some_and(|(notice, at)| {
        notice.success && at.elapsed() >= Duration::from_secs(3)
    });
    if expired {
        st.quality_notice = None;
    }
}

/// 7/3 成功（含 pending 超时后的迟到回包）：落选中态 + 成功提示。
/// 转码切 1080P 时主进程要十几秒才回地址，不能因为 8s pending 超时就把
/// 成功提示丢掉——用户看到的就是「切成功了但没有提示」。
fn finish_quality_switch(st: &mut PlayState, index: usize) {
    st.format_index = Some(index);
    st.quality_request = None;
    let target = quality_notice_target(st, index);
    if st.error.is_none() {
        set_quality_notice(st, true, &target);
    } else {
        st.quality_notice = None;
    }
    log(format!("画质切换成功: index={index} target={target}"));
}

fn quality_notice_target(st: &PlayState, index: usize) -> String {
    let format = st.format_list.get(index).or_else(|| {
        st.current.as_ref().filter(|_| st.format_index == Some(index))
    });
    let Some(format) = format else {
        return "目标画质".to_string();
    };
    for key in ["resolution", "quality", "label", "name"] {
        if let Some(text) = format.get(key).and_then(|v| v.as_str()) {
            if let Some(p) = p_resolution(text) {
                return p;
            }
        }
    }
    if let Some(height) = format.get("h").and_then(as_f64).filter(|h| *h > 0.0) {
        return format!("{}P", height.round() as u32);
    }
    ["label", "name", "quality", "resolution"]
        .iter()
        .find_map(|key| format.get(*key).and_then(|v| v.as_str()))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("目标画质")
        .to_string()
}

fn p_resolution(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    for (start, ch) in lower.char_indices() {
        if !ch.is_ascii_digit() {
            continue;
        }
        let mut end = start + 1;
        while lower.as_bytes().get(end).is_some_and(u8::is_ascii_digit) {
            end += 1;
        }
        if lower[end..].starts_with('p') {
            return Some(format!("{}P", &text[start..end]));
        }
    }
    None
}

fn as_i64(v: &Value) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_u64().map(|n| n as i64))
        .or_else(|| v.as_f64().map(|n| n as i64))
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

fn as_f64(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_i64().map(|n| n as f64))
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

fn field(v: &Value, name: &str) -> Option<i64> {
    v.get(name).and_then(as_i64)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct TrackPreference {
    media_key: String,
    audio_index: Option<usize>,
    subtitle_index: Option<i64>,
}

impl TrackPreference {
    fn path() -> Option<std::path::PathBuf> {
        let dir = env::var_os("XDG_CONFIG_HOME")
            .map(std::path::PathBuf::from)
            .or_else(|| env::var_os("HOME").map(|home| std::path::PathBuf::from(home).join(".config")))?
            .join("zspace");
        Some(dir.join("track-preferences.json"))
    }

    fn load() -> Option<Self> {
        let text = std::fs::read_to_string(Self::path()?).ok()?;
        let value: Value = serde_json::from_str(&text).ok()?;
        let media_key = value.get("media_key")?.as_str()?.to_string();
        if media_key.is_empty() {
            return None;
        }
        Some(Self {
            media_key,
            audio_index: value.get("audio_index").and_then(as_i64).and_then(|v| (v >= 0).then_some(v as usize)),
            subtitle_index: value.get("subtitle_index").and_then(as_i64),
        })
    }

    fn save(&self) {
        let Some(path) = Self::path() else { return };
        let Some(dir) = path.parent() else { return };
        if std::fs::create_dir_all(dir).is_err() {
            return;
        }
        let tmp = dir.join(format!("track-preferences.{}.tmp", std::process::id()));
        let value = json!({
            "media_key": self.media_key,
            "audio_index": self.audio_index.map(|v| v as i64),
            "subtitle_index": self.subtitle_index,
        });
        let result = (|| -> std::io::Result<()> {
            use std::os::unix::fs::OpenOptionsExt;
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp)?;
            serde_json::to_writer(&mut file, &value)?;
            file.flush()?;
            std::fs::rename(&tmp, &path)
        })();
        if let Err(e) = result {
            log(format!("保存音轨/字幕选择失败: {e}"));
            let _ = std::fs::remove_file(tmp);
        }
    }
}

fn media_key(item: &Value) -> Option<String> {
    for key in ["file_path", "encrypted_path", "file_name", "title", "name"] {
        if let Some(value) = item.get(key).and_then(|v| v.as_str()).map(str::trim).filter(|v| !v.is_empty()) {
            return Some(format!("{key}:{value}"));
        }
    }
    None
}

fn same_media(previous: Option<&Value>, item: &Value) -> bool {
    match (previous.and_then(media_key), media_key(item)) {
        (Some(previous), Some(current)) => previous == current,
        _ => false,
    }
}

fn restore_item_tracks(st: &mut PlayState, item: &Value, new_session: bool) {
    let same = same_media(st.current.as_ref(), item);
    let key = media_key(item);
    let saved = st.track_preference.as_ref().filter(|pref| Some(&pref.media_key) == key.as_ref());
    let incoming_audio = field(item, "audio_index").and_then(|v| (v >= 0).then_some(v as usize));
    st.audio_ordinal = if new_session && same {
        st.audio_ordinal.or(incoming_audio)
    } else if new_session {
        saved.and_then(|pref| pref.audio_index).or(incoming_audio)
    } else {
        incoming_audio.or_else(|| if same { st.audio_ordinal } else { saved.and_then(|pref| pref.audio_index) })
    };

    if let Some(list) = item.get("subtitle_list").and_then(|v| v.as_array()) {
        if same {
            let mut merged = st.subtitle_list.clone();
            for entry in list {
                if let Some(index) = field(entry, "index") {
                    if let Some(existing) = merged.iter_mut().find(|old| field(old, "index") == Some(index)) {
                        *existing = entry.clone();
                        continue;
                    }
                }
                merged.push(entry.clone());
            }
            st.subtitle_list = merged;
        } else {
            st.subtitle_list = list.clone();
        }
    } else if new_session && !same {
        st.subtitle_list.clear();
    }
    let incoming_subtitle = field(item, "subtitle_index");
    let previous_subtitle = st.subtitle_target;
    let index = if new_session && same {
        Some(previous_subtitle.protocol_index())
    } else if new_session {
        saved.and_then(|pref| pref.subtitle_index).or(incoming_subtitle)
    } else {
        incoming_subtitle.or_else(|| {
            if same {
                Some(previous_subtitle.protocol_index())
            } else {
                saved.and_then(|pref| pref.subtitle_index)
            }
        })
    };
    st.subtitle_target = match index {
        Some(index) if !new_session
            && index == previous_subtitle.protocol_index()
            && subtitle_entry(st, index).is_none() => previous_subtitle,
        Some(index) => subtitle_target_for_index(st, index),
        None => SubtitleTarget::Off,
    };
}

fn save_track_preference(st: &mut PlayState) {
    let Some(media_key) = st.current.as_ref().and_then(media_key) else { return };
    let previous = st.track_preference.clone().filter(|pref| pref.media_key == media_key);
    let preference = TrackPreference {
        media_key,
        audio_index: st.audio_ordinal.or(previous.as_ref().and_then(|pref| pref.audio_index)),
        subtitle_index: Some(st.subtitle_target.protocol_index())
            .or(previous.as_ref().and_then(|pref| pref.subtitle_index)),
    };
    preference.save();
    st.track_preference = Some(preference);
}

fn preferred_subtitle_target(st: &PlayState) -> Option<SubtitleTarget> {
    let key = st.current.as_ref().and_then(media_key)?;
    let index = st.track_preference.as_ref()
        .filter(|pref| pref.media_key == key)?
        .subtitle_index?;
    Some(if st.subtitle_target.protocol_index() == index {
        st.subtitle_target
    } else {
        subtitle_target_for_index(st, index)
    })
}

fn selected_audio_ordinal(tracks: &[vlc::Track]) -> Option<usize> {
    tracks.iter().position(|track| track.selected)
}

fn audio_menu_rows(engine_tracks: &[vlc::Track], requested: Option<usize>) -> Vec<(String, bool)> {
    let tracks: Vec<_> = engine_tracks.iter().filter(|track| track.id >= 0).cloned().collect();
    let selected = tracks.iter().position(|track| track.selected).or(requested);
    tracks
        .iter()
        .enumerate()
        .map(|(i, track)| {
            let name = track.name.trim();
            let label = if name.is_empty() {
                format!("音轨 {}", i + 1)
            } else {
                name.to_string()
            };
            (label, selected == Some(i))
        })
        .collect()
}

fn subtitle_entry(st: &PlayState, index: i64) -> Option<&Value> {
    st.subtitle_list.iter().find(|item| field(item, "index") == Some(index))
}

fn subtitle_is_external(entry: &Value) -> bool {
    entry.get("external").and_then(Value::as_bool).unwrap_or(false)
        || entry.get("url").and_then(Value::as_str).is_some_and(|url| !url.is_empty())
}

fn embedded_ordinal(st: &PlayState, index: i64) -> usize {
    st.subtitle_list.iter()
        .filter(|entry| !subtitle_is_external(entry))
        .position(|entry| field(entry, "index") == Some(index))
        .unwrap_or(index.max(0) as usize)
}

fn subtitle_target_for_index(st: &PlayState, index: i64) -> SubtitleTarget {
    if index < 0 {
        return SubtitleTarget::Off;
    }
    match subtitle_entry(st, index) {
        Some(entry) if subtitle_is_external(entry) => SubtitleTarget::Nas(index),
        Some(_) => SubtitleTarget::Embedded { ordinal: embedded_ordinal(st, index), nas_index: Some(index) },
        None => SubtitleTarget::Embedded { ordinal: index as usize, nas_index: None },
    }
}

fn subtitle_menu(st: &PlayState, engine_tracks: &[vlc::Track]) -> Vec<(SubtitleTarget, String, bool)> {
    let mut rows = vec![(SubtitleTarget::Off, "不显示字幕".to_string(), st.subtitle_target.is_off())];
    let mut used = vec!["不显示字幕".to_string()];
    let mut has_protocol_embedded = false;
    for (i, entry) in st.subtitle_list.iter().enumerate() {
        let Some(index) = field(entry, "index") else { continue };
        let external = subtitle_is_external(entry);
        has_protocol_embedded |= !external;
        let target = if external {
            SubtitleTarget::Nas(index)
        } else {
            SubtitleTarget::Embedded { ordinal: embedded_ordinal(st, index), nas_index: Some(index) }
        };
        let label = lang::dedupe(subtitle_label(entry, i), &mut used);
        rows.push((target, label, st.subtitle_target == target));
    }
    if !has_protocol_embedded {
        for (ordinal, track) in engine_tracks.iter().filter(|track| !track.external).enumerate() {
            let name = track.name.trim();
            let label = lang::dedupe(if name.is_empty() {
                format!("内嵌字幕 {}", ordinal + 1)
            } else {
                name.to_string()
            }, &mut used);
            let target = SubtitleTarget::Embedded { ordinal, nas_index: None };
            rows.push((target, label, st.subtitle_target == target));
        }
    }
    rows
}

/// `new_session` 只在“换片/换集”时为 true；seek / 切轨导致的重新出地址
/// 不重复上报 `1/2`（与官方日志一致：一次播放会话只有一条 1/2）。
fn start_item(
    engine: &mut Backend,
    st: &mut PlayState,
    item: &Value,
    uri: &str,
    new_session: bool,
) {
    let seek = item
        .get("seek")
        .and_then(as_f64)
        .or_else(|| item.get("start_time").and_then(as_f64))
        .unwrap_or(0.0)
        .max(0.0);

    let mut options: Vec<String> = Vec::new();
    if seek > 0.5 {
        options.push(format!(":start-time={seek:.3}"));
    }
    if uri.starts_with("http://") || uri.starts_with("https://") {
        options.push(":network-caching=1500".into());
    }
    if let Some(ua) = item.get("user-agent").and_then(|v| v.as_str()) {
        if !ua.is_empty() {
            options.push(format!(":http-user-agent={ua}"));
        }
    }
    // 设置面板里需要「重开媒体才生效」的项（硬解/解封装/HDR 输出）
    if engine.is_mpv() {
        options.extend(st.settings.mpv_options());
    } else {
        options.extend(st.settings.media_options(engine.is_v4()));
    }

    log(format!(
        "开始播放 uri={uri} seek={seek:.1}s options={options:?} title={}",
        item.get("label").and_then(|v| v.as_str()).unwrap_or("")
    ));

    st.loading = true;
    st.seek_loading = false;
    st.seek_watch = None;
    st.error = None;
    if let Err(e) = engine.open(uri, &options) {
        log(format!("打开媒体失败: {e}"));
        st.loading = false;
        st.error = Some(e);
        return;
    }
    let rc = engine.play();
    if rc != 0 {
        log(format!("libvlc_media_player_play 返回 {rc}"));
    }

    restore_item_tracks(st, item, new_session);
    st.current = Some(item.clone());
    st.current_uri = Some(uri.to_string());
    st.online_subs.clear();
    st.online_sub_stage = 0;
    st.online_sub_status.clear();
    st.subtitle_download_pending = false;
    let formats = item
        .get("format_list")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if !formats.is_empty() {
        st.format_list = formats;
    }
    st.format_index = field(item, "format_index")
        .map(|v| v.max(0) as usize)
        .or_else(|| {
            let current = item.get("current_fmt").and_then(|v| v.as_str())?;
            st.format_list
                .iter()
                .position(|fmt| fmt.get("mod").and_then(|v| v.as_str()) == Some(current))
        });
    if !st.episode_list.is_empty() {
        let file_path = item.get("file_path").and_then(|v| v.as_str()).unwrap_or("");
        st.episode_index = st.episode_list.iter().position(|ep| {
            ep.get("file_path").and_then(|v| v.as_str()) == Some(file_path)
        });
    }
    st.subtitle_hash = item
        .get("subtitle_hash")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    st.subtitle_setting = item
        .get("subtitle_setting")
        .cloned()
        .unwrap_or_else(|| json!({"offset": "0.0", "position": "", "colour": "", "size": ""}));
    apply_subtitle_setting(engine, st);
    st.chapter = item
        .get("play_chapter")
        .map(|v| match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        })
        .unwrap_or_default();
    st.tracks_applied = false;
    st.tracks_retry_at = Some(Instant::now() + Duration::from_millis(400));
    st.finished = false;
    st.stop_sent = false;
    // 新的一集起来了：连播的"等新地址"状态解除
    st.advancing = false;
    if new_session {
        // 用户主动换片/换集：按集数的计数重新开始
        st.episodes_played = 0;
        // 集数标签只在换集时更新；切码流/seek 的 item 往往没有 episode 字段。
        st.episode_label = episode_badge(item).unwrap_or_default();
    }
    st.tracks_deadline = Instant::now() + Duration::from_secs(20);
    if new_session {
        st.started_ack = false;
    }
    st.last_progress = Instant::now();
    st.last_heartbeat = Instant::now();
    // vout 还没建起来，adjust 写不进去；交给 tick 到点重试一次。
    st.adjust_applied = false;
    st.adjust_tries = 0;
    st.adjust_retry_at = Some(Instant::now() + Duration::from_millis(400));
}

/// 设置里改的媒体级选项（硬解/解封装/HDR 输出）只在 `open` 时生效，
/// 所以改完要按当前进度把同一个媒体重开一次。
fn reopen_current(engine: &mut Backend, st: &mut PlayState, why: &str) {
    let Some(uri) = st.current_uri.clone() else {
        log(format!("{why}：还没开始播放，已记录，下次打开媒体时生效"));
        return;
    };
    if st.finished {
        log(format!("{why}：播放已结束，等下次打开媒体时生效"));
        return;
    }
    let pos_ms = engine.time_ms().max(0);
    // 状态要在 stop 之前取，open 里第一步就是 stop
    let was_paused = engine.state() == vlc::STATE_PAUSED;
    let rate = engine.rate();

    let mut options: Vec<String> = Vec::new();
    if pos_ms > 500 {
        options.push(format!(":start-time={:.3}", pos_ms as f64 / 1000.0));
    }
    if uri.starts_with("http://") || uri.starts_with("https://") {
        options.push(":network-caching=1500".into());
    }
    if let Some(ua) = st
        .current
        .as_ref()
        .and_then(|i| i.get("user-agent"))
        .and_then(|v| v.as_str())
    {
        if !ua.is_empty() {
            options.push(format!(":http-user-agent={ua}"));
        }
    }
    if engine.is_mpv() {
        options.extend(st.settings.mpv_options());
    } else {
        options.extend(st.settings.media_options(engine.is_v4()));
    }

    log(format!(
        "{why}：按 {:.1}s 重开媒体 options={options:?}",
        pos_ms as f64 / 1000.0
    ));
    st.loading = true;
    st.seek_loading = false;
    st.seek_watch = None;
    if let Err(e) = engine.open(&uri, &options) {
        log(format!("重开媒体失败: {e}"));
        st.error = Some(e);
        return;
    }
    engine.play();
    if (rate - 1.0).abs() > 0.01 {
        engine.set_rate(rate);
    }
    if was_paused {
        engine.set_pause(true);
    }
    // 新 vout 起来后要重新把 adjust / 声道压进去
    st.adjust_applied = false;
    st.adjust_tries = 0;
    st.adjust_retry_at = Some(Instant::now() + Duration::from_millis(400));
    st.settings.apply_audio_channel(engine);
    st.tracks_applied = false;
    st.tracks_retry_at = Some(Instant::now() + Duration::from_millis(400));
    st.tracks_deadline = Instant::now() + Duration::from_secs(20);
}

/// 片头片尾提示：`12/3` collectionInfo.skip 的 `start`/`end`（秒）。
/// 官方语义：`start` = 片头结束点，`end` = 片尾开始点。
/// 位置落在片头区间就给「跳过片头」，落在片尾区间给「跳过片尾」，
/// 文案里带剩余秒数，和官方浮层的倒计时一致。
fn skip_hint(st: &PlayState, pos_ms: i64, len_ms: i64) -> Option<(String, f64)> {
    let skip = st.collection_info.as_ref()?.get("skip")?;
    let start = skip.get("start").and_then(as_f64).unwrap_or(0.0);
    let end = skip.get("end").and_then(as_f64).unwrap_or(0.0);
    let pos = (pos_ms as f64 / 1000.0).max(0.0);
    let len = len_ms as f64 / 1000.0;
    if start > 1.0 && pos < start - 0.5 {
        let left = (start - pos).ceil().max(0.0) as i64;
        return Some((format!("跳过片头 {left}s"), start));
    }
    if end > 1.0 && len > end + 1.0 && pos >= end && pos < len - 1.0 {
        let left = (len - pos).ceil().max(0.0) as i64;
        return Some((format!("跳过片尾 {left}s"), (len - 0.5).max(0.0)));
    }
    None
}


/// 字幕条目的显示名。优先级：
/// `tags.title`（"简体中文"这种最具体） → 顶层 `label/name/title`
/// → `tags.language`/`language` 映射成中文（中文 / 英文 / 日语…）
/// → 文件名 → 「字幕 N」。
///
/// 之前只看顶层 `label/name/title/language`，而 NAS 的语言在 `tags.language` 里，
/// 于是整个列表全是「字幕 1、字幕 2」，看不出哪条是中文。
fn subtitle_label(sub: &Value, i: usize) -> String {
    let tags = sub.get("tags");
    let from_tags = |key: &str| -> Option<String> {
        tags.and_then(|t| t.get(key))
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    if let Some(title) = from_tags("title") {
        return title;
    }
    for k in ["label", "name", "title"] {
        if let Some(s) = sub.get(k).and_then(|v| v.as_str()) {
            let s = s.trim();
            if !s.is_empty() {
                return s.to_string();
            }
        }
    }
    let lang_code = from_tags("language").or_else(|| {
        sub.get("language")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    });
    if let Some(code) = lang_code {
        if let Some(zh) = lang::zh_name(&code) {
            // 外挂字幕带上扩展名会更有用，这里只标语言，保持列表短
            return zh.to_string();
        }
        return code.to_ascii_uppercase();
    }
    // 再退一步：用文件名，至少能区分「第01集.chs.srt」和「第01集.eng.srt」
    for k in ["file_name", "path", "url"] {
        if let Some(p) = sub.get(k).and_then(|v| v.as_str()) {
            let base = p.rsplit(['/', '\\']).next().unwrap_or(p);
            if !base.is_empty() {
                return base.to_string();
            }
        }
    }
    format!("字幕 {}", i + 1)
}

/// 在线字幕结果里第一个非空字符串字段。
fn first_str(v: &Value, keys: &[&str]) -> String {
    for k in keys {
        if let Some(s) = v.get(*k).and_then(|x| x.as_str()) {
            if !s.trim().is_empty() {
                return s.trim().to_string();
            }
        }
        if let Some(n) = v.get(*k).and_then(as_i64) {
            return n.to_string();
        }
    }
    String::new()
}

/// 把 9/1（影片列表）或 9/2（文件列表）的 info_list 变成弹层行。
/// 元组：(主标题, 副标题, ID, URL, 阶段)。
fn online_search_items(st: &PlayState) -> Vec<(String, String, String, String, u8)> {
    let stage = st.online_sub_stage;
    st.online_subs
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let label = first_str(
                v,
                if stage == 2 {
                    &["file_name", "name", "title", "sub_title", "language"]
                } else {
                    &["title", "name", "sub_title", "file_name", "video_name"]
                },
            );
            let label = if label.is_empty() { format!("字幕 {}", i + 1) } else { label };
            let sub = first_str(
                v,
                &["language", "lang", "year", "format", "file_count", "download_count", "desc", "size"],
            );
            let id = first_str(v, &["sub_id", "id", "sid", "msg_id", "file_name", "name"]);
            let url = first_str(v, &["download_url", "url", "link"]);
            (label, sub, id, url, stage.max(1))
        })
        .collect()
}

/// 从 JSON 对象里取第一个非空标题字段。
fn title_from(v: Option<&Value>) -> Option<String> {
    let obj = v?;
    // 注意：不能用 find_map + filter —— NAS 常把 title 给成空串，
    // filter 掉之后就彻底不往后找 name/file_name/label 了。
    for k in ["title", "name", "file_name", "label"] {
        if let Some(s) = obj.get(k).and_then(|x| x.as_str()) {
            if !s.trim().is_empty() {
                return Some(s.to_string());
            }
        }
    }
    None
}

/// 窗口标题：也是任务栏/标题栏显示的名字。
/// NAS 返回的 playList item 经常没有 title/name（日志里 `title=` 是空的），
/// 而 `12/3` collectionInfo 带剧集/电影名；以前这里返回空串，
/// `WindowIdentity::restore()` 每 500ms 把标题写成空 → 标题栏一片空白。
/// 干净的作品名：优先 `collectionInfo.title`（"弥留之国的爱丽丝 第 3 季"），
/// 其次 playList item 的 title/name，最后才退回文件名。
fn base_title(st: &PlayState) -> String {
    let item_collection = st
        .current
        .as_ref()
        .and_then(|item| item.get("collection_id"))
        .and_then(|v| v.as_str());
    // 新片/新剧的 Start 可能先于 12/3 到达：collectionInfo 还是上一部时，
    // 用 collection_id 对不上就退回当前条目的标题，别把旧剧名挂到新片上。
    let collection = st.collection_info.as_ref().filter(|info| {
        match (
            item_collection,
            info.get("collection_id").and_then(|v| v.as_str()),
        ) {
            (Some(current), Some(info_id)) => current == info_id,
            _ => true,
        }
    });
    collection
        .and_then(|info| title_from(Some(info)))
        .or_else(|| {
            st.current.as_ref().and_then(|item| {
                // 先要短标题（title/name/label），别把整条文件名当标题；
                // 文件名的技术标记（2160p/H.265）会污染标题。
                ["title", "name", "label"].iter().find_map(|key| {
                    item.get(*key)
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                })
            })
        })
        .or_else(|| title_from(st.current.as_ref()))
        .unwrap_or_else(|| "极空间播放器".to_string())
}

/// 剧集标签：优先 app 的 `ep`（"第6集"），其次 `episode`，最后从文件名
/// 解析 `S03E06` / `Episode.6` / `第6集`。电影没有集数时返回 None。
fn episode_badge(item: &Value) -> Option<String> {
    if let Some(ep) = item
        .get("ep")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(ep.to_string());
    }
    if let Some(n) = item.get("episode").and_then(as_i64) {
        if n >= 0 {
            return Some(format!("第{n}集"));
        }
    }
    for key in ["file_name", "file_path", "label"] {
        if let Some(text) = item.get(key).and_then(|v| v.as_str()) {
            if let Some(ep) = episode_from_text(text) {
                return Some(ep);
            }
        }
    }
    None
}

fn episode_from_text(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 2 < bytes.len() {
        if (bytes[i] == b'S' || bytes[i] == b's') && bytes[i + 1].is_ascii_digit() {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j + 1 < bytes.len() && (bytes[j] == b'E' || bytes[j] == b'e') {
                let start = j + 1;
                let mut k = start;
                while k < bytes.len() && bytes[k].is_ascii_digit() {
                    k += 1;
                }
                if k > start {
                    let digits = text[start..k].trim_start_matches('0');
                    return Some(format!("第{}集", if digits.is_empty() { "0" } else { digits }));
                }
            }
        }
        i += 1;
    }
    let lower = text.to_ascii_lowercase();
    if let Some(pos) = lower.find("episode") {
        let rest = &text[pos + "episode".len()..];
        let digits: String = rest
            .chars()
            .skip_while(|c| !c.is_ascii_digit())
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if !digits.is_empty() {
            let n = digits.trim_start_matches('0');
            return Some(format!("第{}集", if n.is_empty() { "0" } else { n }));
        }
    }
    if let Some(pos) = text.find('第') {
        let rest = &text[pos + '第'.len_utf8()..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() && rest.contains('集') {
            return Some(format!("第{digits}集"));
        }
    }
    None
}

fn resolution_badge(media_info: &[(String, String)]) -> String {
    let Some((_, value)) = media_info.iter().find(|(label, _)| label == "分辨率") else {
        return String::new();
    };
    let Some(height) = value
        .split('×')
        .nth(1)
        .and_then(|h| h.trim().parse::<u32>().ok())
    else {
        return String::new();
    };
    match height {
        2160 => "2160P".to_string(),
        1440 => "1440P".to_string(),
        1080 => "1080P".to_string(),
        720 => "720P".to_string(),
        576 => "576P".to_string(),
        480 => "480P".to_string(),
        other => format!("{other}P"),
    }
}

fn codec_badge(media_info: &[(String, String)]) -> String {
    let raw = media_info
        .iter()
        .find(|(label, _)| label == "视频编码")
        .map(|(_, value)| value.as_str())
        .unwrap_or("");
    let lower = raw.to_ascii_lowercase();
    if lower.contains("265") || lower.contains("hevc") {
        "H265".to_string()
    } else if lower.contains("264") || lower.contains("avc") {
        "H264".to_string()
    } else if lower.contains("av1") {
        "AV1".to_string()
    } else if lower.contains("vp9") {
        "VP9".to_string()
    } else {
        String::new()
    }
}

fn base_has_codec(base: &str, codec: &str) -> bool {
    let lower = base.to_ascii_lowercase();
    match codec {
        "H265" => lower.contains("h265") || lower.contains("h.265") || lower.contains("hevc"),
        "H264" => lower.contains("h264") || lower.contains("h.264") || lower.contains("avc"),
        other => lower.contains(&other.to_ascii_lowercase()),
    }
}

/// 窗口标题：`作品名 · 第N集 · 2160P · H265`。
fn window_title(st: &PlayState, media_info: &[(String, String)]) -> String {
    let base = base_title(st);
    let mut badges: Vec<String> = Vec::new();
    if !st.episode_label.is_empty() && !base.contains(&st.episode_label) {
        badges.push(st.episode_label.clone());
    }
    let resolution = resolution_badge(media_info);
    if !resolution.is_empty()
        && !base.to_ascii_lowercase().contains(&resolution.to_ascii_lowercase())
    {
        badges.push(resolution);
    }
    let codec = codec_badge(media_info);
    if !codec.is_empty() && !base_has_codec(&base, &codec) {
        badges.push(codec);
    }
    if badges.is_empty() {
        base
    } else {
        format!("{base} · {}", badges.join(" · "))
    }
}

fn snapshot_of(engine: &mut Backend, st: &PlayState) -> Snapshot {
    let quality = st
        .format_list
        .get(st.format_index.unwrap_or(0))
        .and_then(|f| {
            ["label", "name", "quality", "resolution"]
                .iter()
                .find_map(|k| f.get(*k).and_then(|v| v.as_str()))
                .map(|s| s.to_string())
        })
        .or_else(|| {
            st.current.as_ref().and_then(|i| {
                i.get("quality").and_then(|v| v.as_str()).map(|s| s.to_string())
            })
        })
        .unwrap_or_default();
    let audio_rows = audio_menu_rows(&engine.audio_tracks(), st.audio_ordinal);
    let audio = audio_rows
        .iter()
        .position(|(_, selected)| *selected)
        .map(|i| format!("{}", i + 1))
        .unwrap_or_else(|| "1".to_string());
    let subtitle = if st.subtitle_target.is_off() { "关" } else { "开" }.to_string();
    let (has_prev, has_next) = match st.episode_index {
        Some(i) => (i > 0, i + 1 < st.episode_list.len()),
        None => (false, false),
    };
    let qualities: Vec<(String, bool)> = st
        .format_list
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let label = ["label", "name", "quality", "resolution"]
                .iter()
                .find_map(|k| f.get(*k).and_then(|v| v.as_str()))
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("码流 {}", i + 1));
            (label, st.format_index == Some(i))
        })
        .collect();
    // 音轨列表取引擎的真实轨道，并优先显示引擎当前生效的选中项。
    let audios = audio_rows;
    let media_info = engine.media_info();
    let title = window_title(st, &media_info);
    let engine_version = engine.version();
    let subtitle_rows = subtitle_menu(st, &engine.subtitle_tracks());
    let subtitles: Vec<(String, bool)> = subtitle_rows
        .iter()
        .map(|(_, label, selected)| (label.clone(), *selected))
        .collect();
    let subtitle_delete: Vec<Option<i64>> = subtitle_rows
        .iter()
        .map(|(target, _, _)| match target {
            SubtitleTarget::Nas(index) => Some(*index),
            _ => None,
        })
        .collect();
    let subtitle_search_items = online_search_items(st);
    let video_name = base_title(st);
    let sub_off = st
        .subtitle_setting
        .get("offset")
        .and_then(|v| as_f64(v))
        .unwrap_or(0.0);
    let sub_size = st
        .subtitle_setting
        .get("size")
        .and_then(|v| as_i64(v))
        .unwrap_or(100)
        .clamp(50, 200) as i32;
    let sub_pos = match st.subtitle_setting.get("position").and_then(|v| v.as_str()).unwrap_or("") {
        "top" => 0,
        "middle" => 1,
        _ => 2,
    };
    let sub_color = match st.subtitle_setting.get("colour").and_then(|v| v.as_str()).unwrap_or("") {
        "yellow" => 1,
        "cyan" => 2,
        "green" => 3,
        _ => 0,
    };
    let episodes: Vec<(String, bool)> = st
        .episode_list
        .iter()
        .enumerate()
        .map(|(i, ep)| {
            let name = ["label", "name", "title", "file_name"]
                .iter()
                .find_map(|k| ep.get(*k).and_then(|v| v.as_str()))
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("第 {} 集", i + 1));
            (name, st.episode_index == Some(i))
        })
        .collect();
    let episode_files: Vec<String> = st
        .episode_list
        .iter()
        .map(|ep| {
            ep.get("file_name")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .or_else(|| ep.get("file_path").and_then(|v| v.as_str()))
                .unwrap_or("")
                .to_string()
        })
        .collect();

    let (pos_ms, len_ms) = (engine.time_ms(), engine.length_ms());
    let skip = st.collection_info.as_ref().and_then(|i| i.get("skip"));
    let skip_previous = skip.and_then(|s| s.get("previous")).and_then(as_f64).unwrap_or(0.0);
    let skip_start = skip.and_then(|s| s.get("start")).and_then(as_f64).unwrap_or(0.0);
    let skip_end = skip.and_then(|s| s.get("end")).and_then(as_f64).unwrap_or(0.0);
    let skip_preview = skip.and_then(|s| s.get("preview")).and_then(|v| {
        v.as_bool().or_else(|| v.as_i64().map(|n| n != 0))
    }).unwrap_or(false);
    Snapshot {
        title,
        looping: st.looping,
        sleep_min: st.sleep_min,
        loading: loading_for(st),
        quality_notice: st.quality_notice.as_ref().map(|(notice, _)| notice.clone()),
        error: st.error.clone(),
        ended: st.finished && st.error.is_none(),
        // 由 UI 层在 pump 时按真实全屏状态覆盖
        fullscreen: false,
        skip: skip_hint(st, pos_ms, len_ms),
        qualities,
        audios,
        subtitles,
        subtitle_delete,
        episodes,
        episode_files,
        media_info,
        engine_version,
        subtitle_search_items,
        subtitle_search_status: st.online_sub_status.clone(),
        subtitle_offset: sub_off,
        subtitle_size: sub_size,
        subtitle_position: sub_pos,
        subtitle_color: sub_color,
        video_name,
        playing: if st.scrubbing { st.scrub_resume } else { engine.is_playing() },
        paused: !st.scrubbing && engine.state() == vlc::STATE_PAUSED,
        pos_ms,
        len_ms,
        rate: engine.rate(),
        volume: engine.volume(),
        muted: engine.volume() <= 0,
        volume_percent: st.volume_notice.and_then(|(value, at)| {
            (at.elapsed() < Duration::from_millis(900)).then_some(value)
        }),
        quality,
        audio,
        subtitle,
        has_prev,
        has_next,
        set_audio_ch: st.settings.audio_ch,
        set_hdr: st.settings.hdr,
        set_decode: st.settings.decode,
        set_demux: st.settings.demux,
        set_adjust: st.settings.adjust,
        set_seek_step: st.settings.seek_step,
        set_seek_exact: st.settings.seek_exact,
        set_volume_step: st.settings.volume_step,
        set_zoom_step: st.settings.zoom_step,
        shortcuts_enabled: st.settings.shortcuts_enabled,
        spherical_enabled: st.settings.spherical_enabled,
        spherical_supported: engine.is_mpv(),
        spherical_view: st.settings.spherical_view,
        set_loop_mode: st.settings.loop_mode,
        set_auto_next: st.settings.auto_next,
        engine_v4: engine.is_v4(),
        skip_previous,
        skip_start,
        skip_end,
        skip_preview,
    }
}

fn progress_payload(st: &PlayState, engine: &mut Backend) -> Value {
    let sec = (engine.time_ms() / 1000).max(0);
    let dur = (engine.length_ms() / 1000).max(0);
    json!({
        "f_type": 4,
        "s_type": 3,
        "sec": sec,
        "chapter": st.chapter,
        "audio_index": st.audio_ordinal.map(|v| v as i64).unwrap_or(-1),
        "subtitle_index": st.subtitle_target.protocol_index(),
        "subtitle_hash": st.subtitle_hash,
        "subtitle_setting": st.subtitle_setting,
        "video_duration": dur,
    })
}

fn apply_tracks(engine: &mut Backend, st: &mut PlayState) {
    let mut ok = true;
    if let Some(ord) = st.audio_ordinal {
        let tracks: Vec<_> = engine.audio_tracks().into_iter().filter(|t| t.id >= 0).collect();
        if tracks.is_empty() {
            log("音轨列表尚未就绪，等待重试");
            ok = false;
        } else if ord >= tracks.len() {
            st.audio_ordinal = selected_audio_ordinal(&tracks);
            log(format!("音轨索引 {ord} 已失效(共{})，保持引擎当前音轨 {:?}", tracks.len(), st.audio_ordinal));
        } else {
            match engine.set_audio_ordinal(Some(ord)) {
                Ok(()) => log(format!("已切换到音轨 #{ord}")),
                Err(e) => {
                    log(format!("音轨切换暂不可用: {e}"));
                    ok = false;
                }
            }
        }
    }
    match st.subtitle_target {
        SubtitleTarget::Off => match engine.set_subtitle_ordinal(None) {
            Ok(()) => log("字幕 → 关闭"),
            Err(e) => {
                log(format!("关闭字幕失败: {e}"));
                ok = false;
            }
        },
        SubtitleTarget::Embedded { ordinal, .. } => match engine.set_subtitle_ordinal(Some(ordinal)) {
            Ok(()) => log(format!("已切换到内嵌字幕 #{ordinal}")),
            Err(e) => {
                log(format!("内嵌字幕切换暂不可用: {e}"));
                ok = false;
            }
        },
        SubtitleTarget::Nas(index) => {
            ok = load_nas_subtitle(engine, st, index);
        }
    }
    if ok {
        st.tracks_applied = true;
        st.tracks_retry_at = None;
    } else {
        st.tracks_retry_at = Some(Instant::now() + Duration::from_millis(250));
        if Instant::now() > st.tracks_deadline {
            log("轨道选择超时，保持播放器默认轨道");
            st.tracks_applied = true;
            st.tracks_retry_at = None;
        }
    }
}

fn play_from_item(engine: &mut Backend, st: &mut PlayState, item: &Value, new_session: bool) {
    let uri = item.get("uri").and_then(|v| v.as_str()).unwrap_or("");
    if uri.is_empty() {
        log(format!("消息里没有 uri，忽略: {item}"));
        return;
    }
    if new_session {
        // 换集/换片时上一次码流切换的迟到回包不能再算数。
        st.quality_request = None;
    }
    start_item(engine, st, item, uri, new_session);
}

fn current_sub_index(st: &PlayState) -> i64 {
    st.subtitle_target.protocol_index()
}

fn apply_subtitle_target(engine: &mut Backend, st: &mut PlayState, target: SubtitleTarget) -> bool {
    st.subtitle_target = target;
    match target {
        SubtitleTarget::Off => match engine.set_subtitle_ordinal(None) {
            Ok(()) => {
                log("字幕 → 关闭");
                true
            }
            Err(e) => {
                log(format!("关闭字幕失败: {e}"));
                false
            }
        },
        SubtitleTarget::Embedded { ordinal, .. } => match engine.set_subtitle_ordinal(Some(ordinal)) {
            Ok(()) => {
                log(format!("字幕 → 内嵌轨道 #{ordinal}"));
                true
            }
            Err(e) => {
                log(format!("切换内嵌字幕失败: {e}"));
                false
            }
        },
        SubtitleTarget::Nas(index) => load_nas_subtitle(engine, st, index),
    }
}

/// 把 `subtitle_setting` 压到当前引擎。VLC 4 / mpv 支持字号，VLC 3 只有延迟；
/// 位置和颜色随 4/3 进度上报回主进程保存，VLC 侧没有运行时接口。
fn apply_subtitle_setting(engine: &mut Backend, st: &mut PlayState) {
    let offset = st
        .subtitle_setting
        .get("offset")
        .and_then(|v| as_f64(v))
        .unwrap_or(0.0);
    let size = st
        .subtitle_setting
        .get("size")
        .and_then(|v| as_i64(v))
        .unwrap_or(100)
        .clamp(50, 200) as f32;
    if let Err(e) = engine.set_subtitle_delay((offset * 1_000_000.0).round() as i64) {
        log(format!("字幕延迟写入引擎失败: {e}"));
    }
    if let Err(e) = engine.set_subtitle_scale(size / 100.0) {
        log(format!("字幕字号写入引擎失败: {e}"));
    }
    let pos = match st.subtitle_setting.get("position").and_then(|v| v.as_str()).unwrap_or("") {
        "top" => 0usize,
        "middle" => 1,
        _ => 2,
    };
    let color = match st.subtitle_setting.get("colour").and_then(|v| v.as_str()).unwrap_or("") {
        "yellow" => 1usize,
        "cyan" => 2,
        "green" => 3,
        _ => 0,
    };
    if let Err(e) = engine.set_subtitle_position(pos) {
        log(format!("字幕位置写入引擎失败: {e}"));
    }
    if let Err(e) = engine.set_subtitle_color(color) {
        log(format!("字幕颜色写入引擎失败: {e}"));
    }
}

/// 字幕「调整」面板改动：先写回 JSON（随 4/3 上报），再压到引擎。
fn update_subtitle_setting(
    engine: &mut Backend,
    st: &mut PlayState,
    key: &str,
    value: Value,
    what: &str,
) {
    st.subtitle_setting[key] = value.clone();
    apply_subtitle_setting(engine, st);
    log(format!("字幕调整 {what} → {value}"));
}

/// 默认走本地关键帧 seek；只有引擎明确报告媒体不可 seek 时才返回 false，
/// 让调用方请求主进程重新出地址。
fn local_seek(engine: &mut Backend, st: &mut PlayState, target: f64) -> bool {
    if st.current.is_none() {
        return true;
    }
    let len_ms = engine.length_ms();
    let target = if len_ms > 0 {
        target.min(len_ms as f64 / 1000.0)
    } else {
        target
    };
    let before = engine.time_ms();
    let status = engine.seek_state();
    if status.seekable == Some(false) {
        st.seek_watch = None;
        st.seek_loading = false;
        return false;
    }
    let exact = st.settings.seek_exact;
    let ms = (target * 1000.0) as i64;
    if exact {
        engine.seek_ms(ms);
    } else {
        engine.seek_keyframe_ms(ms);
    }
    st.seek_watch = Some(SeekWatch {
        target,
        at: Instant::now(),
        before_ms: before,
        seek_seq: status.seek_seq,
        restart_seq: status.restart_seq,
    });
    st.seek_loading = true;
    log(format!(
        "seek → {target:.1}s（{}，跳前 {:.1}s）",
        if exact { "本地精确" } else { "本地关键帧" },
        before as f64 / 1000.0
    ));
    true
}

fn request_server_seek(st: &mut PlayState, sock: &mut Socket, target: f64) {
    if st.current.is_none() {
        return;
    }
    st.seek_watch = None;
    st.seek_loading = false;
    st.loading = true;
    let sub = current_sub_index(st);
    st.pending = Some(Pending { kind: PendingKind::Seek { target }, sent_at: Instant::now() });
    log(format!("发送 11/1 请求重新出地址: seek={target:.1}s subtitle_index={sub}"));
    sock.send(json!({
        "f_type": 11,
        "s_type": 1,
        "seek": target,
        "subtitle_index": sub,
    }));
}

/// 原版切音轨发 `6/1`，主进程重新出地址后回 `6/3`。
fn request_server_audio(st: &mut PlayState, sock: &mut Socket, index: usize, seek_sec: f64) {
    if st.current.is_none() {
        return;
    }
    let sub = current_sub_index(st);
    st.audio_ordinal = Some(index);
    save_track_preference(st);
    st.pending = Some(Pending { kind: PendingKind::Audio { index }, sent_at: Instant::now() });
    log(format!(
        "发送 6/1 请求切换音轨: index={index} seek={seek_sec:.1}s subtitle={sub}"
    ));
    sock.send(json!({
        "f_type": 6,
        "s_type": 1,
        "result": index,
        "seek": seek_sec,
        "subtitle": sub,
    }));
}

/// 只切字幕时原版发 `11/2`：主进程只回索引，不重新出地址。
fn request_subtitle_only(st: &mut PlayState, sock: &mut Socket, target: SubtitleTarget) {
    if st.current.is_none() {
        return;
    }
    let value = target.protocol_index();
    st.subtitle_target = target;
    save_track_preference(st);
    st.pending = Some(Pending { kind: PendingKind::Subtitle { target }, sent_at: Instant::now() });
    log(format!("发送 11/2 请求切换字幕: subtitle_index={value}"));
    sock.send(json!({
        "f_type": 11,
        "s_type": 2,
        "subtitle_index": value,
    }));
}

/// 主进程没回、或回错误码时回退到本地操作（仅作为兜底，会写日志）。
fn apply_pending_fallback(engine: &mut Backend, st: &mut PlayState) {
    let pending = match st.pending.take() {
        Some(p) => p,
        None => return,
    };
    match pending.kind {
        PendingKind::Seek { target } => {
            engine.seek_ms((target * 1000.0) as i64);
            log(format!("等待 11/3 超时，回退本地 seek → {target:.1}s"));
        }
        PendingKind::Audio { index } => {
            if let Err(e) = engine.set_audio_ordinal(Some(index)) {
                log(format!("等待 6/3 超时，本地切音轨失败: {e}"));
            } else {
                st.audio_ordinal = Some(index);
                log(format!("等待 6/3 超时，回退本地切音轨 → #{index}"));
            }
        }
        PendingKind::Subtitle { target } => {
            apply_subtitle_target(engine, st, target);
            log("等待 11/3 超时，回退本地切字幕");
        }
        PendingKind::Quality { index } => {
            // 转码可能比 8s 慢；提示保留，迟到的 7/3 会由 quality_request 补成功。
            log(format!("等待 7/3 超过 30s，码流 {index} 仍在转码（保留切换提示）"));
        }
    }
}

/// `subtitle_list[].url` 是相对路径（实测形如 `/splay/<token>/2.srt`），
/// 需要拼主进程下发的 `apiHost`；绝对 http(s) 地址原样使用。
fn absolute_media_url(st: &PlayState, url: &str) -> Option<String> {
    if url.starts_with("http://") || url.starts_with("https://") {
        return Some(url.to_string());
    }
    if st.api_host.is_empty() || url.is_empty() {
        return None;
    }
    Some(format!("{}{}", st.api_host.trim_end_matches('/'), url))
}

/// 按 NAS 字幕索引（`subtitle_list[].index`）加载外挂字幕。
///
/// 证据：官方真实 playList 的 `subtitle_list[]` 带 `index/url/support_switch/
/// external/data_source`，url 是 `/splay/<token>/<n>.srt`。索引找不到、或没有
/// url 时明确记为“待取证”，不猜测切换。
fn load_nas_subtitle(engine: &mut Backend, st: &mut PlayState, index: i64) -> bool {
    if index < 0 {
        return apply_subtitle_target(engine, st, SubtitleTarget::Off);
    }
    let Some(entry) = subtitle_entry(st, index).cloned() else {
        st.subtitle_target = SubtitleTarget::Nas(index);
        log(format!("字幕索引 {index} 不在 subtitle_list 中（待取证），暂不切换"));
        return false;
    };
    if !subtitle_is_external(&entry) {
        return apply_subtitle_target(engine, st, SubtitleTarget::Embedded {
            ordinal: embedded_ordinal(st, index),
            nas_index: Some(index),
        });
    }
    st.subtitle_target = SubtitleTarget::Nas(index);
    let url = entry.get("url").and_then(|v| v.as_str()).unwrap_or("");
    let Some(full) = absolute_media_url(st, url) else {
        log(format!("外挂字幕 {index} 没有可用 url（apiHost 为空或 url 缺失），等待 apiHost"));
        return false;
    };
    match engine.add_subtitle(&full) {
        Ok(()) => {
            log(format!(
                "已加载外挂字幕 index={index} url={full} (external={} support_switch={} data_source={})",
                entry.get("external").map(|v| v.to_string()).unwrap_or_else(|| "?".into()),
                entry.get("support_switch").map(|v| v.to_string()).unwrap_or_else(|| "?".into()),
                field(&entry, "data_source").map(|v| v.to_string()).unwrap_or_else(|| "?".into()),
            ));
            true
        }
        Err(e) => {
            log(format!("加载外挂字幕 index={index} 失败: {e}"));
            false
        }
    }
}

fn episode_file_path(item: &Value) -> &str {
    item.get("file_path")
        .and_then(|v| v.as_str())
        .or_else(|| item.get("path").and_then(|v| v.as_str()))
        .unwrap_or("")
}

/// 剧集列表（12/1）里的上一集/下一集：按官方 `3/1` 语义请主进程重新出地址。
fn request_episode_switch(st: &mut PlayState, sock: &mut Socket, delta: i32) {
    if st.episode_list.is_empty() {
        log("没有剧集列表（12/1 尚未收到），无法切集");
        return;
    }
    let current_path = st
        .current
        .as_ref()
        .map(episode_file_path)
        .unwrap_or("")
        .to_string();
    let current = st
        .episode_index
        .or_else(|| st.episode_list.iter().position(|item| episode_file_path(item) == current_path));
    let len = st.episode_list.len();
    let target = match current {
        Some(i) => {
            let next = i as i32 + delta;
            if next < 0 || next >= len as i32 {
                log(if delta > 0 { "已经是最后一集" } else { "已经是第一集" });
                return;
            }
            next as usize
        }
        None => {
            if delta > 0 { 0 } else { len - 1 }
        }
    };
    request_episode_at(st, sock, target);
}

/// 按绝对索引切集（连播/随机循环用）。越界就什么都不做。
/// 随机循环挑一集：只要不是当前这集就行。不引入 rand 依赖，
/// 用「时间 + 已播集数」搅一个值，够随机也够确定（测试里能复现分布）。
fn random_other_episode(len: usize, current: usize, salt: u32) -> usize {
    if len <= 1 {
        return 0;
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let mut x = nanos ^ (salt.wrapping_mul(2654435761)) ^ (current as u32).wrapping_mul(40503);
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    let pick = (x as usize) % (len - 1);
    // 跳过当前这集
    if pick >= current {
        pick + 1
    } else {
        pick
    }
}

fn request_episode_at(st: &mut PlayState, sock: &mut Socket, target: usize) {
    let len = st.episode_list.len();
    if target >= len {
        log(format!("剧集索引 {target} 越界（共 {len} 集）"));
        return;
    }
    let item = st.episode_list[target].clone();
    let file_path = episode_file_path(&item).to_string();
    let encrypted = item.get("encrypted_path").and_then(|v| v.as_str()).unwrap_or("");
    let info = if file_path.is_empty() { encrypted } else { &file_path };
    if info.is_empty() {
        log(format!("剧集 {target} 没有 file_path/encrypted_path，无法切换"));
        return;
    }
    let mut msg = json!({"f_type": 3, "s_type": 1, "info": info});
    if !encrypted.is_empty() {
        msg["encrypted_path"] = json!(encrypted);
    }
    st.episode_index = Some(target);
    log(format!(
        "发送 3/1 切换剧集: index={target}/{len} info={info} label={}",
        item.get("label").and_then(|v| v.as_str()).unwrap_or("")
    ));
    sock.send(msg);
}

fn handle_message(v: &Value, engine: &mut Backend, st: &mut PlayState) -> bool {
    let f = field(v, "f_type");
    let s = field(v, "s_type");
    match (f, s) {
        (Some(100), _) => {
            st.api_host = v.get("apiHost").and_then(|x| x.as_str()).unwrap_or("").to_string();
            log(format!("收到 cookie/apiHost: {} (cookie keys={})", st.api_host,
                v.get("cookie").map(|c| c.as_object().map(|o| o.len()).unwrap_or(0)).unwrap_or(0)));
            if st.current.is_some() && !st.tracks_applied && matches!(st.subtitle_target, SubtitleTarget::Nas(_)) {
                st.tracks_retry_at = Some(Instant::now());
            }
            false
        }
        (Some(5), Some(5)) | (Some(5), Some(1)) => {
            let list = v.get("playList").and_then(|x| x.as_array());
            log(format!("收到播放列表: {} 项", list.map(|a| a.len()).unwrap_or(0)));
            if let Some(items) = list {
                st.play_list = items.clone();
            }
            let item = list.and_then(|items| {
                items
                    .iter()
                    .find(|i| field(i, "active") == Some(1))
                    .or_else(|| items.first())
                    .cloned()
            });
            match item {
                Some(mut item) => {
                    let has_seek = item.get("seek").and_then(as_f64).unwrap_or(0.0) > 0.5;
                    if !has_seek {
                        let skip_start = v
                            .get("skip")
                            .and_then(|x| x.get("start"))
                            .and_then(as_f64)
                            .unwrap_or(0.0);
                        if skip_start > 0.5 {
                            log(format!("按片头跳过设置从 {skip_start:.0}s 开始"));
                            item["seek"] = json!(skip_start);
                        }
                    }
                    play_from_item(engine, st, &item, true);
                }
                None => log("播放列表为空"),
            }
            false
        }
        (Some(5), Some(3)) => {
            let list = v
                .get("playList")
                .and_then(|x| x.as_array())
                .cloned()
                .unwrap_or_default();
            log(format!("收到刷新后的播放列表 5/3: {} 项", list.len()));
            if !list.is_empty() {
                st.play_list = list;
            }
            false
        }
        (Some(7), Some(5)) => {
            let list = v
                .get("format_list")
                .and_then(|x| x.as_array())
                .cloned()
                .unwrap_or_default();
            log(format!("收到码流列表 7/5: {} 项", list.len()));
            if !list.is_empty() {
                st.format_list = list;
            }
            false
        }
        (Some(9), Some(kind)) => {
            let user_download = if kind == 3 {
                std::mem::take(&mut st.subtitle_download_pending)
            } else {
                false
            };
            let code = field(v, "code").unwrap_or(200);
            let message = v.get("message").and_then(|x| x.as_str()).unwrap_or("");
            if code != 200 {
                log(format!("9/{kind} 失败: code={code} message={message}"));
                st.online_sub_status = if message.is_empty() {
                    format!("搜索失败（{code}）")
                } else {
                    message.to_string()
                };
                return false;
            }
            let info = v
                .get("info_list")
                .and_then(|x| x.as_array())
                .cloned()
                .unwrap_or_default();
            let has_info = !info.is_empty();
            if has_info && matches!(kind, 1 | 2 | 5 | 6) {
                let stage = if matches!(kind, 1 | 5) { 1 } else { 2 };
                st.online_subs = info.clone();
                st.online_sub_stage = stage;
                st.online_sub_status = format!("共 {} 项", info.len());
                log(format!("收到在线字幕结果 9/{kind}: {} 项", info.len()));
            }
            let subtitles = v
                .get("subtitle_list")
                .and_then(|x| x.as_array())
                .cloned()
                .unwrap_or_default();
            let has_subtitles = !subtitles.is_empty();
            if has_subtitles {
                log(format!("9/{kind} 返回字幕列表: {} 项", subtitles.len()));
                st.subtitle_list = subtitles;
                st.online_sub_stage = 0;
                st.online_sub_status = "下载完成，已加入字幕列表".into();
            }
            if let Some(index) = field(v, "subtitle_index") {
                if user_download {
                    load_nas_subtitle(engine, st, index);
                    save_track_preference(st);
                } else if let Some(target) = preferred_subtitle_target(st) {
                    apply_subtitle_target(engine, st, target);
                    log(format!("收到自动字幕索引 {index}，保留用户选择 {}", target.protocol_index()));
                } else {
                    load_nas_subtitle(engine, st, index);
                }
            } else if kind == 4 {
                let path = v
                    .get("path")
                    .and_then(|x| x.as_str())
                    .or_else(|| v.get("url").and_then(|x| x.as_str()))
                    .unwrap_or("");
                let removed_index = st.subtitle_list.iter().find_map(|entry| {
                    let same = entry
                        .get("path")
                        .and_then(|x| x.as_str())
                        .filter(|s| !s.is_empty())
                        .or_else(|| entry.get("url").and_then(|x| x.as_str()))
                        == Some(path);
                    if same { field(entry, "index") } else { None }
                });
                st.subtitle_list.retain(|entry| {
                    entry
                        .get("path")
                        .and_then(|x| x.as_str())
                        .filter(|s| !s.is_empty())
                        .or_else(|| entry.get("url").and_then(|x| x.as_str()))
                        != Some(path)
                });
                if let Some(index) = removed_index {
                    if st.subtitle_target == SubtitleTarget::Nas(index) {
                        apply_subtitle_target(engine, st, SubtitleTarget::Off);
                        save_track_preference(st);
                    }
                }
                st.subtitle_refresh_at = Some(Instant::now() + Duration::from_millis(250));
                log(format!("9/4 删除字幕结果: code={code} message={message}，已移出本地列表"));
            } else if !has_info && !has_subtitles {
                log(format!("9/{kind} 回包没有 info_list/subtitle_list"));
                st.online_sub_status = "没有找到匹配的字幕".into();
            }
            false
        }
        (Some(12), Some(0)) => {
            log(format!(
                "收到 12/0 片头片尾设置回包: code={:?} message={}（发送入口需要设置 UI）",
                field(v, "code"),
                v.get("message").and_then(|x| x.as_str()).unwrap_or("")
            ));
            false
        }
        (Some(12), Some(1)) => {
            let list = v
                .get("videoList")
                .and_then(|x| x.as_array())
                .cloned()
                .unwrap_or_default();
            log(format!("收到剧集列表 12/1: {} 项", list.len()));
            st.episode_list = list;
            let current_path = st.current.as_ref().map(episode_file_path).unwrap_or("");
            st.episode_index = st
                .episode_list
                .iter()
                .position(|item| episode_file_path(item) == current_path);
            false
        }
        (Some(12), Some(2)) => {
            let list = v
                .get("subtitleList")
                .and_then(|x| x.as_array())
                .cloned()
                .unwrap_or_default();
            log(format!("收到字幕列表 12/2: {} 项", list.len()));
            if !list.is_empty() {
                st.subtitle_list = list;
            }
            if let Some(index) = field(v, "subtitle_index") {
                if let Some(target) = preferred_subtitle_target(st) {
                    apply_subtitle_target(engine, st, target);
                    log(format!("收到自动字幕索引 {index}，保留用户选择 {}", target.protocol_index()));
                } else {
                    load_nas_subtitle(engine, st, index);
                }
            } else {
                log("12/2 没有 subtitle_index，仅更新字幕列表");
            }
            false
        }
        (Some(12), Some(4)) => {
            if let Some(info) = st.collection_info.as_mut() {
                info["skip"] = json!({
                    "previous": v.get("previous").and_then(as_f64).unwrap_or(0.0),
                    "start": v.get("start").and_then(as_f64).unwrap_or(0.0),
                    "end": v.get("end").and_then(as_f64).unwrap_or(0.0),
                    "preview": v.get("preview").and_then(|x| x.as_i64()).unwrap_or(0),
                });
            }
            log("收到 12/4 片头片尾热更新");
            false
        }
        (Some(12), Some(3)) => {
            let info = v.get("collectionInfo").cloned().unwrap_or(Value::Null);
            log(format!(
                "收到合集信息 12/3: collection_id={} title={} skip={} history={}",
                info.get("collection_id").and_then(|x| x.as_str()).unwrap_or(""),
                info.get("title").and_then(|x| x.as_str()).unwrap_or(""),
                info.get("skip").map(|x| x.to_string()).unwrap_or_else(|| "-".into()),
                info.get("history").map(|x| x.to_string()).unwrap_or_else(|| "-".into()),
            ));
            st.collection_info = Some(info);
            false
        }
        (Some(10), Some(kind)) => {
            let code = field(v, "code").unwrap_or(200);
            let list = v
                .get("subtitleList")
                .or_else(|| v.get("subtitle_list"))
                .and_then(|x| x.as_array())
                .cloned()
                .unwrap_or_default();
            if !list.is_empty() {
                log(format!("10/{kind} 返回字幕列表: {} 项", list.len()));
                st.subtitle_list = list;
            }
            if code != 200 {
                log(format!(
                    "10/{kind} 失败: code={code} message={}",
                    v.get("message").and_then(|x| x.as_str()).unwrap_or("")
                ));
                return false;
            }
            if let Some(index) = field(v, "subtitle_index") {
                load_nas_subtitle(engine, st, index);
            } else if kind == 3 {
                log("10/3 已下载字幕到主进程 userData/Subtitles；本地文件加载入口待取证，未接");
            } else {
                log(format!("10/{kind} 回复没有 subtitle_index"));
            }
            false
        }
        (Some(0), _) => {
            log("收到关闭指令 f_type=0");
            true
        }
        (Some(3), Some(2)) | (Some(11), Some(3)) | (Some(7), Some(3)) | (Some(6), Some(3)) => {
            if field(v, "code").unwrap_or(200) != 200 {
                log(format!(
                    "主进程返回错误: code={:?} message={}",
                    field(v, "code"),
                    v.get("message").and_then(|x| x.as_str()).unwrap_or("")
                ));
                apply_pending_fallback(engine, st);
                return false;
            }

            let has_uri = v
                .get("uri")
                .and_then(|x| x.as_str())
                .map(|uri| !uri.is_empty())
                .unwrap_or(false);

            if !has_uri {
                // `11/2` 的回复：只有字幕索引，没有新地址。
                //
                // 这里有两个索引空间：NAS 的 `subtitle_list[].index`（5/6/7…，
                // 需要按 url 用 add_slave 加载）和内嵌字幕的 VLC 轨道序号。
                // 以前一律当轨道序号处理，于是 NAS 字幕的 index=18 一去就"越界"，
                // 表现是「选了外挂字幕没反应」。现在先按 NAS 条目匹配。
                if let Some(idx) = field(v, "subtitle_index") {
                    let pending_target = match st.pending.as_ref().map(|p| &p.kind) {
                        Some(PendingKind::Subtitle { target }) => Some(*target),
                        _ => None,
                    };
                    let target = pending_target.unwrap_or_else(|| subtitle_target_for_index(st, idx));
                    apply_subtitle_target(engine, st, target);
                    log(format!("收到 11/3 字幕结果: subtitle_index={idx}（{}）",
                        if matches!(target, SubtitleTarget::Nas(_)) { "NAS 外挂" } else { "内嵌/关闭" }));
                } else if matches!((f, s), (Some(6), Some(3))) {
                    log("收到 6/3（无新地址；对应 6/2 列表请求，官方回包本身不带列表）");
                } else {
                    log(format!("收到没有 uri 的 {} / {} 回复，忽略", f.unwrap_or(-1), s.unwrap_or(-1)));
                }
                if matches!(st.pending.as_ref().map(|p| &p.kind), Some(PendingKind::Subtitle { .. })) {
                    st.pending = None;
                }
                if matches!(st.pending.as_ref().map(|p| &p.kind), Some(PendingKind::Quality { .. })) {
                    // 不带地址的 7/3 可能只是确认；转码地址稍后才来，别把提示清掉。
                    st.pending = None;
                    log("收到 7/3 但未带播放地址，继续等转码地址");
                }
                return false;
            }

            let had_quality_pending =
                matches!(st.pending.as_ref().map(|p| &p.kind), Some(PendingKind::Quality { .. }));
            let prev_audio = st.audio_ordinal;
            let prev_sub = st.subtitle_target;
            let mut item = v.clone();
            if let Some(obj) = item.as_object_mut() {
                obj.remove("instanceId");
                obj.remove("server");
                obj.remove("code");
            }
            // 3/2 是换集（新的播放会话）；11/3、6/3、7/3 只是重新出地址。
            let new_session = matches!((f, s), (Some(3), Some(2)));
            play_from_item(engine, st, &item, new_session);
            if item.get("audio_index").is_none() {
                st.audio_ordinal = prev_audio;
            }
            if item.get("subtitle_index").is_none() {
                st.subtitle_target = prev_sub;
            }

            if let Some(pending) = st.pending.take() {
                match pending.kind {
                    PendingKind::Seek { target } => {
                        log(format!("收到 11/3 重新出地址，续播到 {target:.1}s"));
                    }
                    PendingKind::Audio { index } => {
                        if item.get("audio_index").is_none() {
                            st.audio_ordinal = Some(index);
                        }
                        log(format!("收到 6/3 音轨切换结果: #{index}"));
                    }
                    PendingKind::Subtitle { target } => {
                        st.subtitle_target = target;
                        log(format!("收到 11/3 字幕结果: subtitle_index={}", target.protocol_index()));
                    }
                    PendingKind::Quality { index } => {
                        finish_quality_switch(st, index);
                        log(format!("收到 7/3 码流切换结果: index={index}"));
                    }
                }
            } else {
                log(format!("收到新播放地址 (f_type={} / s_type={})", f.unwrap_or(-1), s.unwrap_or(-1)));
            }
            // pending 已因 8s/30s 超时被清掉，但转码地址迟到：仍按最后一次
            // 码流请求补成功提示和选中态（用户看到的就是「切成功了没提示」）。
            if !had_quality_pending && matches!((f, s), (Some(7), Some(3))) {
                if let Some((index, at)) = st.quality_request {
                    if at.elapsed() <= Duration::from_secs(120) {
                        finish_quality_switch(st, index);
                        log(format!("收到迟到的 7/3 地址，补记码流 {index} 切换成功"));
                    } else {
                        st.quality_request = None;
                    }
                }
            }
            false
        }
        (Some(8), _) => {
            let reason = v.get("reason").and_then(|x| x.as_str()).unwrap_or("").to_string();
            log(format!(
                "播放错误消息: info_type={:?} show_info={} reason={}",
                field(v, "info_type"),
                v.get("show_info").and_then(|x| x.as_str()).unwrap_or(""),
                reason
            ));
            st.loading = false;
            st.quality_notice = None;
            st.quality_request = None;
            st.error = Some(if reason.is_empty() { "播放出错".to_string() } else { reason });
            false
        }
        _ => {
            log(format!("暂未实现的指令，忽略: f_type={f:?} s_type={s:?}"));
            false
        }
    }
}

fn handle_command(cmd: Command, engine: &mut Backend, st: &mut PlayState, sock: &mut Socket) {
    match cmd {
        Command::TogglePause => {
            let playing = engine.is_playing();
            engine.set_pause(playing);
            log(format!("暂停状态切换: {}", if playing { "暂停" } else { "继续" }));
            if st.current.is_some() {
                sock.send(progress_payload(st, engine));
            }
        }
        Command::SeekBy(delta) => {
            let target = (engine.time_ms() as f64 / 1000.0 + delta).max(0.0);
            if !local_seek(engine, st, target) {
                request_server_seek(st, sock, target);
            }
        }
        Command::VolumeBy(delta) => {
            let volume = engine.volume();
            let new = engine.set_volume(volume + delta);
            st.volume_notice = Some((new, Instant::now()));
            log(format!("音量 {volume} → {new}"));
        }
        Command::MuteToggle => {
            let volume = engine.volume();
            if volume > 0 {
                engine.set_volume(0);
                st.volume_notice = Some((0, Instant::now()));
                log(format!("静音（原音量 {volume}）"));
            } else {
                engine.set_volume(100);
                st.volume_notice = Some((100, Instant::now()));
                log("取消静音，音量 100");
            }
        }
        Command::AudioNext => {
            let tracks: Vec<_> = engine.audio_tracks().into_iter().filter(|t| t.id >= 0).collect();
            log(format!(
                "可用音轨: {:?}",
                tracks.iter().map(|t| format!("{}:{}", t.id, t.name)).collect::<Vec<_>>()
            ));
            if tracks.is_empty() {
                log("当前没有可切换的音轨");
                return;
            }
            let next = match st.audio_ordinal {
                Some(i) => (i + 1) % tracks.len(),
                None => 0,
            };
            let seek_sec = engine.time_ms() as f64 / 1000.0;
            request_server_audio(st, sock, next, seek_sec);
        }
        Command::SubtitleNext => {
            let rows = subtitle_menu(st, &engine.subtitle_tracks());
            if rows.len() <= 1 {
                log("字幕轨尚未就绪，本轮忽略切换");
                return;
            }
            let next_index = rows.iter().position(|row| row.0 == st.subtitle_target)
                .map(|i| if i + 1 < rows.len() { i + 1 } else { 0 })
                .unwrap_or(1);
            let next = &rows[next_index];
            log(format!(
                "可用字幕轨: {:?}",
                rows.iter().skip(1).map(|row| row.1.as_str()).collect::<Vec<_>>()
            ));
            request_subtitle_only(st, sock, next.0);
        }
        Command::NextEpisode => request_episode_switch(st, sock, 1),
        Command::PrevEpisode => request_episode_switch(st, sock, -1),
        Command::LoadLocalSubtitle => {
            if st.current.is_none() {
                log("还没有开始播放，忽略本地字幕请求");
                return;
            }
            log("发送 10/1 请求主进程打开本地字幕选择");
            sock.send(json!({"f_type": 10, "s_type": 1}));
        }
        Command::QualityNext => {
            if st.current.is_none() {
                log("还没有开始播放，忽略码流切换");
                return;
            }
            let len = st.format_list.len();
            if len <= 1 {
                log("没有可切换的码流（7/4 发送入口缺失，需要清晰度菜单）");
                return;
            }
            let current = st.format_index.unwrap_or(0).min(len - 1);
            let next = (current + 1) % len;
            set_quality_notice(st, false, "");
            let seek = engine.time_ms() as f64 / 1000.0;
            let audio = st.audio_ordinal.map(|v| v as i64).unwrap_or(-1);
            let subtitle = current_sub_index(st);
            st.pending = Some(Pending { kind: PendingKind::Quality { index: next }, sent_at: Instant::now() });
            log(format!(
                "发送 7/1 请求切换码流: result={next}/{len} seek={seek:.1}s audiotrack={audio} subtitle={subtitle}"
            ));
            sock.send(json!({
                "f_type": 7,
                "s_type": 1,
                "result": next,
                "seek": seek,
                "audiotrack": audio,
                "subtitle": subtitle,
            }));
        }
        Command::RateBy(delta) => {
            let cur = engine.rate();
            let rate = engine.set_rate(cur + delta);
            log(format!("倍速 → {rate:.2}x"));
        }
        Command::ScrubStart => {
            st.scrubbing = true;
            if engine.is_playing() {
                st.scrub_resume = true;
                engine.set_pause(true);
                log("进度条拖动：暂停视频渲染");
            }
        }
        Command::ScrubEnd(sec) => {
            let target = sec.max(0.0);
            if !local_seek(engine, st, target) {
                request_server_seek(st, sock, target);
            }
            if st.scrub_resume {
                engine.set_pause(false);
                log("进度条松手：恢复播放");
            }
            st.scrubbing = false;
            st.scrub_resume = false;
        }
        Command::SeekTo(sec) => {
            let target = sec.max(0.0);
            if !local_seek(engine, st, target) {
                request_server_seek(st, sock, target);
            }
        }
        Command::SetRate(r) => {
            engine.set_rate(r.clamp(0.25, 4.0));
            log(format!("倍速 → {r:.2}x"));
        }
        Command::SetVolume(v) => {
            let nv = engine.set_volume(v.clamp(0, 100));
            st.volume_notice = Some((nv, Instant::now()));
            log(format!("音量 → {nv}"));
        }
        Command::SelectAudio(i) => {
            let seek = engine.time_ms() as f64 / 1000.0;
            request_server_audio(st, sock, i, seek);
        }
        Command::SelectSubtitle(row) => {
            if row < 0 {
                return;
            }
            let rows = subtitle_menu(st, &engine.subtitle_tracks());
            let Some((target, _, _)) = rows.get(row as usize) else {
                log(format!("选择字幕 行={row} 已失效，忽略"));
                return;
            };
            match target {
                SubtitleTarget::Off => log(format!("选择字幕 行={row} → 关闭")),
                SubtitleTarget::Nas(index) => log(format!("选择字幕 行={row} → NAS index={index}")),
                SubtitleTarget::Embedded { ordinal, nas_index } => log(format!(
                    "选择字幕 行={row} → 内嵌轨道 #{ordinal} NAS index={}",
                    nas_index.map(|v| v.to_string()).unwrap_or_else(|| "-".into())
                )),
            }
            request_subtitle_only(st, sock, *target);
        }
        Command::SearchSubtitle(query) => {
            let path = st
                .current
                .as_ref()
                .and_then(|i| i.get("file_path").and_then(|v| v.as_str()))
                .or_else(|| st.current_uri.as_deref())
                .unwrap_or("");
            st.subtitle_search_query = query.clone();
            st.online_sub_status = "正在搜索…".into();
            st.online_subs.clear();
            st.online_sub_stage = 1;
            log(format!("发送 9/1 在线字幕搜索: info={query} file_path={path}"));
            sock.send(json!({"f_type": 9, "s_type": 1, "info": query, "file_path": path}));
        }
        Command::OpenSubtitleFiles(id) => {
            let path = st
                .current
                .as_ref()
                .and_then(|i| i.get("file_path").and_then(|v| v.as_str()))
                .or_else(|| st.current_uri.as_deref())
                .unwrap_or("");
            st.online_sub_status = "正在获取字幕文件…".into();
            st.online_subs.clear();
            st.online_sub_stage = 2;
            log(format!("发送 9/2 取字幕文件: sub_id={id}"));
            sock.send(json!({"f_type": 9, "s_type": 2, "sub_id": id, "file_path": path}));
        }
        Command::DownloadSubtitle { url, file_name } => {
            let msg_id = st
                .current
                .as_ref()
                .and_then(|i| i.get("msg_id").and_then(|v| v.as_str()))
                .unwrap_or("0");
            st.online_sub_status = "正在下载字幕…".into();
            st.subtitle_download_pending = true;
            log(format!("发送 9/3 下载字幕: msg_id={msg_id} url={url} file={file_name}"));
            sock.send(json!({
                "f_type": 9, "s_type": 3,
                "msg_id": msg_id, "url": url, "file_path": file_name,
            }));
        }
        Command::AddNasSubtitle(path) => {
            if path.trim().is_empty() {
                log("NAS 字幕路径为空，忽略");
                return;
            }
            log(format!("发送 10/2 添加 NAS 字幕: file_path={path}"));
            sock.send(json!({"f_type": 10, "s_type": 2, "file_path": path}));
        }
        Command::StepSubtitleSetting(row, dir) => {
            let (key, value) = match row {
                0 => {
                    let cur = st.subtitle_setting.get("offset").and_then(|v| as_f64(v)).unwrap_or(0.0);
                    let next = (cur + dir as f64 * 0.5).clamp(-30.0, 30.0);
                    ("offset", json!(format!("{next:.1}")))
                }
                _ => {
                    let cur = st.subtitle_setting.get("size").and_then(|v| as_i64(v)).unwrap_or(100);
                    let next = (cur + dir as i64 * 10).clamp(50, 200);
                    ("size", json!(format!("{next}")))
                }
            };
            update_subtitle_setting(engine, st, key, value, if row == 0 { "延迟" } else { "字号" });
            if st.current.is_some() {
                sock.send(progress_payload(st, engine));
            }
        }
        Command::SetSubtitleSetting(row, idx) => {
            let (key, value, what) = match row {
                2 => (
                    "position",
                    json!(["top", "middle", "bottom"][idx.min(2)]),
                    "位置",
                ),
                _ => (
                    "colour",
                    json!(["white", "yellow", "cyan", "green"][idx.min(3)]),
                    "颜色",
                ),
            };
            update_subtitle_setting(engine, st, key, value, what);
            if st.current.is_some() {
                sock.send(progress_payload(st, engine));
            }
        }
        Command::ResetSubtitleSetting => {
            st.subtitle_setting = json!({"offset": "0.0", "position": "", "colour": "", "size": "100"});
            apply_subtitle_setting(engine, st);
            log("字幕调整已重置");
            if st.current.is_some() {
                sock.send(progress_payload(st, engine));
            }
        }
        Command::DeleteSubtitle(index) => {
            let Some(entry) = subtitle_entry(st, index).cloned() else {
                log(format!("删除字幕 {index}：条目不存在"));
                return;
            };
            let path = entry
                .get("path")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .or_else(|| entry.get("url").and_then(|v| v.as_str()))
                .unwrap_or("");
            if path.is_empty() {
                log(format!("删除字幕 {index}：没有 path/url"));
                return;
            }
            let msg_id = st
                .current
                .as_ref()
                .and_then(|i| i.get("msg_id").and_then(|v| v.as_str()))
                .unwrap_or("0");
            log(format!("发送 9/4 删除字幕: index={index} path={path}"));
            sock.send(json!({"f_type": 9, "s_type": 4, "msg_id": msg_id, "path": path}));
        }
        Command::PreviewSkip { previous, start, end, preview } => {
            if let Some(info) = st.collection_info.as_mut() {
                info["skip"] = json!({
                    "previous": previous.max(0.0),
                    "start": start.max(0.0),
                    "end": end.max(0.0),
                    "preview": preview,
                });
            }
        }
        Command::SetSkip { previous, start, end, preview } => {
            let Some(collection_id) = st
                .collection_info
                .as_ref()
                .and_then(|i| i.get("collection_id").and_then(|v| v.as_str()))
                .map(str::to_string)
            else {
                log("保存片头片尾失败：12/3 尚未提供 collection_id");
                return;
            };
            let skip = json!({
                "previous": previous.max(0.0),
                "start": start.max(0.0),
                "end": end.max(0.0),
                "preview": preview,
            });
            if let Some(info) = st.collection_info.as_mut() {
                info["skip"] = skip.clone();
            }
            log(format!("发送 12/0 保存片头片尾: collection_id={collection_id} skip={skip}"));
            sock.send(json!({
                "f_type": 12,
                "s_type": 0,
                "collection_id": collection_id,
                "previous": previous.max(0.0),
                "start": start.max(0.0),
                "end": end.max(0.0),
                "preview": preview,
            }));
        }
        Command::SelectQuality(i) => {
            set_quality_notice(st, false, "");
            st.quality_request = Some((i, Instant::now()));
            let seek = engine.time_ms() as f64 / 1000.0;
            let audio = st.audio_ordinal.map(|v| v as i64).unwrap_or(-1);
            let subtitle = current_sub_index(st);
            st.pending = Some(Pending { kind: PendingKind::Quality { index: i }, sent_at: Instant::now() });
            log(format!("发送 7/1 选择码流: result={i} seek={seek:.1}s"));
            sock.send(json!({
                "f_type": 7,
                "s_type": 1,
                "result": i,
                "seek": seek,
                "audiotrack": audio,
                "subtitle": subtitle,
            }));
        }
        Command::SetSpherical(enabled) => {
            match engine.set_spherical(enabled, st.settings.spherical_view) {
                Ok(()) => {
                    st.settings.spherical_enabled = enabled;
                    log(format!("360° 投影：{}", if enabled { "已开启（等角柱面 → 平面）" } else { "已关闭" }));
                }
                Err(e) => log(format!("360° 投影不可用：{e}")),
            }
        }
        Command::SetSphericalView(index, value) => {
            if let Some(slot) = st.settings.spherical_view.get_mut(index) {
                let (min, max) = match index {
                    0 => (-180, 180),
                    1 => (-90, 90),
                    _ => (30, 120),
                };
                *slot = value.clamp(min, max);
                if let Err(e) = engine.set_spherical(true, st.settings.spherical_view) {
                    log(format!("360° 视角更新失败：{e}"));
                }
            }
        }
        Command::SetSphericalAngles(yaw, pitch) => {
            st.settings.spherical_view[0] = yaw.clamp(-180, 180);
            st.settings.spherical_view[1] = pitch.clamp(-90, 90);
            engine.set_spherical_async(true, st.settings.spherical_view);
        }
        Command::ResetSpherical => {
            st.settings.spherical_view = [0, 0, 90, 90];
            if st.settings.spherical_enabled {
                if let Err(e) = engine.set_spherical(true, st.settings.spherical_view) {
                    log(format!("360° 视角重置失败：{e}"));
                }
            }
            log("360° 视角已重置");
        }
        Command::CopyInfo(_) => {}
        Command::PlayEpisode(i) => {
            let cur = st.episode_index.unwrap_or(0) as i32;
            request_episode_switch(st, sock, i as i32 - cur);
        }
        Command::ToggleLoop => {
            // 更多弹层那个「循环播放」开关：顺序 ⇄ 全部循环
            st.settings.loop_mode = if st.settings.wraps_list() { 0 } else { 2 };
            st.looping = st.settings.loop_mode != 0;
            log(format!("循环播放：{}", LOOP_NAMES[st.settings.loop_mode]));
        }
        Command::SetLoopMode(i) => {
            st.settings.loop_mode = i.min(3);
            st.looping = st.settings.loop_mode != 0;
            log(format!("循环播放：{}", LOOP_NAMES[st.settings.loop_mode]));
        }
        Command::SetAutoNext(n) => {
            st.settings.auto_next = n;
            // 重新选「按集数」就从这一集开始重新数
            st.episodes_played = 0;
            log(format!(
                "连播：{}",
                match n {
                    0 => "关闭（播完当前集停）".to_string(),
                    255 => "一直连播".to_string(),
                    n => format!("本段共播 {n} 集后停"),
                }
            ));
        }
        Command::Replay => {
            st.finished = false;
            st.error = None;
            st.loading = true;
            st.stop_sent = false;
            engine.seek_ms(0);
            engine.play();
            log("结束页「重播」：回到开头");
        }
        Command::CycleSleepTimer => {
            st.sleep_min = match st.sleep_min {
                None => Some(30),
                Some(30) => Some(60),
                _ => None,
            };
            st.sleep_deadline = st
                .sleep_min
                .map(|m| Instant::now() + Duration::from_secs(m as u64 * 60));
            log(format!(
                "睡眠定时：{}",
                match st.sleep_min {
                    Some(m) => format!("{m} 分钟后暂停"),
                    None => "关闭".to_string(),
                }
            ));
        }
        Command::SetSleepTimer(min) => {
            st.sleep_min = if min == 0 { None } else { Some(min) };
            st.sleep_deadline = st
                .sleep_min
                .map(|m| Instant::now() + Duration::from_secs(m as u64 * 60));
            log(format!(
                "睡眠定时：{}",
                match st.sleep_min {
                    Some(m) => format!("{m} 分钟后暂停"),
                    None => "关闭".to_string(),
                }
            ));
        }
        // handled by the UI thread (needs the window), see AppWindow::pump
        Command::ToggleFullscreen
        | Command::ToggleMaximized
        | Command::ToggleSmallWindow
        | Command::ZoomWindow(_)
        | Command::BossKey
        | Command::Quit => {}
        Command::SetAudioChannel(i) => {
            st.settings.audio_ch = i.min(settings::AUDIO_CHANNELS.len() - 1);
            let actual = st.settings.apply_audio_channel(engine);
            log(format!(
                "声道 → 面板第 {i} 项（引擎实际声道码 {actual}）"
            ));
        }
        Command::SetHdrMode(i) => {
            let i = i.min(2);
            if st.settings.hdr != i {
                st.settings.hdr = i;
                reopen_current(engine, st, "HDR/杜比模式");
            }
        }
        Command::SetDecodeMode(i) => {
            let i = i.min(1);
            if st.settings.decode != i {
                st.settings.decode = i;
                reopen_current(engine, st, if i == 1 { "切到软解码" } else { "切到硬解码" });
            }
        }
        Command::SetDemuxMode(i) => {
            let i = i.min(1);
            if st.settings.demux != i {
                st.settings.demux = i;
                reopen_current(engine, st, "解封装方式");
            }
        }
        Command::SetAdjust(idx, value) => {
            if idx < st.settings.adjust.len() {
                let v = value.clamp(-100, 100);
                // 拖动时每次移动都会来一条，值没变就不重复写 vout / 刷日志
                if st.settings.adjust[idx] != v {
                    st.settings.adjust[idx] = v;
                    st.settings.apply_adjust(engine);
                    st.adjust_applied = true;
                    // 读回来才是证据：vout 没建好时 libvlc 是静默丢掉的
                    let want = 1.0 + st.settings.adjust[0] as f32 / 100.0;
                    let got = engine.adjust(vlc::ADJUST_BRIGHTNESS);
                    log(format!(
                        "图像调节 → {:?}（亮度/对比度/色调/饱和度），亮度读回 {got:.2}/期望 {want:.2}{}",
                        st.settings.adjust,
                        if (got - want).abs() < 0.02 { "，已写到 vout" } else { "，vout 还没就绪" }
                    ));
                }
            }
        }
        Command::ResetAdjust => {
            st.settings.reset_adjust();
            st.settings.apply_adjust(engine);
            st.adjust_applied = true;
            log("图像调节已重置");
        }
        Command::StepSetting(row, dir) => {
            if row == 0 {
                const STEPS: [f64; 7] = [1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0];
                let cur = st.settings.seek_step;
                let i = STEPS
                    .iter()
                    .position(|s| (s - cur).abs() < 0.01)
                    .unwrap_or(3) as i32;
                let next = (i + dir).clamp(0, STEPS.len() as i32 - 1) as usize;
                st.settings.seek_step = STEPS[next];
                log(format!("快进快退步长 → {:.0}s", st.settings.seek_step));
            } else if row == 1 {
                const STEPS: [i32; 5] = [1, 5, 10, 15, 25];
                let cur = st.settings.volume_step;
                let i = STEPS.iter().position(|s| *s == cur).unwrap_or(1) as i32;
                let next = (i + dir).clamp(0, STEPS.len() as i32 - 1) as usize;
                st.settings.volume_step = STEPS[next];
                log(format!("音量步长 → {}%", st.settings.volume_step));
            } else {
                const STEPS: [i32; 6] = [5, 10, 15, 20, 25, 50];
                let cur = st.settings.zoom_step;
                let i = STEPS.iter().position(|s| *s == cur).unwrap_or(1) as i32;
                let next = (i + dir).clamp(0, STEPS.len() as i32 - 1) as usize;
                st.settings.zoom_step = STEPS[next];
                log(format!("窗口缩放步长 → {}%", st.settings.zoom_step));
            }
        }
        Command::ToggleShortcuts => {
            st.settings.shortcuts_enabled = !st.settings.shortcuts_enabled;
            log(format!("快捷键 → {}", if st.settings.shortcuts_enabled { "开启" } else { "关闭" }));
        }
        Command::SetSeekExact(exact) => {
            st.settings.seek_exact = exact;
            log(format!(
                "进度条定位 → {}",
                if exact { "精确（可能等待）" } else { "流畅（关键帧）" }
            ));
        }
    }
}

fn tick(engine: &mut Backend, st: &mut PlayState, sock: &mut Socket) {
    expire_quality_notice(st);
    // mpv 后端靠 IPC 事件更新属性，每轮先读一次
    engine.pump();
    if st.current.is_none() {
        return;
    }
    if st.subtitle_refresh_at.map(|at| Instant::now() >= at).unwrap_or(false) {
        st.subtitle_refresh_at = None;
        log("发送 12/2 刷新字幕列表");
        sock.send(json!({"f_type": 12, "s_type": 2}));
    }
    let state = engine.state();
    engine.note_playing();
    let time_ms = engine.time_ms();
    if st.audio_ordinal.is_none() {
        let tracks: Vec<_> = engine.audio_tracks().into_iter().filter(|t| t.id >= 0).collect();
        st.audio_ordinal = selected_audio_ordinal(&tracks);
    }

    if let Some(at) = st.sleep_deadline {
        if Instant::now() >= at {
            log("睡眠定时到点，暂停播放");
            engine.set_pause(true);
            st.sleep_min = None;
            st.sleep_deadline = None;
        }
    }

    if !st.started_ack && (state == vlc::STATE_PLAYING || time_ms > 0) {
        let uri = st.current_uri.clone().unwrap_or_default();
        let (date, _) = local_now();
        log(format!("播放已开始，上报 1/2 ({uri})"));
        sock.send(json!({
            "f_type": 1,
            "s_type": 2,
            "info": uri,
            "result": 0,
            "time": date,
        }));
        st.started_ack = true;
    }

    if !matches!(st.pending.as_ref().map(|p| &p.kind), Some(PendingKind::Seek { .. }))
        && engine.playback_ready()
    {
        st.loading = false;
    }
    // adjust 滤镜要等 vout 建起来才写得进去：open 后每 250ms 试一次，
    // 用「读回来是不是自己写的值」确认真的落上了，最多 4s（纯音频没有 vout）。
    if !st.adjust_applied {
        let due = st.adjust_retry_at.map(|at| Instant::now() >= at).unwrap_or(false);
        if due {
            st.settings.apply_adjust(engine);
            let want = 1.0 + st.settings.adjust[0] as f32 / 100.0;
            let got = engine.adjust(vlc::ADJUST_BRIGHTNESS);
            if (got - want).abs() < 0.02 {
                st.adjust_applied = true;
                if st.settings.adjust.iter().any(|v| *v != 0) {
                    log(format!("图像调节已落到 vout：{:?}", st.settings.adjust));
                }
            } else if st.adjust_tries < 16 {
                st.adjust_tries += 1;
                st.adjust_retry_at = Some(Instant::now() + Duration::from_millis(250));
            } else {
                st.adjust_applied = true;
                log(format!("图像调节写不进 vout（读回 {got:.2}，期望 {want:.2}），本片不再重试"));
            }
        }
    }
    if let Some(w) = st.seek_watch {
        let status = engine.seek_state();
        let target = w.target;
        if status.seekable == Some(false) {
            log(format!("当前媒体不可本地 seek，转交 11/1 → {target:.1}s"));
            request_server_seek(st, sock, target);
        } else {
            let cur = time_ms as f64 / 1000.0;
            let len_s = engine.length_ms() as f64 / 1000.0;
            let near_end = len_s > 0.0 && target >= len_s - 1.5;
            let restarted = status.restart_seq != w.restart_seq;
            let moved = (time_ms - w.before_ms).abs() >= 200;
            let landed = engine.is_ended()
                || if engine.is_mpv() {
                    mpv_seek_landed(status, w)
                        || seek_settled_by_playback(status, w, time_ms, w.at.elapsed())
                } else {
                    (restarted && !status.seeking)
                        || (w.at.elapsed() >= Duration::from_millis(600)
                            && !status.seeking
                            && ((cur - target).abs() <= 2.5
                                || moved
                                || (near_end && cur >= len_s - 3.0)))
                };
            if landed {
                let elapsed = w.at.elapsed().as_millis();
                st.seek_watch = None;
                st.seek_loading = false;
                log(format!("seek 已恢复 → {target:.1}s（{elapsed}ms，当前 {cur:.1}s）"));
                sock.send(progress_payload(st, engine));
            }
        }
    }

    if state == vlc::STATE_PLAYING && !st.tracks_applied
        && st.tracks_retry_at.map(|at| Instant::now() >= at).unwrap_or(true)
    {
        apply_tracks(engine, st);
    }

    let pending_timed_out = st
        .pending
        .as_ref()
        .map(|p| {
            // 切码流要走 NAS 转码，十几秒才出 m3u8 很正常；其它请求仍按 8s。
            let limit = if matches!(p.kind, PendingKind::Quality { .. }) {
                Duration::from_secs(30)
            } else {
                Duration::from_secs(8)
            };
            p.sent_at.elapsed() > limit
        })
        .unwrap_or(false);
    if pending_timed_out {
        apply_pending_fallback(engine, st);
        sock.send(progress_payload(st, engine));
    }
    // 迟到很久的 7/3 不再算本次切换，收掉一直挂着的「正在切换画质中」。
    if let Some((_, at)) = st.quality_request {
        if st.pending.is_none() && at.elapsed() > Duration::from_secs(120) {
            st.quality_request = None;
            if st
                .quality_notice
                .as_ref()
                .is_some_and(|(notice, _)| !notice.success)
            {
                st.quality_notice = None;
                log("画质切换 120s 无回包，收起提示");
            }
        }
    }

    if engine.is_ended() && !st.finished {
        log("播放结束");
        // 4/3 是位置报告，每集结束都发；1/3 是「停止播放」，
        // 只有真的要停下来时才发——连播中途发 1/3，主进程会当成播放会话结束
        // 直接把连接收掉（自测就撞到过：切到第 2 集后 12 秒连接被关）。
        sock.send(progress_payload(st, engine));
        // 单视频循环：原地重播，不动剧集
        if st.settings.replay_current() {
            log(format!("循环播放：{}，回到开头", LOOP_NAMES[st.settings.loop_mode]));
            engine.seek_ms(0);
            engine.play();
            st.finished = false;
            st.stop_sent = false;
            return;
        }
        st.episodes_played += 1;
        let len = st.episode_list.len();
        let at_end = match st.episode_index {
            Some(i) => i + 1 >= len,
            None => true,
        };
        // 连播：还有下一集，且「按集数」还没播够
        let want_next = !at_end && (st.settings.should_advance(st.episodes_played) || st.settings.wraps_list());
        if want_next && !st.advancing {
            let next = match st.episode_index {
                Some(i) => i + 1,
                None => 0,
            };
            log(format!(
                "连播：已播 {} 集，切下一集（index={next}/{len}）",
                st.episodes_played
            ));
            st.advancing = true;
            st.loading = true;
            st.finished = false;
            request_episode_at(st, sock, next);
            return;
        }
        // 到列表末尾后按循环模式绕回去
        if at_end && len > 1 && st.settings.wraps_list() && !st.advancing {
            let target = if st.settings.loop_mode == 3 {
                random_other_episode(len, st.episode_index.unwrap_or(0), st.episodes_played)
            } else {
                0
            };
            log(format!(
                "{}：回到第 {} 集（index={target}/{len}）",
                LOOP_NAMES[st.settings.loop_mode],
                target + 1
            ));
            st.advancing = true;
            st.loading = true;
            st.finished = false;
            request_episode_at(st, sock, target);
            return;
        }
        if !at_end {
            log(format!(
                "连播已停：本段播完 {} 集（列表还有 {} 集）",
                st.episodes_played,
                len - st.episode_index.map(|i| i + 1).unwrap_or(len)
            ));
        }
        if !st.stop_sent {
            if let Some(uri) = st.current_uri.clone() {
                sock.send(json!({"f_type": 1, "s_type": 3, "url": uri}));
            }
        }
        st.stop_sent = true;
        st.finished = true;
        return;
    }
    if state == vlc::STATE_ERROR {
        if !st.finished {
            log("libvlc 报告播放错误");
            st.finished = true;
            st.loading = false;
            if st.error.is_none() {
                st.error = Some("libvlc 报告播放错误".to_string());
            }
        }
        return;
    }

    if st.last_progress.elapsed() >= Duration::from_secs(10) {
        log(format!("上报进度 4/3: {}s", time_ms / 1000));
        sock.send(progress_payload(st, engine));
        st.last_progress = Instant::now();
        return;
    }
    if st.last_heartbeat.elapsed() >= Duration::from_secs(5) {
        let uri = st.current_uri.clone().unwrap_or_default();
        sock.send(json!({
            "f_type": 4,
            "s_type": 1,
            "info": uri,
            "videotime": (time_ms / 1000).max(0),
            "result": 0,
        }));
        st.last_heartbeat = Instant::now();
    }
}

// ---------------------------------------------------------------------------
// controller
// ---------------------------------------------------------------------------

/// 高频拖动命令：滑杆/音量/360° 视角每动一下都会来一条。
/// 控制线程一轮只能处理一条（还要 tick/回包），不合并的话队列会越积越长，
/// 表现就是音频和画面远远落后于手柄，松手后还在「补动画」。
fn is_drag_command(cmd: &Command) -> bool {
    matches!(
        cmd,
        Command::SetVolume(_) | Command::SetAdjust(..) | Command::SetSphericalAngles(..)
    )
}

fn same_drag_kind(a: &Command, b: &Command) -> bool {
    match (a, b) {
        (Command::SetVolume(_), Command::SetVolume(_)) => true,
        // 不同滑杆不能互相覆盖；同一根才合并。
        (Command::SetAdjust(i, _), Command::SetAdjust(j, _)) => i == j,
        (Command::SetSphericalAngles(..), Command::SetSphericalAngles(..)) => true,
        _ => false,
    }
}

/// 把队列里已经排着的同类拖动命令合并成最后一条；其它消息原样塞回
/// `pending`，下一轮按原顺序处理（不丢事件）。
fn coalesce_drag_command(
    cmd: Command,
    rx: &Receiver<Event>,
    pending: &mut VecDeque<Event>,
) -> Command {
    if !is_drag_command(&cmd) {
        return cmd;
    }
    let mut latest = cmd;
    while let Ok(ev) = rx.try_recv() {
        match ev {
            Event::Command(c) if same_drag_kind(&latest, &c) => latest = c,
            other => pending.push_back(other),
        }
    }
    latest
}

struct ControllerOptions {
    window_id: Option<u32>,
    vlc_paths: vlc::VlcPaths,
}

fn controller(
    rx: Receiver<Event>,
    stream: TcpStream,
    opts: ControllerOptions,
    ui: Arc<Mutex<Snapshot>>,
) -> ExitCode {
    let mut sock = match Socket::new(stream) {
        Ok(s) => s,
        Err(e) => {
            log(format!("初始化 socket 失败: {e}"));
            return ExitCode::FAILURE;
        }
    };

    let paths = opts.vlc_paths;
    log(format!(
        "使用 libvlc: {} (core={:?} plugins={:?})",
        paths.libvlc.display(),
        paths.libvlccore,
        paths.plugins
    ));

    let mut st = PlayState::new();
    st.track_preference = TrackPreference::load();
    // 调试/自测用：ZSPACE_HDR=1|2 直接以 HDR/杜比模式启动（正常走设置面板）
    if let Ok(v) = env::var("ZSPACE_HDR") {
        if let Ok(n) = v.parse::<usize>() {
            st.settings.hdr = n.min(2);
        }
    }
    let mut engine = match Backend::new(&paths, opts.window_id) {
        Ok(e) => e,
        Err(e) => {
            log(format!("引擎初始化失败: {e}"));
            return ExitCode::FAILURE;
        }
    };
    log(format!("引擎: {}", engine.version()));
    if let Some(id) = opts.window_id {
        log(format!("视频输出绑定到 X11 窗口 0x{id:x}"));
    }

    // VLC 4 的 xcb 输出会把嵌入窗口的 WM_CLASS/标题写成 "vlc"，
    // vout 建好后要改回来（否则任务栏显示 VLC，自测按 class 也找不到窗口）。
    let identity = ui::WindowIdentity::new();
    let mut last_ident = Instant::now() - Duration::from_secs(10);
    // mpv 起不来时不要每轮 tick 都重试
    let mut mpv_blocked_until: Option<Instant> = None;
    let mut quit = false;
    let mut pending: VecDeque<Event> = VecDeque::new();
    while !quit {
        // mpv 的 seek/restart/首帧事件不走这条 channel；定位期间必须缩短
        // recv 超时，否则最多白等 150ms 才去 pump 一次 IPC。
        let wait_ms = if st.seek_watch.is_some() { 10 } else { 150 };
        let next = if let Some(ev) = pending.pop_front() {
            Some(ev)
        } else {
            match rx.recv_timeout(Duration::from_millis(wait_ms)) {
                Ok(ev) => Some(ev),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => {
                    quit = true;
                    None
                }
            }
        };
        if let Some(ev) = next {
            match ev {
                Event::Command(Command::Quit) => {
                    log("收到退出命令");
                    quit = true;
                }
                Event::Command(cmd) => {
                    let cmd = coalesce_drag_command(cmd, &rx, &mut pending);
                    handle_command(cmd, &mut engine, &mut st, &mut sock);
                }
                Event::Net(v) => {
                    // The app sends 100/0 (`send cookie params`) right after the
                    // socket is accepted and then waits for the player to speak:
                    // its heartbeat timer (`Ka`) only advances on incoming data,
                    // and the playList is pushed only after that. The official
                    // player answers with 5/2 ("give me the playList"). Without
                    // this the two sides deadlock and the app shows
                    // 「打开视频时发生错误」 after 40 s.
                    if field(&v, "f_type") == Some(100) {
                        log("收到 100/0（cookie/apiHost），回 5/2 请求播放列表");
                        sock.send(json!({"f_type": 5, "s_type": 2}));
                    }
                    quit = handle_message(&v, &mut engine, &mut st);
                }
                Event::NetClosed(reason) => {
                    log(format!("连接结束: {reason}"));
                    quit = true;
                }
            }
        }
        tick(&mut engine, &mut st, &mut sock);
        // HDR/杜比模式要 mpv 渲染（VLC 4 的 libplacebo 不处理 Dolby Vision 元数据），
        // 设置一变就重建后端并按当前位置重开媒体。
        let want_mpv = prefers_mpv();
        if want_mpv != engine.is_mpv() {
            let blocked = mpv_blocked_until.map(|t| Instant::now() < t).unwrap_or(false);
            if !blocked {
                match Backend::new(&paths, opts.window_id) {
                    Ok(fresh) if fresh.is_mpv() == want_mpv => {
                        log(format!(
                            "切换渲染后端 → {}",
                            if want_mpv { "mpv（libplacebo）" } else { "VLC" }
                        ));
                        let was_finished = st.finished;
                        drop(engine);
                        engine = fresh;
                        st.finished = was_finished;
                        if st.current.is_some() {
                            reopen_current(&mut engine, &mut st, "切换渲染后端");
                        }
                    }
                    Ok(_) | Err(_) => {
                        log("mpv 不可用，暂用 VLC 渲染（HDR/杜比颜色仍会偏）");
                        mpv_blocked_until = Some(Instant::now() + Duration::from_secs(30));
                    }
                }
            }
        }
        if let Some(win) = opts.window_id {
            if last_ident.elapsed() >= Duration::from_millis(500) {
                if let Some(ident) = &identity {
                    ident.restore(win, &window_title(&st, &engine.media_info()));
                }
                last_ident = Instant::now();
            }
        }
        if let Ok(mut slot) = ui.lock() {
            *slot = snapshot_of(&mut engine, &st);
        }
        // 播完不退出：留在结束页等用户点「重播 / 下一集」或关窗。
        // 退出仍由三条路径触发：f_type=0、socket 断开、窗口关闭（UI 线程发 Quit）。
    }

    if !st.stop_sent {
        if let Some(uri) = st.current_uri.clone() {
            sock.send(json!({"f_type": 1, "s_type": 3, "url": uri}));
        }
    }
    engine.stop();
    log("播放器退出");
    ExitCode::SUCCESS
}

// ---------------------------------------------------------------------------
// main
// ---------------------------------------------------------------------------

fn main() -> ExitCode {
    let args = Args::parse();

    log(format!(
        "启动: encoded={:?} zoom={} center={:?} app={} lang={} user={:?}",
        args.encoded, args.zoom, args.center, args.app_name, args.lang, args.username
    ));

    // 与原版一致：优先用启动参数里的 server，其次 userData/zspace.conf 的 playerPort。
    let (ip, port) = if let Some(server) = args.server_from_cmd() {
        server
    } else if let Some(port) = port_from_conf(&args.app_name) {
        ("127.0.0.1".to_string(), port)
    } else {
        log("启动参数与 zspace.conf 都没有 playerPort，无法连接主进程");
        return ExitCode::FAILURE;
    };

    let addr: SocketAddr = match format!("{ip}:{port}").parse() {
        Ok(a) => a,
        Err(e) => {
            log(format!("服务地址无效 {ip}:{port}: {e}"));
            return ExitCode::FAILURE;
        }
    };
    log(format!("连接主进程 {addr}"));

    // Resolve libvlc before touching sockets/windows: the bundled Deepin VLC
    // needs its private FFmpeg libraries on LD_LIBRARY_PATH, which only takes
    // effect after a re-exec.
    let paths = match vlc::resolve_paths() {
        Ok(p) => p,
        Err(e) => {
            log(format!("VLC 运行时不可用: {e}"));
            return ExitCode::FAILURE;
        }
    };
    if let Err(e) = maybe_reexec_for_bundled_vlc(&paths) {
        log(format!("重启自身以加载 VLC 依赖失败: {e}"));
        return ExitCode::FAILURE;
    }

    let stream = match connect_with_retry(addr, Duration::from_secs(20)) {
        Ok(s) => s,
        Err(e) => {
            log(e);
            return ExitCode::FAILURE;
        }
    };
    log("已连接主进程");

    let (tx, rx) = mpsc::channel::<Event>();
    let read_stream = match stream.try_clone() {
        Ok(s) => s,
        Err(e) => {
            log(format!("复制 socket 失败: {e}"));
            return ExitCode::FAILURE;
        }
    };
    spawn_reader(read_stream, tx.clone());

    let controller_opts = ControllerOptions {
        window_id: None,
        vlc_paths: paths.clone(),
    };

    let width = (1280.0 * args.zoom) as u16;
    let height = (720.0 * args.zoom) as u16;
    let (cx, cy) = args.center.unwrap_or((960, 540));
    let ui_opts = UiOptions {
        title: format!("极空间播放器 - {}", args.app_name),
        x: cx - (width as i16) / 2,
        y: cy - (height as i16) / 2,
        width,
        height,
        fullscreen: false,
    };
    let mut window = match AppWindow::new(&ui_opts) {
        Ok(w) => w,
        Err(e) => {
            log(format!("创建窗口失败: {e}"));
            return ExitCode::FAILURE;
        }
    };
    let window_id = window.id();
    log(format!("窗口已创建: 0x{window_id:x} {width}x{height} at {},{}", ui_opts.x, ui_opts.y));

    let ui_state = Arc::new(Mutex::new(Snapshot::default()));
    let ui_for_ctl = Arc::clone(&ui_state);
    let controller_opts = ControllerOptions { window_id: Some(window_id), ..controller_opts };
    let handle = std::thread::spawn(move || controller(rx, stream, controller_opts, ui_for_ctl));

    loop {
        let snap = ui_state.lock().map(|s| s.clone()).unwrap_or_default();
        if !window.pump(&tx, &snap) {
            log("窗口关闭");
            let _ = tx.send(Event::Command(Command::Quit));
            break;
        }
        if handle.is_finished() {
            log("控制线程已结束（主进程关闭或播放完成）");
            break;
        }
        // 拖动/缩放期间缩短轮询：覆盖层是 override-redirect 子窗口，位置只能靠
        // ConfigureNotify 事件重新 place，20ms 轮询会让它比视频窗口慢半拍。
        // 进度条拖动时每 2ms 直接查询指针；只上传顶部进度条，秒数变化时更新时间码。
        let idle_ms = if window.geometry_active() {
            2
        } else if window.scrub_active() {
            2
        } else {
            20
        };
        std::thread::sleep(Duration::from_millis(idle_ms));
    }

    // 给控制线程一点时间把 1/3 发出去并停止 libvlc。
    std::thread::sleep(Duration::from_millis(400));
    let _ = handle.join();
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drag_commands_coalesce_to_latest_without_dropping_others() {
        let (tx, rx) = mpsc::channel();
        tx.send(Event::Command(Command::SetAdjust(0, 10))).unwrap();
        tx.send(Event::Command(Command::SetVolume(5))).unwrap();
        tx.send(Event::Command(Command::SetAdjust(0, 30))).unwrap();
        let mut pending = VecDeque::new();
        let out = coalesce_drag_command(Command::SetAdjust(0, 0), &rx, &mut pending);
        // 同一根滑杆只留最后一条，避免控制线程按 20ms 一条慢慢补
        assert!(matches!(out, Command::SetAdjust(0, 30)));
        // 其它消息按原顺序留到下一轮
        assert_eq!(pending.len(), 1);
        assert!(matches!(&pending[0], Event::Command(Command::SetVolume(5))));
    }

    #[test]
    fn different_sliders_are_not_coalesced_together() {
        let (tx, rx) = mpsc::channel();
        tx.send(Event::Command(Command::SetAdjust(1, 40))).unwrap();
        let mut pending = VecDeque::new();
        let out = coalesce_drag_command(Command::SetAdjust(0, 10), &rx, &mut pending);
        assert!(matches!(out, Command::SetAdjust(0, 10)));
        assert_eq!(pending.len(), 1);
        assert!(matches!(&pending[0], Event::Command(Command::SetAdjust(1, 40))));
    }

    #[test]
    fn late_quality_reply_sets_success_and_selection() {
        let mut st = PlayState::new();
        st.format_list = vec![json!({"name": "原画"}), json!({"name": "1080P"})];
        st.quality_request = Some((1, Instant::now()));
        finish_quality_switch(&mut st, 1);
        assert_eq!(st.format_index, Some(1));
        assert!(st.quality_request.is_none());
        let (notice, _) = st.quality_notice.expect("应该有成功提示");
        assert!(notice.success);
        assert!(notice.message.contains("1080P"), "{}", notice.message);
    }

    #[test]
    fn seek_loading_survives_playing_state_until_landed() {
        let mut st = PlayState::new();
        // 已经在播放：普通 loading 会被 tick 清掉，但 seek 的加载卡片要留着
        st.loading = false;
        st.seek_loading = true;
        assert!(loading_for(&st));
        // 落位确认后收起
        st.seek_loading = false;
        assert!(!loading_for(&st));
        // 结束页优先于加载卡片
        st.loading = true;
        st.seek_loading = true;
        st.finished = true;
        assert!(!loading_for(&st));
    }

    #[test]
    fn mpv_seek_waits_for_a_displayed_frame_not_just_playback_restart() {
        let watch = SeekWatch {
            target: 30.0,
            at: Instant::now(),
            before_ms: 0,
            seek_seq: 4,
            restart_seq: 8,
        };
        let status = SeekStatus {
            seekable: Some(true),
            seeking: false,
            paused_for_cache: false,
            seek_seq: 5,
            restart_seq: 9,
            displayed_restart_seq: 8,
        };
        assert!(!mpv_seek_landed(status, watch));
        let displayed = SeekStatus {
            displayed_restart_seq: 9,
            ..status
        };
        assert!(mpv_seek_landed(displayed, watch));
        assert!(!mpv_seek_landed(SeekStatus { restart_seq: 8, ..status }, watch));
        assert!(!mpv_seek_landed(SeekStatus { seeking: true, ..displayed }, watch));
        assert!(!mpv_seek_landed(SeekStatus { seek_seq: 4, ..displayed }, watch));
    }

    #[test]
    fn mpv_seek_settles_when_restart_event_is_missing_but_playback_continues() {
        let watch = SeekWatch {
            target: 25.0,
            at: Instant::now(),
            before_ms: 35_000,
            seek_seq: 8,
            restart_seq: 12,
        };
        let status = SeekStatus {
            seekable: Some(true),
            seeking: false,
            paused_for_cache: false,
            seek_seq: 8,
            restart_seq: 12,
            displayed_restart_seq: 12,
        };
        assert!(!seek_settled_by_playback(
            status,
            watch,
            36_000,
            Duration::from_millis(1499)
        ));
        assert!(seek_settled_by_playback(
            status,
            watch,
            36_000,
            Duration::from_millis(1500)
        ));
        assert!(!seek_settled_by_playback(
            SeekStatus { paused_for_cache: true, ..status },
            watch,
            35_000,
            Duration::from_secs(2)
        ));
        assert!(!seek_settled_by_playback(
            SeekStatus { seeking: true, ..status },
            watch,
            35_000,
            Duration::from_secs(2)
        ));
    }

    #[test]
    fn quality_notice_target_uses_resolution_then_height_then_name() {
        let mut st = PlayState::new();
        st.format_list = vec![
            json!({"name": "高清", "resolution": "1080p"}),
            json!({"name": "高清", "h": 360}),
            json!({"name": "原画"}),
        ];
        assert_eq!(quality_notice_target(&st, 0), "1080P");
        assert_eq!(quality_notice_target(&st, 1), "360P");
        assert_eq!(quality_notice_target(&st, 2), "原画");
        assert_eq!(quality_notice_target(&st, 9), "目标画质");
    }

    #[test]
    fn only_success_quality_notice_expires() {
        let mut st = PlayState::new();
        set_quality_notice(&mut st, false, "");
        st.quality_notice.as_mut().unwrap().1 =
            Instant::now().checked_sub(Duration::from_secs(10)).unwrap();
        expire_quality_notice(&mut st);
        assert!(st.quality_notice.is_some());

        set_quality_notice(&mut st, true, "1080P");
        assert_eq!(st.quality_notice.as_ref().unwrap().0.message, "切换成功，已切换到 1080P");
        st.quality_notice.as_mut().unwrap().1 =
            Instant::now().checked_sub(Duration::from_secs(4)).unwrap();
        expire_quality_notice(&mut st);
        assert!(st.quality_notice.is_none());
    }

    #[test]
    fn subtitle_targets_keep_nas_and_engine_indices_separate() {
        let mut st = PlayState::new();
        st.subtitle_list = vec![
            json!({"index": 5, "url": "/splay/token/5.srt", "external": true}),
            json!({"index": 6, "tags": {"language": "eng"}}),
            json!({"index": 18, "url": "/splay/token/18.srt", "external": true}),
            json!({"index": 19, "tags": {"language": "chi"}}),
        ];
        assert_eq!(subtitle_target_for_index(&st, 18), SubtitleTarget::Nas(18));
        assert_eq!(subtitle_target_for_index(&st, 6), SubtitleTarget::Embedded { ordinal: 0, nas_index: Some(6) });
        assert_eq!(subtitle_target_for_index(&st, 19), SubtitleTarget::Embedded { ordinal: 1, nas_index: Some(19) });
        assert_eq!(SubtitleTarget::Nas(18).protocol_index(), 18);
        assert_eq!(SubtitleTarget::Off.protocol_index(), -1);
    }

    #[test]
    fn audio_menu_uses_engine_selection_and_ignores_stale_protocol_index() {
        let tracks = vec![
            vlc::Track { id: 1, name: "English".into(), external: false, selected: false },
            vlc::Track { id: 2, name: "中文".into(), external: false, selected: true },
        ];
        let rows = audio_menu_rows(&tracks, Some(0));
        assert_eq!(rows, vec![("English".into(), false), ("中文".into(), true)]);
        assert_eq!(audio_menu_rows(&tracks, Some(9)), rows);
    }

    #[test]
    fn audio_menu_falls_back_to_requested_track_until_engine_reports_selection() {
        let tracks = vec![
            vlc::Track { id: 1, name: "English".into(), external: false, selected: false },
            vlc::Track { id: 2, name: "中文".into(), external: false, selected: false },
        ];
        let rows = audio_menu_rows(&tracks, Some(1));
        assert!(!rows[0].1);
        assert!(rows[1].1);
    }

    #[test]
    fn region_refresh_keeps_same_media_tracks_even_when_protocol_resets_them() {
        let mut st = PlayState::new();
        let item = json!({
            "file_path": "/video/movie.mkv",
            "audio_index": 0,
            "subtitle_index": 0,
            "subtitle_list": [{"index": 5, "url": "/sub/5.srt"}],
        });
        st.current = Some(item.clone());
        st.subtitle_list = item["subtitle_list"].as_array().unwrap().clone();
        st.audio_ordinal = Some(1);
        st.subtitle_target = SubtitleTarget::Nas(5);
        let mut refreshed = item.clone();
        refreshed["audio_index"] = json!(0);
        refreshed["subtitle_index"] = json!(-1);
        refreshed.as_object_mut().unwrap().remove("subtitle_list");
        restore_item_tracks(&mut st, &refreshed, true);
        assert_eq!(st.audio_ordinal, Some(1));
        assert_eq!(st.subtitle_target, SubtitleTarget::Nas(5));
        assert_eq!(st.subtitle_list.len(), 1);
    }

    #[test]
    fn restarted_player_restores_preferences_only_for_the_same_media() {
        let item = json!({
            "file_path": "/video/movie.mkv",
            "audio_index": 0,
            "subtitle_index": -1,
            "subtitle_list": [{"index": 5, "url": "/sub/5.srt"}],
        });
        let mut st = PlayState::new();
        st.track_preference = Some(TrackPreference {
            media_key: media_key(&item).unwrap(),
            audio_index: Some(1),
            subtitle_index: Some(5),
        });
        restore_item_tracks(&mut st, &item, true);
        assert_eq!(st.audio_ordinal, Some(1));
        assert_eq!(st.subtitle_target, SubtitleTarget::Nas(5));

        let other = json!({"file_path": "/video/other.mkv", "audio_index": 0, "subtitle_index": -1});
        restore_item_tracks(&mut st, &other, true);
        assert_eq!(st.audio_ordinal, Some(0));
        assert_eq!(st.subtitle_target, SubtitleTarget::Off);
        assert!(st.subtitle_list.is_empty());
    }

    #[test]
    fn explicit_subtitle_off_survives_a_region_refresh() {
        let item = json!({"file_path": "/video/movie.mkv", "subtitle_index": 5});
        let mut st = PlayState::new();
        st.current = Some(item.clone());
        st.subtitle_target = SubtitleTarget::Off;
        restore_item_tracks(&mut st, &item, true);
        assert_eq!(st.subtitle_target, SubtitleTarget::Off);
    }

    #[test]
    fn automatic_subtitle_updates_do_not_replace_an_explicit_choice() {
        let item = json!({"file_path": "/video/movie.mkv", "subtitle_list": [{"index": 7, "url": "/sub/7.srt"}]});
        let mut st = PlayState::new();
        st.current = Some(item.clone());
        st.subtitle_list = item["subtitle_list"].as_array().unwrap().clone();
        st.subtitle_target = SubtitleTarget::Nas(5);
        st.track_preference = Some(TrackPreference {
            media_key: media_key(&item).unwrap(),
            audio_index: Some(1),
            subtitle_index: Some(5),
        });
        assert_eq!(preferred_subtitle_target(&st), Some(SubtitleTarget::Nas(5)));
        st.subtitle_list.push(json!({"index": 5, "url": "/sub/5.srt"}));
        assert_eq!(preferred_subtitle_target(&st), Some(SubtitleTarget::Nas(5)));
        st.track_preference.as_mut().unwrap().subtitle_index = Some(-1);
        st.subtitle_target = SubtitleTarget::Off;
        assert_eq!(preferred_subtitle_target(&st), Some(SubtitleTarget::Off));
    }

    #[test]
    fn readdressing_merges_subtitles_so_audio_switch_keeps_external_choice() {
        let item = json!({
            "file_path": "/video/movie.mkv",
            "subtitle_list": [{"index": 5, "url": "/sub/5.srt"}],
        });
        let mut st = PlayState::new();
        st.current = Some(item.clone());
        st.subtitle_list = item["subtitle_list"].as_array().unwrap().clone();
        st.subtitle_target = SubtitleTarget::Nas(5);
        let mut readdressed = item.clone();
        readdressed["subtitle_list"] = json!([{"index": 0, "tags": {"language": "eng"}}]);
        readdressed["subtitle_index"] = json!(5);
        restore_item_tracks(&mut st, &readdressed, false);
        assert_eq!(st.subtitle_target, SubtitleTarget::Nas(5));
        assert_eq!(subtitle_entry(&st, 5).unwrap()["url"], "/sub/5.srt");
        assert!(subtitle_entry(&st, 0).is_some());
    }

    #[test]
    fn subtitle_menu_adds_real_embedded_tracks_without_duplicating_external_ones() {
        let mut st = PlayState::new();
        st.subtitle_list = vec![json!({"index": 18, "url": "/splay/token/18.srt", "external": true})];
        st.subtitle_target = SubtitleTarget::Nas(18);
        let tracks = vec![
            vlc::Track { id: 0, name: "eng".into(), external: false, selected: true },
            vlc::Track { id: 1, name: "chi".into(), external: false, selected: false },
            vlc::Track { id: 2, name: "外挂字幕".into(), external: true, selected: false },
        ];
        let rows = subtitle_menu(&st, &tracks);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[1].0, SubtitleTarget::Nas(18));
        assert!(rows[1].2);
        assert_eq!(rows[2].0, SubtitleTarget::Embedded { ordinal: 0, nas_index: None });
        assert_eq!(rows[3].0, SubtitleTarget::Embedded { ordinal: 1, nas_index: None });
    }

    #[test]
    fn title_from_skips_empty_fields() {
        assert_eq!(
            title_from(Some(&json!({"title": "", "name": "片名"}))),
            Some("片名".to_string())
        );
        assert_eq!(title_from(Some(&json!({"title": ""}))), None);
        assert_eq!(title_from(None), None);
    }

    #[test]
    fn episode_badge_prefers_app_fields_then_file_name() {
        assert_eq!(episode_badge(&json!({"episode": 6})), Some("第6集".into()));
        assert_eq!(episode_badge(&json!({"ep": "第5集"})), Some("第5集".into()));
        let item = json!({
            "file_name": "Alice.in.Borderland.S03E06.Episode.6.2160p.NF.WEB-DL.DV.H.265.mkv"
        });
        assert_eq!(episode_badge(&item), Some("第6集".into()));
        assert_eq!(episode_badge(&json!({"title": "电影"})), None);
        assert_eq!(episode_from_text("Show.Episode.12.1080p.mkv"), Some("第12集".into()));
        assert_eq!(episode_from_text("剧名 第8集.mkv"), Some("第8集".into()));
    }

    #[test]
    fn window_title_shows_episode_resolution_codec() {
        let mut st = PlayState::new();
        st.collection_info = Some(json!({"title": "弥留之国的爱丽丝 第 3 季"}));
        st.episode_label = "第6集".to_string();
        let hd = vec![
            ("分辨率".to_string(), "1920×1080".to_string()),
            ("视频编码".to_string(), "h264".to_string()),
        ];
        assert_eq!(
            window_title(&st, &hd),
            "弥留之国的爱丽丝 第 3 季 · 第6集 · 1080P · H264"
        );
        let uhd = vec![
            ("分辨率".to_string(), "3840×2160".to_string()),
            (
                "视频编码".to_string(),
                "H.265 / HEVC (High Efficiency Video Coding)".to_string(),
            ),
        ];
        assert_eq!(
            window_title(&st, &uhd),
            "弥留之国的爱丽丝 第 3 季 · 第6集 · 2160P · H265"
        );
    }
}
