//! mpv 后端：HDR / 杜比视界模式专用。
//!
//! 起因：VLC 4 的 libplacebo 输出**没有接上 Dolby Vision 的 dovi 元数据**。
//! 我们实测同一个 Netflix DV Profile 5 片源（IPTPQc2）：
//!
//! * VLC 4 + `:vout=libplacebo`（`gl` / `vk` 两个后端都试了）：画面整体发绿，
//!   libplacebo 日志只有 `(unknown shader)`，既没有 dovi reshape 也没有色调映射；
//! * mpv 0.40 + `--vo=gpu-next`（同一台机器、同一个流、同一帧）：颜色正常，
//!   硬解和软解都正常。
//!
//! 所以默认渲染后端改为 mpv，视频仍然嵌在我们的窗口里（`--wid`），控制走
//! mpv 的 JSON IPC（`--input-ipc-server`）。设置页的兼容/HDR/杜比三档通过
//! libplacebo 参数区分；VLC 仅作为 mpv 不可用时的回退后端。
//!
//! mpv 的属性语义与 libvlc 不同，这里统一换算成调用方（main.rs）原来的口径：
//! 状态用 libvlc 的 `libvlc_state_t` 数值、音量用 0..=125、时间用毫秒。

use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::vlc::{Track, STATE_ENDED, STATE_PAUSED, STATE_PLAYING, STATE_STOPPED};

pub struct Engine {
    child: Child,
    sock_path: PathBuf,
    writer: Option<UnixStream>,
    reader: Option<BufReader<UnixStream>>,
    next_id: u64,
    /// 请求 id → 用途（`track-list` 之类的一次性查询）
    pending: HashMap<u64, String>,
    /// 已收到回执的请求 id（关键命令要等它，确认 mpv 真的收下了）
    answered: std::collections::HashSet<u64>,
    /// 正在等待回执的同步命令；异步命令不进入回执缓存。
    sync_ids: std::collections::HashSet<u64>,
    responses: HashMap<u64, Value>,
    /// mpv 明确返回错误的请求 id；收到回执不等于执行成功。
    failed: std::collections::HashSet<u64>,
    /// mpv 的音轨/字幕轨缓存（track-list 解析结果）
    tracks: Vec<MpvTrack>,
    media_seq: u64,
    tracks_media_seq: Option<u64>,
    track_query: Option<(u64, u64)>,
    next_track_query: Instant,
    // ---- 订阅得到的属性缓存 ----
    time_s: f64,
    length_s: f64,
    paused: bool,
    eof: bool,
    /// mpv 是否处于 idle（没有正在播的文件）
    idle: bool,
    seeking: bool,
    paused_for_cache: bool,
    seekable: Option<bool>,
    seek_seq: u64,
    playback_restart_seq: u64,
    display_watch: DisplayWatch,
    display_query: Option<(u64, Instant)>,
    next_display_query: Instant,
    open_restart_seq: u64,
    resume_seek_pending: bool,
    resume_seek_seen: bool,
    resume_restart_base: u64,
    /// 每收到一次 `file-loaded` 事件 +1（用来确认新文件真的开始加载了）
    loaded_seq: u64,
    /// 续播起点：`open()` 记下，等 `file-loaded` 后再 `seek absolute+exact`。
    /// mpv 的 `loadfile` 第 4 个参数是整数 playlist index，不能传 `start=...`。
    pending_seek: Option<f64>,
    /// mpv 是否已经能响应命令（socket 连通 ≠ 就绪，早发的 loadfile 会被丢掉）
    ready: bool,
    volume: f64,
    rate: f64,
    /// mpv 图像调节属性读回：[亮度, 对比度, 色调, 饱和度]（libvlc 语义）。
    adjust_values: [f32; 4],
    /// 上一次真正写进 mpv 的均衡器属性值，值没变就不重复发 IPC。
    adjust_sent: [f32; 4],
    spherical_enabled: bool,
    spherical_view: [i32; 4],
    media_info: Vec<(String, String)>,
    media_info_values: serde_json::Map<String, Value>,
    next_info_query: Instant,
    info_query: HashMap<u64, (String, u64)>,
    /// 每次 open 之后是否已经看到过「在播」——和 VLC 后端一致，
    /// 用来区分「刚加载」和「播完了」
    ever_played: bool,
    stop_requested: bool,
}

#[derive(Clone, Debug)]
struct MpvTrack {
    id: i64,
    kind: String,
    title: String,
    lang: String,
    external: bool,
    filename: String,
    selected: bool,
}

#[derive(Default)]
struct DisplayWatch {
    baseline: Option<u64>,
    displayed_restart_seq: u64,
}

impl DisplayWatch {
    fn reset(&mut self) {
        self.baseline = None;
    }

    fn needs_query(&self, restart_seq: u64) -> bool {
        self.baseline.is_none() || self.displayed_restart_seq < restart_seq
    }

    fn observe(&mut self, count: Option<u64>, restart_seq: u64) -> bool {
        let Some(count) = count else {
            return false;
        };
        match self.baseline {
            None => self.baseline = Some(count),
            Some(base) if count < base => self.baseline = Some(count),
            Some(base) if count > base => {
                self.baseline = Some(count);
                if self.displayed_restart_seq < restart_seq {
                    self.displayed_restart_seq = restart_seq;
                    return true;
                }
            }
            Some(_) => {}
        }
        false
    }
}

fn vo_fresh_count(data: &Value) -> Option<u64> {
    data.get("fresh")?
        .as_array()?
        .iter()
        .try_fold(0u64, |total, pass| {
            pass.get("count")?.as_u64().map(|count| total + count)
        })
}

impl Engine {
    /// 起一个 `--idle` 的 mpv，嵌到 `window_id` 里，等 IPC socket 就绪。
    pub fn new(window_id: Option<u32>) -> Result<Self, String> {
        let mut n = 0u32;
        let sock_path = loop {
            let p = PathBuf::from(format!("/tmp/zspace-mpv-{}-{n}.sock", std::process::id()));
            if !p.exists() {
                break p;
            }
            n += 1;
            if n > 20 {
                return Err("无法分配 mpv IPC socket 路径".into());
            }
        };

        // 随包自带优先（`<exe>/mpv/{bin,lib}`），没有才用系统装的 mpv。
        // mpv 是子进程，给它一个 LD_LIBRARY_PATH 就够了 —— 这是它比 libvlc
        // 好带的根本原因（那边是 dlopen + 插件按 SONAME 找库，改不了 rpath）。
        let (mpv_bin, mpv_lib) = resolve_mpv();
        let mut cmd = Command::new(&mpv_bin);
        if let Some(lib) = &mpv_lib {
            let mut lp = lib.display().to_string();
            if let Ok(old) = std::env::var("LD_LIBRARY_PATH") {
                if !old.is_empty() {
                    lp = format!("{lp}:{old}");
                }
            }
            cmd.env("LD_LIBRARY_PATH", lp);
        }
        // 注意：mpv 没有 VLC 的 `--no-video-title-show`，带上它 mpv 会直接报
        // 「未知选项」退出，连 IPC socket 都不建。
        cmd.arg("--idle=yes")
            .arg("--no-terminal")
            .arg("--no-input-default-bindings")
            .arg("--no-osc")
            .arg("--input-vo-keyboard=no")
            // 鼠标事件要穿透给我们的窗口：否则控制栏按钮点不动
            // （mpv 的 vo 窗口把按键事件全吃了，和键盘是同一类问题）
            .arg("--input-cursor-passthrough")
            .arg("--cursor-autohide=no")
            .arg("--sub-auto=no")
            .arg("--audio-file-auto=no")
            .arg("--force-window=no")
            .arg("--keep-open=yes")
            .arg("--vo=gpu-next")
            .arg("--gpu-context=x11egl")
            .arg("--hwdec=auto-safe")
            .arg("--hr-seek-framedrop=yes")
            .arg("--demuxer-readahead-secs=2")
            .arg("--cache-pause=no")
            .arg("--msg-level=all=warn")
            .arg(format!("--input-ipc-server={}", sock_path.display()));
        if let Some(id) = window_id {
            cmd.arg(format!("--wid={id}"));
        }
        // 留一份 mpv 自己的日志（warn 级，很小），出问题时才有据可查
        cmd.arg("--log-file=/tmp/zspace-mpv.log");
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // 父进程被 SIGTERM/SIGKILL 时 Rust 的 Drop 不会执行；用 Linux 父死信号兜底。
        let parent_pid = std::process::id();
        unsafe {
            cmd.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM, 0, 0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::getppid() != parent_pid as libc::pid_t {
                    libc::_exit(1);
                }
                Ok(())
            });
        }
        let child = cmd
            .spawn()
            .map_err(|e| format!("启动 mpv 失败（缺 mpv？）: {e}"))?;

        // 等 socket 出现并连上
        let deadline = Instant::now() + Duration::from_secs(3);
        let stream = loop {
            if let Ok(s) = UnixStream::connect(&sock_path) {
                break s;
            }
            if Instant::now() >= deadline {
                return Err(format!("mpv IPC 连接超时: {}", sock_path.display()));
            }
            std::thread::sleep(Duration::from_millis(40));
        };
        // 读用「短超时」而不是 nonblocking：try_clone 出来的 fd 与写端共享
        // 同一个 open file description，设成 nonblocking 会把写也变非阻塞，
        // 命令在缓冲满时会被静默丢掉（sub-add 就这样丢过一次）。
        let reader_stream = stream.try_clone().map_err(|e| e.to_string())?;
        reader_stream
            .set_read_timeout(Some(Duration::from_millis(2)))
            .map_err(|e| e.to_string())?;

        let mut eng = Engine {
            child,
            sock_path,
            writer: Some(stream),
            reader: Some(BufReader::new(reader_stream)),
            // 从 100 起：observe_property 的 id 被占用，它们的回执也带同号
            // request_id，从 1 开始会让 cmd_sync 把 observe 的回执当成自己的，
            // 于是「命令没到 mpv 也当成成功」（切音轨/切码流的新地址就这样丢了）。
            next_id: 100,
            pending: HashMap::new(),
            answered: std::collections::HashSet::new(),
            sync_ids: std::collections::HashSet::new(),
            responses: HashMap::new(),
            failed: std::collections::HashSet::new(),
            tracks: Vec::new(),
            media_seq: 0,
            tracks_media_seq: None,
            track_query: None,
            next_track_query: Instant::now(),
            time_s: 0.0,
            length_s: 0.0,
            paused: false,
            eof: false,
            idle: true,
            seeking: false,
            paused_for_cache: false,
            seekable: None,
            seek_seq: 0,
            playback_restart_seq: 0,
            display_watch: DisplayWatch::default(),
            display_query: None,
            next_display_query: Instant::now(),
            open_restart_seq: 0,
            resume_seek_pending: false,
            resume_seek_seen: false,
            resume_restart_base: 0,
            loaded_seq: 0,
            pending_seek: None,
            ready: false,
            volume: 100.0,
            rate: 1.0,
            adjust_values: [0.0; 4],
            adjust_sent: [0.0; 4],
            spherical_enabled: false,
            spherical_view: [0, 0, 90, 90],
            media_info: Vec::new(),
            media_info_values: serde_json::Map::new(),
            next_info_query: Instant::now(),
            info_query: HashMap::new(),
            ever_played: false,
            stop_requested: false,
        };
        // 订阅需要的属性（之后靠 property-change 事件更新缓存）
        for (id, prop) in [
            (1, "time-pos"),
            (2, "duration"),
            (3, "pause"),
            (4, "eof-reached"),
            (5, "volume"),
            (6, "speed"),
            (7, "track-list"),
            (8, "idle-active"),
            (9, "seeking"),
            (10, "seekable"),
            (11, "paused-for-cache"),
        ] {
            eng.send(json!({"command": ["observe_property", id, prop]}));
        }
        // socket 连上不代表 mpv 能处理命令：它还在初始化 vo / 解码器时，
        // 早发的 loadfile 会被直接丢掉（表现就是播放器一直黑屏、mpv 停在 idle）。
        let deadline = Instant::now() + Duration::from_millis(2000);
        while Instant::now() < deadline {
            eng.query(json!(["get_property", "mpv-version"]), "ready");
            eng.pump_for(Duration::from_millis(50));
            if eng.ready {
                break;
            }
        }
        if !eng.ready {
            crate::log("mpv 2 秒内没有响应命令，后续可能加载失败");
        }
        Ok(eng)
    }

    fn send(&mut self, v: Value) {
        match &mut self.writer {
            Some(w) => match writeln!(w, "{v}").and_then(|_| w.flush()) {
                Ok(()) => {}
                Err(e) => crate::log(format!("mpv IPC 写失败: {e}")),
            },
            None => crate::log("mpv IPC writer 已关闭"),
        }
    }

    fn cmd(&mut self, args: Value) {
        self.next_id += 1;
        let id = self.next_id;
        self.send(json!({"command": args, "request_id": id}));
    }

    // mpv 0.40 的 JSON `set` 只接受字符串值，数字会报 incompatible type。
    fn set(&mut self, property: &str, value: impl ToString) {
        self.cmd(json!(["set", property, value.to_string()]));
    }

    /// 发命令并等 mpv 回执。返回 false 表示超时（mpv 没确认收到）。
    fn cmd_sync(&mut self, args: Value, timeout: Duration) -> bool {
        self.cmd_query(args, timeout).is_some()
    }

    fn cmd_query(&mut self, args: Value, timeout: Duration) -> Option<Value> {
        self.next_id += 1;
        let id = self.next_id;
        self.sync_ids.insert(id);
        self.send(json!({"command": args, "request_id": id}));
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            self.pump_for(Duration::from_millis(20));
            if self.answered.remove(&id) {
                self.sync_ids.remove(&id);
                let success = !self.failed.remove(&id);
                return success.then(|| self.responses.remove(&id)).flatten();
            }
        }
        self.sync_ids.remove(&id);
        self.answered.remove(&id);
        self.failed.remove(&id);
        self.responses.remove(&id);
        None
    }

    fn query(&mut self, args: Value, purpose: &str) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        self.pending.insert(id, purpose.to_string());
        self.send(json!({"command": args, "request_id": id}));
        id
    }

    /// 读走所有已到达的 IPC 行（不阻塞）。
    pub fn pump(&mut self) {
        let mut lines = Vec::new();
        if let Some(r) = &mut self.reader {
            loop {
                let mut line = String::new();
                match r.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => lines.push(line),
                    Err(ref e)
                        if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut =>
                    {
                        break
                    }
                    Err(_) => break,
                }
            }
        }
        for line in lines {
            self.handle_line(line.trim());
        }
    }

    fn pump_for(&mut self, d: Duration) {
        let deadline = Instant::now() + d;
        while Instant::now() < deadline {
            self.pump();
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn handle_line(&mut self, line: &str) {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return;
        };
        if v.get("event").and_then(|e| e.as_str()) == Some("playback-restart") {
            self.playback_restart_seq += 1;
            self.display_watch.reset();
            return;
        }
        if v.get("event").and_then(|e| e.as_str()) == Some("seek") {
            self.seek_seq += 1;
            self.display_watch.reset();
            if self.resume_seek_pending && !self.resume_seek_seen {
                self.resume_seek_seen = true;
                self.resume_restart_base = self.playback_restart_seq;
            }
            return;
        }
        if v.get("event").and_then(|e| e.as_str()) == Some("file-loaded") {
            self.loaded_seq += 1;
            self.tracks.clear();
            self.tracks_media_seq = None;
            self.track_query = None;
            self.next_track_query = Instant::now();
            // 续播起点在这里跳：`loadfile` 的第 4 个参数是整数 playlist index，
            // 不是 per-file options。之前把 `start=2417.000` 塞进去，mpv 直接报
            // "The loadfile option must be an integer" 并丢弃整条命令 → 永久 idle 黑屏。
            // 用 `seek absolute+exact`（不是 `set time-pos`）：实测网络 4K 流上
            // 后者会被忽略，前者能准确跳到 2417.7s。
            if let Some(sec) = self.pending_seek.take() {
                self.seek_ms((sec * 1000.0).round() as i64);
                crate::log(format!(
                    "续播：file-loaded 后 seek {sec:.1}s absolute+exact"
                ));
            }
            return;
        }
        // 播完：mpv 会发 end-file，reason=eof 才算真播完（stop/error 不算）
        if v.get("event").and_then(|e| e.as_str()) == Some("end-file") {
            let reason = v.get("reason").and_then(|r| r.as_str()).unwrap_or("");
            if reason == "eof" {
                self.eof = true;
            }
            return;
        }
        // 属性变更事件
        if v.get("event").and_then(|e| e.as_str()) == Some("property-change") {
            let name = v.get("name").and_then(|n| n.as_str()).unwrap_or("");
            let data = v.get("data").cloned().unwrap_or(Value::Null);
            match name {
                "time-pos" => self.time_s = data.as_f64().unwrap_or(0.0),
                "duration" => self.length_s = data.as_f64().unwrap_or(0.0),
                "pause" => self.paused = data.as_bool().unwrap_or(false),
                "eof-reached" => {
                    if data.as_bool().unwrap_or(false) {
                        self.eof = true;
                    }
                }
                "volume" => self.volume = data.as_f64().unwrap_or(100.0),
                "speed" => self.rate = data.as_f64().unwrap_or(1.0),
                "idle-active" => self.idle = data.as_bool().unwrap_or(false),
                "seeking" => self.seeking = data.as_bool().unwrap_or(false),
                "paused-for-cache" => self.paused_for_cache = data.as_bool().unwrap_or(false),
                "seekable" => self.seekable = data.as_bool(),
                "track-list" => {
                    if self.loaded_seq == self.media_seq {
                        self.tracks = parse_tracks(Some(&data));
                        self.tracks_media_seq = Some(self.media_seq);
                    }
                }
                _ => {}
            }
            if self.time_s > 0.0 {
                self.ever_played = true;
            }
            return;
        }
        // 一次性查询的响应
        if let Some(id) = v.get("request_id").and_then(|i| i.as_u64()) {
            let success = v.get("error").and_then(|e| e.as_str()).unwrap_or("success") == "success";
            if self.sync_ids.remove(&id) {
                self.answered.insert(id);
                self.responses
                    .insert(id, v.get("data").cloned().unwrap_or(Value::Null));
                if !success {
                    self.failed.insert(id);
                }
            }
            self.ready = true;
            if let Some(purpose) = self.pending.remove(&id) {
                if purpose == "vo-passes" {
                    if self
                        .display_query
                        .is_some_and(|(query_id, _)| query_id == id)
                    {
                        self.display_query = None;
                    }
                    if self.display_watch.observe(
                        vo_fresh_count(v.get("data").unwrap_or(&Value::Null)),
                        self.playback_restart_seq,
                    ) {
                        crate::log(format!(
                            "mpv 首帧已显示（playback-restart #{}）",
                            self.playback_restart_seq
                        ));
                    }
                }
                if purpose.starts_with("media-info:") {
                    if let Some((name, seq)) = self.info_query.remove(&id) {
                        if success && self.loaded_seq >= seq {
                            self.media_info_values
                                .insert(name, v.get("data").cloned().unwrap_or(Value::Null));
                        }
                        if self.info_query.is_empty() && self.loaded_seq >= seq {
                            let parsed = parse_media_info(Some(&Value::Object(
                                self.media_info_values.clone(),
                            )));
                            if parsed != self.media_info {
                                // 每次换流只记一次，排查「1080P 颜色不对」时看这行。
                                let summary = parsed
                                    .iter()
                                    .map(|(key, value)| format!("{key}={value}"))
                                    .collect::<Vec<_>>()
                                    .join(" ");
                                crate::log(format!("媒体信息: {summary}"));
                                self.media_info = parsed;
                            }
                            self.next_info_query = Instant::now() + Duration::from_secs(1);
                        }
                    }
                }
                if purpose == "track-list" {
                    if let Some((query_id, seq)) = self.track_query {
                        if query_id == id {
                            self.track_query = None;
                            if success
                                && (self.loaded_seq >= seq
                                    || !parse_tracks(v.get("data")).is_empty())
                            {
                                self.tracks = parse_tracks(v.get("data"));
                                self.tracks_media_seq = Some(seq);
                            }
                        }
                    }
                }
            }
        }
    }

    pub fn version(&self) -> String {
        format!("mpv ({})", resolve_mpv().0.display())
    }

    pub fn media_info(&mut self) -> Vec<(String, String)> {
        if self.loaded_seq == self.media_seq
            && self.info_query.is_empty()
            && Instant::now() >= self.next_info_query
        {
            self.media_info_values.clear();
            for name in [
                "video-codec",
                "video-format",
                "audio-codec-name",
                "video-bitrate",
                "container-fps",
                "fps",
                "width",
                "height",
                "duration",
                "file-size",
                // 颜色链路：1080P 转码颜色不对时，这三项能直接看出是 SDR/HDR/DV。
                "video-params/primaries",
                "video-params/gamma",
                "video-params/pixelformat",
                "video-params/colorlevels",
                "video-params/dolbyvision",
            ] {
                self.next_id += 1;
                let id = self.next_id;
                self.pending.insert(id, format!("media-info:{name}"));
                self.info_query.insert(id, (name.into(), self.media_seq));
                self.send(json!({"command": ["get_property", name], "request_id": id}));
            }
        }
        self.media_info.clone()
    }

    pub fn open(&mut self, uri: &str, options: &[String]) -> Result<(), String> {
        self.stop_requested = true;
        self.media_seq += 1;
        self.open_restart_seq = self.playback_restart_seq;
        self.resume_seek_pending = false;
        self.resume_seek_seen = false;
        self.resume_restart_base = self.playback_restart_seq;
        self.display_watch.reset();
        self.display_query = None;
        self.tracks.clear();
        self.tracks_media_seq = None;
        self.track_query = None;
        self.next_track_query = Instant::now();
        self.media_info.clear();
        self.media_info_values.clear();
        self.info_query.clear();
        self.next_info_query = Instant::now() + Duration::from_millis(300);
        // 直接 `loadfile ... replace`，不先 stop、不等 idle、也不用同步回执。
        //
        // 之前那套「stop → 等 idle-active → cmd_sync(loadfile)」在自测里看着更稳，
        // 实际会让 loadfile 有时根本不执行：mpv 收到 stop 后回到 idle，之后那条
        // loadfile 就再没被处理，表现为播放器打开后一直黑屏（mpv 侧 idle-active=true、
        // path/time-pos 全 unavailable）。简单直接的 replace 反而可靠。
        // 续播起点记下来，等 file-loaded 事件后再 seek —— 绝不能作为
        // loadfile 的第 4 个参数传（那个位置只接受整数 playlist index，传
        // `start=...` 会被 mpv 拒绝整条命令，表现就是续播一直黑屏、从头播正常）。
        self.pending_seek = options.iter().find_map(|o| {
            o.strip_prefix(":start-time=")
                .and_then(|v| v.parse::<f64>().ok())
        });
        self.resume_seek_pending = self.pending_seek.is_some();
        for option in options {
            if let Some(value) = option.strip_prefix(":mpv-hwdec=") {
                self.set("hwdec", value);
            } else if let Some(value) = option.strip_prefix(":mpv-demuxer=") {
                self.set("demuxer", value);
            } else if let Some(value) = option.strip_prefix(":mpv-vo=") {
                self.set("vo", value);
            } else if let Some(value) = option.strip_prefix(":mpv-tone-mapping=") {
                self.set("tone-mapping", value);
            } else if let Some(value) = option.strip_prefix(":mpv-hdr-compute-peak=") {
                self.set("hdr-compute-peak", value);
            } else if let Some(value) = option.strip_prefix(":mpv-hdr-contrast-recovery=") {
                self.set("hdr-contrast-recovery", value);
            }
        }
        self.time_s = 0.0;
        self.seeking = false;
        self.seekable = None;
        // 不清 length_s：`loadfile replace` 之后 mpv 会重新推 duration，
        // 清成 0 会让进度上报带上 duration=0
        self.eof = false;
        self.ever_played = false;
        self.cmd(json!(["loadfile", uri, "replace"]));
        self.stop_requested = false;
        // 给 mpv 一点时间把这条命令读进去。
        //
        // 不要因为 idle-active 还是 true 就重发 loadfile：
        // 4K 网络片源 + start=606 时，mpv 打开文件/索引/seek 本来就要几秒，
        // idle 在这段时间里仍是 true。之前 750 ms 重发第二次 `replace`，
        // 等于把第一次正在进行的加载掐掉，结果是「点了播放一直加载中、进度恒 0」
        // （2026-11-23 21:25 那次点播就是这个现象）。
        self.pump_for(Duration::from_millis(250));
        if self.idle {
            crate::log("loadfile 已发出，mpv 仍在加载（不再重发，避免掐断首次加载）");
        }
        Ok(())
    }

    pub fn play(&mut self) -> i32 {
        self.stop_requested = false;
        self.ever_played = false;
        self.cmd(json!(["set", "pause", "no"]));
        0
    }

    pub fn stop(&mut self) {
        self.stop_requested = true;
        self.cmd(json!(["stop"]));
    }

    pub fn set_pause(&mut self, paused: bool) {
        self.cmd(json!(["set", "pause", if paused { "yes" } else { "no" }]));
        self.paused = paused;
    }

    pub fn state(&self) -> i32 {
        if self.eof {
            STATE_ENDED
        } else if self.paused {
            STATE_PAUSED
        } else if self.time_s > 0.0 {
            STATE_PLAYING
        } else {
            STATE_STOPPED
        }
    }

    pub fn is_playing(&self) -> bool {
        !self.paused && !self.eof && self.time_s > 0.0
    }

    pub fn time_ms(&self) -> i64 {
        (self.time_s * 1000.0) as i64
    }

    pub fn length_ms(&self) -> i64 {
        (self.length_s * 1000.0) as i64
    }

    pub fn seek_ms(&mut self, ms: i64) {
        self.display_watch.reset();
        self.cmd(json!([
            "seek",
            (ms.max(0) as f64) / 1000.0,
            "absolute+exact"
        ]));
        if self.eof {
            self.eof = false;
        }
    }

    pub fn seek_keyframe_ms(&mut self, ms: i64) {
        self.display_watch.reset();
        self.cmd(json!(["seek", (ms.max(0) as f64) / 1000.0, "absolute"]));
        if self.eof {
            self.eof = false;
        }
    }

    fn poll_display(&mut self) {
        if !self.display_watch.needs_query(self.playback_restart_seq) {
            return;
        }
        if let Some((id, sent_at)) = self.display_query {
            if sent_at.elapsed() < Duration::from_secs(1) {
                return;
            }
            self.pending.remove(&id);
            self.display_query = None;
        }
        if Instant::now() < self.next_display_query {
            return;
        }
        let id = self.query(json!(["get_property", "vo-passes"]), "vo-passes");
        self.display_query = Some((id, Instant::now()));
        // 等首帧期间提高轮询频率；已经出帧后恢复 120ms，避免空闲时刷 IPC。
        let interval = if self.display_watch.needs_query(self.playback_restart_seq) {
            Duration::from_millis(30)
        } else {
            Duration::from_millis(120)
        };
        self.next_display_query = Instant::now() + interval;
    }

    pub fn seek_state(&mut self) -> (Option<bool>, bool, bool, u64, u64, u64) {
        self.pump();
        self.poll_display();
        (
            self.seekable,
            self.seeking,
            self.paused_for_cache,
            self.seek_seq,
            self.playback_restart_seq,
            self.display_watch.displayed_restart_seq,
        )
    }

    pub fn playback_ready(&mut self) -> bool {
        self.pump();
        self.poll_display();
        // 暂停时也会渲染定位后的静帧；有输出帧就不应继续盖加载层。
        if self.loaded_seq != self.media_seq || self.seeking || self.time_s <= 0.0 {
            return false;
        }
        let resumed = if self.resume_seek_pending {
            self.resume_seek_seen && self.playback_restart_seq > self.resume_restart_base
        } else {
            self.playback_restart_seq > self.open_restart_seq
        };
        resumed && self.display_watch.displayed_restart_seq >= self.playback_restart_seq
    }

    pub fn volume(&self) -> i32 {
        // mpv 是 0..=100，调用方按 libvlc 的 0..=125 用
        (self.volume * 1.25).round() as i32
    }

    pub fn set_volume(&mut self, volume: i32) -> i32 {
        let v = (volume.clamp(0, 125) as f64) / 1.25;
        self.set("volume", v);
        self.volume = v;
        volume.clamp(0, 125)
    }

    pub fn rate(&self) -> f32 {
        self.rate as f32
    }

    pub fn set_rate(&mut self, rate: f32) -> f32 {
        let r = rate.clamp(0.25, 4.0);
        self.set("speed", r);
        self.rate = r as f64;
        r
    }

    pub fn audio_tracks(&mut self) -> Vec<Track> {
        self.refresh_tracks();
        self.tracks
            .iter()
            .filter(|t| t.kind == "audio")
            .enumerate()
            .map(|(i, t)| Track {
                id: i as i32,
                name: track_label(t),
                external: t.external,
                selected: t.selected,
            })
            .collect()
    }

    pub fn subtitle_tracks(&mut self) -> Vec<Track> {
        self.refresh_tracks();
        self.tracks
            .iter()
            .filter(|t| t.kind == "sub")
            .enumerate()
            .map(|(i, t)| Track {
                id: i as i32,
                name: track_label(t),
                external: t.external,
                selected: t.selected,
            })
            .collect()
    }

    fn refresh_tracks(&mut self) {
        self.pump();
        if self.tracks_media_seq == Some(self.media_seq) {
            return;
        }
        if self
            .track_query
            .as_ref()
            .is_some_and(|(_, seq)| *seq == self.media_seq)
            || Instant::now() < self.next_track_query
        {
            return;
        }
        let id = self.query(json!(["get_property", "track-list"]), "track-list");
        self.track_query = Some((id, self.media_seq));
        self.next_track_query = Instant::now() + Duration::from_millis(500);
        for _ in 0..4 {
            self.pump_for(Duration::from_millis(150));
            if self.tracks_media_seq == Some(self.media_seq) || self.track_query.is_none() {
                break;
            }
        }
    }

    pub fn set_audio_ordinal(&mut self, ordinal: Option<usize>) -> Result<(), String> {
        self.refresh_tracks();
        let ids: Vec<i64> = self
            .tracks
            .iter()
            .filter(|t| t.kind == "audio")
            .map(|t| t.id)
            .collect();
        match ordinal {
            Some(i) => {
                let id = ids
                    .get(i)
                    .ok_or_else(|| format!("音轨索引 {i} 越界(共{})", ids.len()))?;
                self.set("aid", id);
            }
            None => self.set("aid", "auto"),
        }
        Ok(())
    }

    pub fn set_subtitle_ordinal(&mut self, ordinal: Option<usize>) -> Result<(), String> {
        self.refresh_tracks();
        let ids: Vec<i64> = self
            .tracks
            .iter()
            .filter(|t| t.kind == "sub")
            .map(|t| t.id)
            .collect();
        match ordinal {
            Some(i) => {
                let id = ids
                    .get(i)
                    .ok_or_else(|| format!("字幕索引 {i} 越界(共{})", ids.len()))?;
                self.set("sid", id);
            }
            None => self.set("sid", "no"),
        }
        Ok(())
    }

    pub fn add_subtitle(&mut self, uri: &str) -> Result<(), String> {
        self.refresh_tracks();
        if let Some(track) = self
            .tracks
            .iter()
            .find(|track| track.kind == "sub" && track.external && track.filename == uri)
        {
            self.set("sid", track.id);
            return Ok(());
        }
        if !self.cmd_sync(json!(["sub-add", uri, "select"]), Duration::from_secs(3)) {
            return Err("mpv 没有确认 sub-add".into());
        }
        Ok(())
    }

    /// 声道：mpv 用 `audio-channels` / `audio-normalize-downmix`，没有 libvlc 那套
    /// 声道枚举，这里只处理「立体声 / 单声道」这种能映射的，其余交回自动。
    pub fn set_audio_channel(&mut self, channel: Option<i32>) -> i32 {
        let v = channel.unwrap_or(0);
        let mpv = match v {
            1 => Some("stereo"),
            7 => None, // libvlc 的 7 = 5.1；mpv 用 downmix 自动
            _ => None,
        };
        if let Some(spec) = mpv {
            self.set("audio-channels", spec);
        } else {
            self.set("audio-channels", "auto-safe");
        }
        v
    }

    /// 图像调节：libvlc 的 1.0 是「不变」，mpv 的 0 是「不变」，所以做差。
    ///
    /// 走 mpv 自带的视频均衡器属性（brightness/contrast/hue/saturation），
    /// 不走 `vf set`：后者每次都要重建整条滤镜链（实测一帧 80~100ms），
    /// 拖动滑杆时会持续丢帧，命令还会在队列里越积越多，表现为画面卡、
    /// 手柄不跟手、松手后数值还在自己走。
    pub fn set_adjust(&mut self, option: i32, value: f32) {
        // libvlc ADJUST_*: 0 enable / 1 contrast / 2 brightness / 3 hue / 4 saturation
        let (idx, prop) = match option {
            2 => (0, "brightness"),
            1 => (1, "contrast"),
            3 => (2, "hue"),
            4 => (3, "saturation"),
            _ => return,
        };
        // adjust_values 继续存 libvlc 语义，adjust() 的读回值不用改。
        let Some(eq) = mpv_eq_value(option, value) else {
            return;
        };
        self.adjust_values[idx] = if option == 3 {
            let degrees = value.rem_euclid(360.0);
            if degrees > 180.0 {
                degrees - 360.0
            } else {
                degrees
            }
        } else {
            value - 1.0
        };
        if (self.adjust_sent[idx] as f64 - eq).abs() < 0.05 {
            return;
        }
        self.adjust_sent[idx] = eq as f32;
        self.set(prop, format!("{eq:.2}"));
    }

    /// 关闭图像调节＝把四个均衡器属性归零（等价于拆掉 eq 滤镜）。
    pub fn set_adjust_enabled(&mut self, on: bool) {
        if on {
            return;
        }
        for (idx, prop) in ["brightness", "contrast", "hue", "saturation"].iter().enumerate() {
            if self.adjust_sent[idx].abs() > 0.001 {
                self.adjust_sent[idx] = 0.0;
                self.set(prop, "0");
            }
        }
    }

    fn apply_spherical(&mut self, sync: bool) -> Result<(), String> {
        let filter = spherical_filter(self.spherical_enabled, self.spherical_view);
        let accepted = if sync {
            self.cmd_sync(json!(["vf", "set", filter]), Duration::from_millis(600))
        } else {
            self.set("vf", filter);
            true
        };
        if accepted {
            Ok(())
        } else {
            Err("mpv 未接受视频滤镜链".into())
        }
    }

    /// 字幕延迟：入口统一是微秒，mpv 的 `sub-delay` 单位是秒。
    pub fn set_subtitle_delay(&mut self, us: i64) -> Result<(), String> {
        self.set("sub-delay", us as f64 / 1_000_000.0);
        Ok(())
    }
    pub fn set_subtitle_scale(&mut self, scale: f32) -> Result<(), String> {
        self.set("sub-scale", scale as f64);
        Ok(())
    }
    pub fn set_subtitle_position(&mut self, pos: usize) -> Result<(), String> {
        // mpv sub-pos：0 顶 / 100 底（默认），150 再往下一点
        let v = match pos {
            0 => 10.0,
            1 => 55.0,
            _ => 100.0,
        };
        self.set("sub-pos", v);
        Ok(())
    }
    pub fn set_subtitle_color(&mut self, color: usize) -> Result<(), String> {
        let c = match color {
            1 => "1/0.9/0.2/1",
            2 => "0.3/1/1/1",
            3 => "0.4/1/0.4/1",
            _ => "1/1/1/1",
        };
        self.set("sub-color", c);
        Ok(())
    }

    pub fn set_spherical(&mut self, enabled: bool, view: [i32; 4]) -> Result<(), String> {
        self.spherical_enabled = enabled;
        self.spherical_view = view;
        self.apply_spherical(true)
    }

    pub fn set_spherical_async(&mut self, enabled: bool, view: [i32; 4]) {
        self.spherical_enabled = enabled;
        self.spherical_view = view;
        let _ = self.apply_spherical(false);
    }

    pub fn adjust(&self, option: i32) -> f32 {
        let idx = match option {
            1 => 1,
            2 => 0,
            3 => 2,
            4 => 3,
            _ => return 0.0,
        };
        if idx == 2 {
            self.adjust_values[idx].rem_euclid(360.0) / 1.8
        } else {
            1.0 + self.adjust_values[idx]
        }
    }

    pub fn is_ended(&mut self) -> bool {
        self.pump();
        if self.eof {
            return true;
        }
        // eof-reached 有时来不及推送，用「到片尾 + 停了」兜底
        !self.stop_requested && self.length_s > 0.0 && self.time_s + 1.0 >= self.length_s
    }

    pub fn note_playing(&mut self) {
        if self.time_s > 0.0 {
            self.ever_played = true;
        }
    }

    pub fn is_v4(&self) -> bool {
        // 让设置面板按「有 libplacebo」显示文案
        true
    }

    pub fn is_mpv(&self) -> bool {
        true
    }

    pub fn set_xwindow(&mut self, _id: u32) {
        // 窗口在启动参数 `--wid` 里给定，运行期不需要重绑
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.cmd(json!(["quit"]));
        std::thread::sleep(Duration::from_millis(80));
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.sock_path);
    }
}

/// 找 mpv 可执行文件：优先随包自带的，其次 PATH 里的。
fn resolve_mpv() -> (std::path::PathBuf, Option<std::path::PathBuf>) {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let mut cands = vec![dir.join("mpv")];
            if let Some(parent) = dir.parent() {
                cands.push(parent.join("mpv"));
            }
            for base in cands {
                let bin = base.join("bin/mpv");
                if bin.exists() {
                    return (bin, Some(base.join("lib")));
                }
            }
        }
    }
    (std::path::PathBuf::from("mpv"), None)
}

fn track_label(t: &MpvTrack) -> String {
    if !t.title.is_empty() {
        return t.title.clone();
    }
    if !t.lang.is_empty() {
        return t.lang.clone();
    }
    format!("轨道 {}", t.id)
}

/// libvlc 的图像调节值 → mpv 视频均衡器属性值。
/// brightness/contrast/saturation：libvlc 1.0 = 不变 → mpv 0（范围都是 ±100）。
/// hue：libvlc 传 0..360 度，mpv 属性是 -100..=100 对应 -180°..=180°。
fn mpv_eq_value(option: i32, value: f32) -> Option<f64> {
    match option {
        1 | 2 | 4 => Some(((value - 1.0) as f64) * 100.0),
        3 => {
            let degrees = (value.rem_euclid(360.0)) as f64;
            let signed = if degrees > 180.0 { degrees - 360.0 } else { degrees };
            Some(signed / 1.8)
        }
        _ => None,
    }
}

/// 360° 投影的滤镜链。图像调节走 mpv 均衡器属性，不在这里重建。
fn spherical_filter(spherical: bool, view: [i32; 4]) -> String {
    if !spherical {
        return String::new();
    }
    format!(
        "format=yuv420p,v360=input=equirect:output=rectilinear:yaw={}:pitch={}:h_fov={}:v_fov={}",
        view[0], view[1], view[2], view[3]
    )
}

fn parse_media_info(data: Option<&Value>) -> Vec<(String, String)> {
    let Some(data) = data else { return Vec::new() };
    let mut values = std::collections::HashMap::new();
    if let Some(obj) = data.as_object() {
        for (key, value) in obj {
            values.insert(key.as_str(), value);
        }
    } else if let Some(arr) = data.as_array() {
        for pair in arr.chunks_exact(2) {
            if let Some(key) = pair[0].as_str() {
                values.insert(key, &pair[1]);
            }
        }
    }
    let text = |key: &str| {
        values
            .get(key)
            .and_then(|v| v.as_str().filter(|s| !s.is_empty()).map(str::to_string))
    };
    let display = |key: &str| {
        values.get(key).and_then(|v| match v {
            Value::String(s) if !s.is_empty() => Some(s.clone()),
            Value::Bool(b) => Some(if *b { "是" } else { "否" }.to_string()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        })
    };
    let number = |key: &str| values.get(key).and_then(|v| Value::as_f64(*v));
    let mut rows = Vec::new();
    if let Some(v) = text("video-codec") {
        rows.push(("视频编码".into(), v));
    }
    if let Some(v) = text("video-format") {
        rows.push(("视频格式".into(), v));
    }
    if let Some(v) = text("video-params/pixelformat") {
        rows.push(("像素格式".into(), v));
    }
    if let Some(v) = text("video-params/primaries") {
        rows.push(("色域".into(), v));
    }
    if let Some(v) = text("video-params/gamma") {
        rows.push(("传输曲线".into(), v));
    }
    if let Some(v) = text("video-params/colorlevels") {
        rows.push(("色彩范围".into(), v));
    }
    if let Some(v) = display("video-params/dolbyvision") {
        if v != "否" {
            rows.push(("杜比视界".into(), v));
        }
    }
    if let Some(v) = text("audio-codec-name") {
        rows.push(("音频编码".into(), v));
    }
    let fps = number("container-fps")
        .filter(|v| *v > 0.0)
        .or_else(|| number("fps"));
    if let Some(v) = fps {
        rows.push(("帧率".into(), format!("{v:.3} fps")));
    }
    if let (Some(w), Some(h)) = (number("width"), number("height")) {
        rows.push((
            "分辨率".into(),
            format!("{}×{}", w.round() as u32, h.round() as u32),
        ));
    }
    if let Some(v) = number("video-bitrate").filter(|v| *v > 0.0) {
        rows.push(("视频码率".into(), format!("{:.2} Mbps", v / 1_000_000.0)));
    }
    if let Some(v) = number("file-size").filter(|v| *v > 0.0) {
        let (value, unit) = if v >= 1_000_000_000.0 {
            (v / 1_000_000_000.0, "GB")
        } else {
            (v / 1_000_000.0, "MB")
        };
        rows.push(("文件大小".into(), format!("{value:.2} {unit}")));
    }
    if let Some(v) = number("duration").filter(|v| *v > 0.0) {
        let secs = v.round() as u64;
        rows.push((
            "时长".into(),
            format!("{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60),
        ));
    }
    rows
}

fn parse_tracks(data: Option<&Value>) -> Vec<MpvTrack> {
    let Some(arr) = data.and_then(|d| d.as_array()) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|t| {
            let kind = t.get("type").and_then(|v| v.as_str())?.to_string();
            if kind != "audio" && kind != "sub" {
                return None;
            }
            Some(MpvTrack {
                id: t.get("id").and_then(|v| v.as_i64()).unwrap_or(0),
                kind,
                title: t
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                lang: t
                    .get("lang")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                external: t.get("external").and_then(|v| v.as_bool()).unwrap_or(false),
                selected: t.get("selected").and_then(|v| v.as_bool()).unwrap_or(false),
                filename: t
                    .get("external-filename")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_watch_requires_a_frame_after_the_latest_restart() {
        let mut watch = DisplayWatch::default();
        watch.reset();
        assert!(!watch.observe(Some(12), 1));
        assert!(watch.observe(Some(13), 1));
        assert_eq!(watch.displayed_restart_seq, 1);

        watch.reset();
        assert!(!watch.observe(Some(20), 2));
        assert_eq!(watch.displayed_restart_seq, 1);
        assert!(watch.observe(Some(21), 2));
        assert_eq!(watch.displayed_restart_seq, 2);
    }

    #[test]
    fn vo_fresh_count_sums_render_pass_samples() {
        let data = json!({"fresh": [{"count": 3}, {"count": 4}], "redraw": [{"count": 99}]});
        assert_eq!(vo_fresh_count(&data), Some(7));
        assert_eq!(vo_fresh_count(&json!({})), None);
    }

    #[test]
    fn adjust_values_map_to_mpv_equalizer_range() {
        // 亮度/对比度/饱和度：libvlc 1.0 = 不变 → mpv 0
        for option in [1, 2, 4] {
            assert_eq!(mpv_eq_value(option, 1.0), Some(0.0));
            assert_eq!(mpv_eq_value(option, 1.5), Some(50.0));
            assert_eq!(mpv_eq_value(option, 0.5), Some(-50.0));
        }
        // 色调：libvlc 传度数（0..360），mpv 属性 ±100 = ±180°
        assert_eq!(mpv_eq_value(3, 0.0), Some(0.0));
        assert_eq!(mpv_eq_value(3, 90.0), Some(50.0));
        assert_eq!(mpv_eq_value(3, 270.0), Some(-50.0));
        assert_eq!(mpv_eq_value(3, 360.0), Some(0.0));
        assert_eq!(mpv_eq_value(0, 1.0), None);
    }

    #[test]
    fn spherical_filter_projects_equirectangular_only_when_enabled() {
        let filter = spherical_filter(true, [25, -10, 100, 80]);
        assert!(filter.starts_with("format=yuv420p,v360="));
        assert!(filter.contains("input=equirect"));
        assert!(filter.contains("output=rectilinear"));
        assert!(filter.contains("yaw=25:pitch=-10:h_fov=100:v_fov=80"));
        assert_eq!(spherical_filter(false, [0, 0, 90, 90]), "");
    }

    #[test]
    fn media_info_parser_uses_mpv_values_and_omits_unknown_fields() {
        let rows = parse_media_info(Some(&json!([
            "video-codec",
            "h264",
            "width",
            1920,
            "height",
            1080,
            "container-fps",
            23.976,
            "video-bitrate",
            4_500_000,
            "file-size",
            512_000_000,
            "duration",
            125.0,
            "audio-codec-name",
            null
        ])));
        assert!(rows.contains(&("视频编码".into(), "h264".into())));
        assert!(rows.contains(&("分辨率".into(), "1920×1080".into())));
        assert!(rows.contains(&("帧率".into(), "23.976 fps".into())));
        assert!(rows.contains(&("视频码率".into(), "4.50 Mbps".into())));
        assert!(rows.contains(&("文件大小".into(), "512.00 MB".into())));
        assert!(rows.contains(&("时长".into(), "00:02:05".into())));
        assert!(!rows.iter().any(|(label, _)| label == "音频编码"));

        let rows = parse_media_info(Some(&json!({
            "file-size": 1_000_000_000_u64
        })));
        assert!(rows.contains(&("文件大小".into(), "1.00 GB".into())));
    }

    #[test]
    fn track_parser_marks_external_subtitles_and_accepts_empty_lists() {
        let tracks = parse_tracks(Some(&json!([
            {"id": 1, "type": "sub", "lang": "eng", "external": false},
            {"id": 2, "type": "sub", "title": "外挂字幕", "external": true, "selected": true},
            {"id": 3, "type": "audio", "lang": "jpn", "selected": true},
            {"id": 4, "type": "video"}
        ])));
        assert_eq!(tracks.len(), 3);
        assert!(!tracks[0].external);
        assert!(tracks[1].external);
        assert!(tracks[1].selected);
        assert!(tracks[2].selected);
        assert!(parse_tracks(Some(&json!([]))).is_empty());
    }
}
