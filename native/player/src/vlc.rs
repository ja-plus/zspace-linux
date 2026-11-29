//! Minimal libvlc 3.x binding.
//!
//! We deliberately do **not** link against `libvlc-dev`: the system here ships
//! the runtime (`libvlc.so.5`) without headers/pkg-config, so the library is
//! loaded at run time with `dlopen` and the ABI is declared by hand.

use libc::{c_char, c_float, c_int, c_void};
use libloading::os::unix::{Library, RTLD_GLOBAL, RTLD_NOW};
use std::ffi::{CStr, CString};
use std::path::PathBuf;

pub const STATE_PLAYING: i32 = 3;
pub const STATE_PAUSED: i32 = 4;
pub const STATE_STOPPED: i32 = 5;
pub const STATE_ENDED: i32 = 6;
pub const STATE_ERROR: i32 = 7;

/// `libvlc_video_adjust_option_t`（libvlc 3.x）
pub const ADJUST_ENABLE: c_int = 0;
pub const ADJUST_CONTRAST: c_int = 1;
pub const ADJUST_BRIGHTNESS: c_int = 2;
pub const ADJUST_HUE: c_int = 3;
pub const ADJUST_SATURATION: c_int = 4;

const SLAVE_TYPE_SUBTITLE: c_int = 0;

#[derive(Debug, Clone)]
pub struct VlcPaths {
    pub libvlc: PathBuf,
    pub libvlccore: Option<PathBuf>,
    pub plugins: Option<PathBuf>,
    /// VLC 4 的内部辅助库目录（`libvlc_xcb_events.so.0` 等）。
    /// 插件通过 SONAME 依赖它们，而我们没法改第三方的 rpath，
    /// 所以要在加载插件前自己 `dlopen` 一遍让符号全局可见。
    pub aux: Option<PathBuf>,
}

impl VlcPaths {
    /// 是否是 VLC 4 运行时（`libvlc.so.12`，带 libplacebo 输出）。
    pub fn is_v4(&self) -> bool {
        self.libvlc
            .file_name()
            .and_then(|s| s.to_str())
            .map(|s| s.contains(".so.12"))
            .unwrap_or(false)
    }
}

/// 随包自带的 VLC 4：`<播放器目录>/vlc4/{lib,lib/vlc/plugins}`。
///
/// 官方 Linux 发行版里的 VLC 4 包全是 `--disable-libplacebo` 编译的，
/// 只有 Windows 版和 VideoLAN 自己的 nightly 才带 libplacebo 输出，
/// 因此我们把它随包分发，而不是依赖系统。
fn bundled_vlc4() -> Option<VlcPaths> {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(dir) = std::env::var_os("ZSPACE_VLC4_DIR") {
        roots.push(PathBuf::from(dir));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            roots.push(dir.join("vlc4"));
            if let Some(parent) = dir.parent() {
                roots.push(parent.join("vlc4"));
            }
        }
    }
    for root in roots {
        let lib_dir = root.join("lib");
        let lib = lib_dir.join("libvlc.so.12");
        let plugins = lib_dir.join("vlc/plugins");
        if lib.exists() && plugins.is_dir() {
            let core = lib_dir.join("libvlccore.so.9");
            return Some(VlcPaths {
                libvlc: lib,
                libvlccore: core.exists().then_some(core),
                plugins: Some(plugins),
                aux: Some(lib_dir.join("vlc")),
            });
        }
    }
    None
}

/// Picks a self-consistent (library, plugins) pair.
///
/// A libvlc runtime without its matching plugin directory cannot even create an
/// instance, and mixing a 3.0.21 runtime with 3.0.24 plugins is undefined
/// behaviour, so the pair is resolved together.
pub fn resolve_paths() -> Result<VlcPaths, String> {
    // 自带 VLC 4 优先：只有它带 libplacebo，HDR/杜比才能正确显示。
    if let Some(paths) = bundled_vlc4() {
        return Ok(paths);
    }

    let mut candidates: Vec<(PathBuf, PathBuf, PathBuf)> = Vec::new();

    // Debian/Deepin multi-arch layout.
    for arch in ["x86_64-linux-gnu", "aarch64-linux-gnu", "i386-linux-gnu"] {
        candidates.push((
            PathBuf::from(format!("/usr/lib/{arch}/libvlc.so.5")),
            PathBuf::from(format!("/usr/lib/{arch}/libvlccore.so.9")),
            PathBuf::from(format!("/usr/lib/{arch}/vlc/plugins")),
        ));
    }
    // Deepin ships the full VLC app under /opt (runtime + plugins together).
    let opt = PathBuf::from("/opt/apps/org.videolan.www.vlc/files/lib");
    candidates.push((
        opt.join("libvlc.so.5"),
        opt.join("libvlccore.so.9"),
        opt.join("vlc/plugins"),
    ));
    // Some distros keep plugins out of the multi-arch dir.
    candidates.push((
        PathBuf::from("/usr/lib/libvlc.so.5"),
        PathBuf::from("/usr/lib/libvlccore.so.9"),
        PathBuf::from("/usr/lib/vlc/plugins"),
    ));

    let mut partial: Option<VlcPaths> = None;
    for (lib, core, plugins) in candidates {
        if !lib.exists() {
            continue;
        }
        let core = if core.exists() { Some(core) } else { None };
        if plugins.is_dir() {
            return Ok(VlcPaths { libvlc: lib, libvlccore: core, plugins: Some(plugins), aux: None });
        }
        if partial.is_none() {
            partial = Some(VlcPaths { libvlc: lib, libvlccore: core, plugins: None, aux: None });
        }
    }

    partial.ok_or_else(|| {
        "找不到 libvlc.so.5（本机未安装 VLC 运行库时请先安装 libvlc5/vlc-plugin-base）".to_string()
    })
}

struct Functions {
    libvlc_new: unsafe extern "C" fn(c_int, *const *const c_char) -> *mut c_void,
    libvlc_release: unsafe extern "C" fn(*mut c_void),
    libvlc_get_version: unsafe extern "C" fn() -> *const c_char,
    media_new_location: Option<unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void>,
    /// VLC 4 的 `libvlc_media_new_location` 去掉了 instance 参数
    media_new_location_v4: Option<unsafe extern "C" fn(*const c_char) -> *mut c_void>,
    media_add_option: unsafe extern "C" fn(*mut c_void, *const c_char),
    media_release: unsafe extern "C" fn(*mut c_void),
    media_player_new: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    media_player_set_media: unsafe extern "C" fn(*mut c_void, *mut c_void),
    media_player_release: unsafe extern "C" fn(*mut c_void),
    media_player_play: unsafe extern "C" fn(*mut c_void) -> c_int,
    media_player_set_pause: unsafe extern "C" fn(*mut c_void, c_int),
    /// VLC 3：同步停止
    media_player_stop: Option<unsafe extern "C" fn(*mut c_void)>,
    /// VLC 4：`libvlc_media_player_stop` 被移除，只剩异步版本
    media_player_stop_async: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
    media_player_get_state: unsafe extern "C" fn(*mut c_void) -> c_int,
    media_player_is_playing: unsafe extern "C" fn(*mut c_void) -> c_int,
    media_player_get_time: unsafe extern "C" fn(*mut c_void) -> i64,
    media_player_set_time: unsafe extern "C" fn(*mut c_void, i64),
    /// VLC 4 的 `libvlc_media_player_set_time` 多了 `b_fast` 参数，
    /// 按旧签名调会把随机寄存器值当 `b_fast`，触发引擎内的断言直接 abort。
    media_player_set_time_v4: Option<unsafe extern "C" fn(*mut c_void, i64, c_int) -> c_int>,
    media_player_get_length: unsafe extern "C" fn(*mut c_void) -> i64,
    media_player_set_xwindow: unsafe extern "C" fn(*mut c_void, u32),
    audio_set_volume: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    audio_get_volume: unsafe extern "C" fn(*mut c_void) -> c_int,
    media_player_add_slave: unsafe extern "C" fn(*mut c_void, c_int, *const c_char, c_int) -> c_int,
    media_player_set_rate: unsafe extern "C" fn(*mut c_void, c_float) -> c_int,
    media_player_get_rate: unsafe extern "C" fn(*mut c_void) -> c_float,
    video_set_adjust_float: unsafe extern "C" fn(*mut c_void, c_int, c_float) -> c_int,
    video_get_adjust_float: unsafe extern "C" fn(*mut c_void, c_int) -> c_float,
    video_set_adjust_int: unsafe extern "C" fn(*mut c_void, c_int, c_int) -> c_int,
    /// `libvlc_video_set_spu_delay`，微秒。3/4 都有。
    video_set_spu_delay: Option<unsafe extern "C" fn(*mut c_void, i64) -> c_int>,
    /// `libvlc_video_set_spu_text_scale`，仅 VLC 4。
    video_set_spu_text_scale: Option<unsafe extern "C" fn(*mut c_void, c_float) -> c_int>,

    // ---- VLC 3 的 track description 体系（4.0 里整套删掉了） ----
    audio_get_track_description: Option<unsafe extern "C" fn(*mut c_void) -> *mut TrackDescription>,
    video_get_spu_description: Option<unsafe extern "C" fn(*mut c_void) -> *mut TrackDescription>,
    audio_get_track: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
    video_get_spu: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
    audio_set_track: Option<unsafe extern "C" fn(*mut c_void, c_int) -> c_int>,
    video_set_spu: Option<unsafe extern "C" fn(*mut c_void, c_int) -> c_int>,
    track_description_list_release: Option<unsafe extern "C" fn(*mut TrackDescription)>,

    // ---- VLC 3 的声道接口（4.0 换成 stereomode / mixmode） ----
    audio_set_channel: Option<unsafe extern "C" fn(*mut c_void, c_int) -> c_int>,
    audio_get_channel: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,

    // ---- VLC 4 的轨道列表接口 ----
    get_tracklist: Option<unsafe extern "C" fn(*mut c_void, c_int, c_int) -> *mut c_void>,
    tracklist_count: Option<unsafe extern "C" fn(*const c_void) -> usize>,
    tracklist_at: Option<unsafe extern "C" fn(*mut c_void, usize) -> *mut MediaTrack>,
    tracklist_delete: Option<unsafe extern "C" fn(*mut c_void)>,
    select_track: Option<unsafe extern "C" fn(*mut c_void, *const MediaTrack)>,
    unselect_track_type: Option<unsafe extern "C" fn(*mut c_void, c_int)>,

    // ---- VLC 4 的声道接口 ----
    audio_set_stereomode: Option<unsafe extern "C" fn(*mut c_void, c_int) -> c_int>,
    audio_get_stereomode: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
    audio_set_mixmode: Option<unsafe extern "C" fn(*mut c_void, c_int) -> c_int>,
    audio_get_mixmode: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
}

/// `libvlc_media_track_t`（4.0）。只读我们真正要用的几个字段。
#[repr(C)]
pub struct MediaTrack {
    pub i_codec: u32,
    pub i_original_fourcc: u32,
    pub i_id: c_int,
    pub i_type: c_int,
    pub i_profile: c_int,
    pub i_level: c_int,
    pub codec: *mut c_void,
    pub i_bitrate: u32,
    pub psz_language: *mut c_char,
    pub psz_description: *mut c_char,
    pub psz_id: *const c_char,
    pub id_stable: bool,
    pub psz_name: *mut c_char,
    pub selected: bool,
}

/// `libvlc_track_type_t`
const TRACK_AUDIO: c_int = 0;
const TRACK_TEXT: c_int = 2;

fn cstr_opt(p: *const c_char) -> Option<String> {
    if p.is_null() {
        return None;
    }
    let s = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
    (!s.is_empty()).then_some(s)
}

/// VLC 4 的轨道名：`psz_name` 最准，其次 `psz_description`，最后退回语言码。
fn track_name(t: &MediaTrack) -> String {
    cstr_opt(t.psz_name)
        .or_else(|| cstr_opt(t.psz_description))
        .or_else(|| cstr_opt(t.psz_language))
        .unwrap_or_default()
}

#[repr(C)]
pub struct TrackDescription {
    pub i_id: c_int,
    pub psz_name: *mut c_char,
    pub p_next: *mut TrackDescription,
}

#[derive(Debug, Clone)]
pub struct Track {
    pub id: i32,
    pub name: String,
    pub external: bool,
    pub selected: bool,
}

pub struct Vlc {
    _core: Option<Library>,
    _lib: Library,
    /// VLC 4 的内部辅助库（xcb 事件、pulse、vdpau），必须一直持有句柄，
    /// 否则一旦 unload，后面 dlopen 的插件就解析不到这些 SONAME。
    _aux: Vec<Library>,
    inst: *mut c_void,
    f: Functions,
    v4: bool,
}

unsafe fn sym<T: Copy>(lib: &Library, name: &[u8]) -> Result<T, String> {
    let symbol = lib
        .get::<T>(name)
        .map_err(|e| format!("libvlc 缺少符号 {}: {e}", String::from_utf8_lossy(name)))?;
    Ok(std::mem::transmute_copy(&*symbol))
}

/// 可选符号：VLC 3 与 VLC 4 的接口差异靠它区分。
unsafe fn opt_sym<T: Copy>(lib: &Library, name: &[u8]) -> Option<T> {
    lib.get::<T>(name).ok().map(|s| std::mem::transmute_copy(&*s))
}

/// VLC 4 的内部辅助库（`libvlc_xcb_events.so.0` 等）。
///
/// 插件是按 SONAME 依赖它们的，而我们的可执行文件没给 `vlc4/lib/vlc`
/// 写 rpath —— 改不了第三方的 so，只能自己在加载插件前把它们拉进来。
fn preload_aux(paths: &VlcPaths) -> Vec<Library> {
    let Some(dir) = &paths.aux else { return Vec::new() };
    let mut out = Vec::new();
    for name in ["libvlc_xcb_events.so.0", "libvlc_pulse.so.0", "libvlc_vdpau.so.0"] {
        let p = dir.join(name);
        if !p.exists() {
            continue;
        }
        match unsafe { Library::open(Some(&p), RTLD_NOW | RTLD_GLOBAL) } {
            Ok(lib) => out.push(lib),
            Err(e) => crate::log(format!("预加载 {} 失败: {e}", p.display())),
        }
    }
    out
}

impl Vlc {
    pub fn new(paths: &VlcPaths) -> Result<Self, String> {
        // libvlc 3.0 reads the plugin directory from this env variable at
        // instance creation time.
        if let Some(plugins) = &paths.plugins {
            std::env::set_var("VLC_PLUGIN_PATH", plugins);
        }

        // Load libvlccore first with RTLD_GLOBAL so that plugins (which link
        // against it) resolve against the same copy.
        let core = match &paths.libvlccore {
            Some(core) if core.exists() => {
                let lib = unsafe { Library::open(Some(core), RTLD_NOW | RTLD_GLOBAL) }
                    .map_err(|e| format!("加载 {} 失败: {e}", core.display()))?;
                Some(lib)
            }
            _ => None,
        };

        // 自带 VLC 4 的辅助库（插件按 SONAME 依赖它们，改不了 rpath，只能预加载）
        let aux_libs = preload_aux(paths);

        let lib = unsafe { Library::open(Some(&paths.libvlc), RTLD_NOW | RTLD_GLOBAL) }
            .map_err(|e| format!("加载 {} 失败: {e}", paths.libvlc.display()))?;

        let f = unsafe {
            Functions {
                libvlc_new: sym(&lib, b"libvlc_new\0")?,
                libvlc_release: sym(&lib, b"libvlc_release\0")?,
                libvlc_get_version: sym(&lib, b"libvlc_get_version\0")?,
                media_new_location: opt_sym(&lib, b"libvlc_media_new_location\0"),
                media_new_location_v4: opt_sym(&lib, b"libvlc_media_new_location\0"),
                media_add_option: sym(&lib, b"libvlc_media_add_option\0")?,
                media_release: sym(&lib, b"libvlc_media_release\0")?,
                media_player_new: sym(&lib, b"libvlc_media_player_new\0")?,
                media_player_set_media: sym(&lib, b"libvlc_media_player_set_media\0")?,
                media_player_release: sym(&lib, b"libvlc_media_player_release\0")?,
                media_player_play: sym(&lib, b"libvlc_media_player_play\0")?,
                media_player_set_pause: sym(&lib, b"libvlc_media_player_set_pause\0")?,
                media_player_stop: opt_sym(&lib, b"libvlc_media_player_stop\0"),
                media_player_stop_async: opt_sym(&lib, b"libvlc_media_player_stop_async\0"),
                media_player_get_state: sym(&lib, b"libvlc_media_player_get_state\0")?,
                media_player_is_playing: sym(&lib, b"libvlc_media_player_is_playing\0")?,
                media_player_get_time: sym(&lib, b"libvlc_media_player_get_time\0")?,
                media_player_set_time: sym(&lib, b"libvlc_media_player_set_time\0")?,
                media_player_set_time_v4: opt_sym(&lib, b"libvlc_media_player_set_time\0"),
                media_player_get_length: sym(&lib, b"libvlc_media_player_get_length\0")?,
                media_player_set_xwindow: sym(&lib, b"libvlc_media_player_set_xwindow\0")?,
                audio_set_volume: sym(&lib, b"libvlc_audio_set_volume\0")?,
                audio_get_volume: sym(&lib, b"libvlc_audio_get_volume\0")?,
                media_player_add_slave: sym(&lib, b"libvlc_media_player_add_slave\0")?,
                media_player_set_rate: sym(&lib, b"libvlc_media_player_set_rate\0")?,
                media_player_get_rate: sym(&lib, b"libvlc_media_player_get_rate\0")?,
                video_set_adjust_float: sym(&lib, b"libvlc_video_set_adjust_float\0")?,
                video_get_adjust_float: sym(&lib, b"libvlc_video_get_adjust_float\0")?,
                video_set_adjust_int: sym(&lib, b"libvlc_video_set_adjust_int\0")?,
                video_set_spu_delay: opt_sym(&lib, b"libvlc_video_set_spu_delay\0"),
                video_set_spu_text_scale: opt_sym(&lib, b"libvlc_video_set_spu_text_scale\0"),

                audio_get_track_description: opt_sym(&lib, b"libvlc_audio_get_track_description\0"),
                video_get_spu_description: opt_sym(&lib, b"libvlc_video_get_spu_description\0"),
                audio_get_track: opt_sym(&lib, b"libvlc_audio_get_track\0"),
                video_get_spu: opt_sym(&lib, b"libvlc_video_get_spu\0"),
                audio_set_track: opt_sym(&lib, b"libvlc_audio_set_track\0"),
                video_set_spu: opt_sym(&lib, b"libvlc_video_set_spu\0"),
                track_description_list_release: opt_sym(&lib, b"libvlc_track_description_list_release\0"),

                audio_set_channel: opt_sym(&lib, b"libvlc_audio_set_channel\0"),
                audio_get_channel: opt_sym(&lib, b"libvlc_audio_get_channel\0"),

                get_tracklist: opt_sym(&lib, b"libvlc_media_player_get_tracklist\0"),
                tracklist_count: opt_sym(&lib, b"libvlc_media_tracklist_count\0"),
                tracklist_at: opt_sym(&lib, b"libvlc_media_tracklist_at\0"),
                tracklist_delete: opt_sym(&lib, b"libvlc_media_tracklist_delete\0"),
                select_track: opt_sym(&lib, b"libvlc_media_player_select_track\0"),
                unselect_track_type: opt_sym(&lib, b"libvlc_media_player_unselect_track_type\0"),

                audio_set_stereomode: opt_sym(&lib, b"libvlc_audio_set_stereomode\0"),
                audio_get_stereomode: opt_sym(&lib, b"libvlc_audio_get_stereomode\0"),
                audio_set_mixmode: opt_sym(&lib, b"libvlc_audio_set_mixmode\0"),
                audio_get_mixmode: opt_sym(&lib, b"libvlc_audio_get_mixmode\0"),
            }
        };

        if f.media_player_stop.is_none() && f.media_player_stop_async.is_none() {
            return Err("libvlc 既没有 media_player_stop 也没有 stop_async".into());
        }
        let v4 = f.get_tracklist.is_some();

        let mut owned: Vec<CString> = vec![
            CString::new("--intf=dummy").unwrap(),
            CString::new("--no-video-title-show").unwrap(),
        ];
        // VLC 4 随包时没带 lua 模块，`--no-lua` 会变成未知选项导致 libvlc_new 直接失败
        if !v4 {
            owned.push(CString::new("--no-lua").unwrap());
        }
        // 排查引擎层问题（access/vout/解码）时用：ZSPACE_VLC_DEBUG=1 打开 libvlc 日志
        if std::env::var_os("ZSPACE_VLC_DEBUG").is_some() {
            owned.push(CString::new("--verbose=2").unwrap());
        }
        let mut argv: Vec<*const c_char> = owned.iter().map(|s| s.as_ptr()).collect();
        argv.push(std::ptr::null());

        let inst = unsafe { (f.libvlc_new)(argv.len() as c_int - 1, argv.as_ptr()) };
        if inst.is_null() {
            return Err(format!("libvlc_new 失败 ({} / plugins={:?})", paths.libvlc.display(), paths.plugins));
        }

        Ok(Vlc { _core: core, _lib: lib, _aux: aux_libs, inst, f, v4 })
    }

    pub fn version(&self) -> String {
        unsafe {
            let p = (self.f.libvlc_get_version)();
            if p.is_null() { "unknown".into() } else { CStr::from_ptr(p).to_string_lossy().into_owned() }
        }
    }

    /// 停止播放：VLC 3 是同步接口，VLC 4 只剩 `stop_async`。
    pub fn stop_mp(&self, mp: *mut c_void) {
        unsafe {
            if let Some(stop) = self.f.media_player_stop {
                stop(mp);
            } else if let Some(stop) = self.f.media_player_stop_async {
                stop(mp);
            }
        }
    }

    /// 是否是 VLC 4 运行时（决定轨道/声道接口走哪一套）。
    pub fn is_v4(&self) -> bool {
        self.v4
    }
}

impl Drop for Vlc {
    fn drop(&mut self) {
        unsafe { (self.f.libvlc_release)(self.inst) };
    }
}

pub struct Engine {
    vlc: Vlc,
    mp: *mut c_void,
    media: *mut c_void,
    /// 我们自己发过停止（VLC 4 播完和主动停止都是 `Stopped(5)`，
    /// 且位置/时长都会被清零，只能靠这个标志区分）
    stop_requested: std::cell::Cell<bool>,
    /// 本次 play 之后是否真的进过 Playing（区分「刚 play 还没起播」和「播完了」）
    ever_played: std::cell::Cell<bool>,
}

impl Engine {
    pub fn new(paths: &VlcPaths) -> Result<Self, String> {
        let vlc = Vlc::new(paths)?;
        let mp = unsafe { (vlc.f.media_player_new)(vlc.inst) };
        if mp.is_null() {
            return Err("libvlc_media_player_new 失败".into());
        }
        Ok(Engine {
            vlc,
            mp,
            media: std::ptr::null_mut(),
            stop_requested: std::cell::Cell::new(false),
            ever_played: std::cell::Cell::new(false),
        })
    }

    pub fn version(&self) -> String {
        self.vlc.version()
    }

    /// 是否是 VLC 4（带 libplacebo 输出）。设置面板按它选视频输出模块。
    pub fn is_v4(&self) -> bool {
        self.vlc.is_v4()
    }

    pub fn set_xwindow(&self, id: u32) {
        unsafe { (self.vlc.f.media_player_set_xwindow)(self.mp, id) };
    }

    /// Opens `uri`; `options` are libvlc media options such as `:start-time=12`.
    pub fn open(&mut self, uri: &str, options: &[String]) -> Result<(), String> {
        self.stop_requested.set(true);
        self.vlc.stop_mp(self.mp);
        if !self.media.is_null() {
            unsafe {
                (self.vlc.f.media_player_set_media)(self.mp, std::ptr::null_mut());
                (self.vlc.f.media_release)(self.media);
            }
            self.media = std::ptr::null_mut();
        }

        let curi = CString::new(uri).map_err(|_| "播放地址包含 NUL".to_string())?;
        let media = unsafe {
            if self.vlc.v4 {
                let f = self
                    .vlc
                    .f
                    .media_new_location_v4
                    .ok_or("缺少 libvlc_media_new_location")?;
                f(curi.as_ptr())
            } else {
                let f = self
                    .vlc
                    .f
                    .media_new_location
                    .ok_or("缺少 libvlc_media_new_location")?;
                f(self.vlc.inst, curi.as_ptr())
            }
        };
        if media.is_null() {
            return Err(format!("libvlc_media_new_location 失败: {uri}"));
        }
        for option in options {
            if let Ok(copt) = CString::new(option.as_str()) {
                unsafe { (self.vlc.f.media_add_option)(media, copt.as_ptr()) };
            }
        }
        unsafe { (self.vlc.f.media_player_set_media)(self.mp, media) };
        self.media = media;
        Ok(())
    }

    pub fn play(&self) -> i32 {
        self.stop_requested.set(false);
        self.ever_played.set(false);
        unsafe { (self.vlc.f.media_player_play)(self.mp) }
    }

    /// tick 里看到 `Playing` 时调用：之后再看 `Stopped` 才算「播完」。
    pub fn note_playing(&self) {
        if self.state() == STATE_PLAYING {
            self.ever_played.set(true);
        }
    }

    pub fn stop(&mut self) {
        self.stop_requested.set(true);
        self.vlc.stop_mp(self.mp);
    }

    pub fn set_pause(&self, paused: bool) {
        unsafe { (self.vlc.f.media_player_set_pause)(self.mp, paused as c_int) };
    }

    pub fn state(&self) -> i32 {
        unsafe { (self.vlc.f.media_player_get_state)(self.mp) }
    }

    /// 播放是否已经播完。
    ///
    /// VLC 3 播完是 `Ended(6)`；VLC 4 把 `Ended` 从枚举里去掉了，播完走
    /// `Stopping(6)` → `Stopped(5)`，所以只能靠「停住 + 位置已在片尾」判断
    /// （主动 stop 会把位置清零，能区分开）。
    pub fn is_ended(&self) -> bool {
        let state = self.state();
        if self.vlc.v4 {
            if state != 5 && state != 6 {
                return false;
            }
            // 播完时 libvlc 已经把位置和时长都清零，
            // 只能看「确实播过」且「不是我们停的」
            !self.stop_requested.get() && self.ever_played.get()
        } else {
            state == STATE_ENDED
        }
    }

    pub fn is_playing(&self) -> bool {
        unsafe { (self.vlc.f.media_player_is_playing)(self.mp) != 0 }
    }

    pub fn time_ms(&self) -> i64 {
        unsafe { (self.vlc.f.media_player_get_time)(self.mp) }
    }

    pub fn length_ms(&self) -> i64 {
        unsafe { (self.vlc.f.media_player_get_length)(self.mp) }
    }

    pub fn seek_ms(&self, ms: i64) {
        if self.vlc.v4 {
            if let Some(set) = self.vlc.f.media_player_set_time_v4 {
                unsafe { set(self.mp, ms.max(0), 0) };
            }
            return;
        }
        unsafe { (self.vlc.f.media_player_set_time)(self.mp, ms.max(0)) };
    }

    /// libvlc 的 `set_time` 本身就是关键帧级跳转。
    pub fn seek_keyframe_ms(&self, ms: i64) {
        self.seek_ms(ms);
    }

    pub fn volume(&self) -> i32 {
        unsafe { (self.vlc.f.audio_get_volume)(self.mp) }
    }

    pub fn set_volume(&self, volume: i32) -> i32 {
        unsafe { (self.vlc.f.audio_set_volume)(self.mp, volume.clamp(0, 125)) }
    }

    pub fn rate(&self) -> f32 {
        unsafe { (self.vlc.f.media_player_get_rate)(self.mp) }
    }

    pub fn set_rate(&self, rate: f32) -> f32 {
        let rate = rate.clamp(0.25, 4.0);
        unsafe { (self.vlc.f.media_player_set_rate)(self.mp, rate) };
        rate
    }

    fn read_tracks(list: *mut TrackDescription, selected_id: c_int) -> Vec<Track> {
        let mut out = Vec::new();
        let mut p = list;
        while !p.is_null() {
            unsafe {
                let t = &*p;
                let name = if t.psz_name.is_null() {
                    String::new()
                } else {
                    CStr::from_ptr(t.psz_name).to_string_lossy().into_owned()
                };
                out.push(Track { id: t.i_id, name, external: false, selected: selected_id >= 0 && t.i_id == selected_id });
                p = t.p_next;
            }
        }
        out
    }

    /// VLC 4 的轨道列表：只有真实轨道，没有 VLC 3 那个 id=-1 的「禁用」项。
    fn tracks_v4(&self, ty: c_int) -> Vec<Track> {
        let f = &self.vlc.f;
        let (Some(get), Some(count), Some(at), Some(del)) =
            (f.get_tracklist, f.tracklist_count, f.tracklist_at, f.tracklist_delete)
        else {
            return Vec::new();
        };
        let mut out = Vec::new();
        unsafe {
            let list = get(self.mp, ty, 0);
            if list.is_null() {
                return out;
            }
            for i in 0..count(list as *const c_void) {
                let t = at(list, i);
                if t.is_null() {
                    continue;
                }
                let t = &*t;
                out.push(Track { id: i as i32, name: track_name(t), external: false, selected: t.selected });
            }
            del(list);
        }
        out
    }

    pub fn audio_tracks(&self) -> Vec<Track> {
        if self.vlc.v4 {
            return self.tracks_v4(TRACK_AUDIO);
        }
        unsafe {
            let Some(get) = self.vlc.f.audio_get_track_description else { return Vec::new() };
            let list = get(self.mp);
            let selected_id = self.vlc.f.audio_get_track.map(|get| get(self.mp)).unwrap_or(-1);
            let tracks = Self::read_tracks(list, selected_id);
            if let Some(rel) = self.vlc.f.track_description_list_release {
                if !list.is_null() {
                    rel(list);
                }
            }
            tracks
        }
    }

    pub fn subtitle_tracks(&self) -> Vec<Track> {
        if self.vlc.v4 {
            return self.tracks_v4(TRACK_TEXT);
        }
        unsafe {
            let Some(get) = self.vlc.f.video_get_spu_description else { return Vec::new() };
            let list = get(self.mp);
            let selected_id = self.vlc.f.video_get_spu.map(|get| get(self.mp)).unwrap_or(-1);
            let tracks = Self::read_tracks(list, selected_id);
            if let Some(rel) = self.vlc.f.track_description_list_release {
                if !list.is_null() {
                    rel(list);
                }
            }
            tracks
        }
    }

    /// VLC 4 选轨：track 指针只在 tracklist 存活期间有效，
    /// 所以拿序号 → 取指针 → select → 再释放列表，一次做完。
    fn select_track_v4(&self, ty: c_int, ordinal: Option<usize>) -> Result<(), String> {
        let f = &self.vlc.f;
        let (Some(get), Some(count), Some(at), Some(del), Some(select)) =
            (f.get_tracklist, f.tracklist_count, f.tracklist_at, f.tracklist_delete, f.select_track)
        else {
            return Err("当前 libvlc 缺少 tracklist 接口".into());
        };
        unsafe {
            let Some(i) = ordinal else {
                if let Some(unselect) = f.unselect_track_type {
                    unselect(self.mp, ty);
                }
                return Ok(());
            };
            let list = get(self.mp, ty, 0);
            if list.is_null() {
                return Err(format!("轨道索引 {i} 越界(共0)"));
            }
            let n = count(list as *const c_void);
            let track = if i < n { at(list, i) } else { std::ptr::null_mut() };
            if track.is_null() {
                del(list);
                return Err(format!("轨道索引 {i} 越界(共{n})"));
            }
            select(self.mp, track);
            del(list);
            Ok(())
        }
    }

    /// Applies an ordinal index from the NAS (0 = first real track).
    /// `None` disables the track (`subtitle` only); audio falls back to auto.
    pub fn set_audio_ordinal(&self, ordinal: Option<usize>) -> Result<(), String> {
        if self.vlc.v4 {
            return self.select_track_v4(TRACK_AUDIO, ordinal);
        }
        let tracks: Vec<Track> = self.audio_tracks().into_iter().filter(|t| t.id >= 0).collect();
        let id = match ordinal {
            Some(i) => tracks.get(i).map(|t| t.id).ok_or_else(|| format!("音轨索引 {i} 越界(共{})", tracks.len()))?,
            None => -1,
        };
        let Some(set) = self.vlc.f.audio_set_track else { return Err("缺少 audio_set_track".into()) };
        let rc = unsafe { set(self.mp, id) };
        if rc == 0 { Ok(()) } else { Err(format!("切换音轨失败 rc={rc}")) }
    }

    pub fn set_subtitle_ordinal(&self, ordinal: Option<usize>) -> Result<(), String> {
        if self.vlc.v4 {
            return self.select_track_v4(TRACK_TEXT, ordinal);
        }
        let tracks: Vec<Track> = self.subtitle_tracks().into_iter().filter(|t| t.id >= 0).collect();
        let id = match ordinal {
            Some(i) => tracks.get(i).map(|t| t.id).ok_or_else(|| format!("字幕索引 {i} 越界(共{})", tracks.len()))?,
            None => -1,
        };
        let Some(set) = self.vlc.f.video_set_spu else { return Err("缺少 video_set_spu".into()) };
        let rc = unsafe { set(self.mp, id) };
        if rc == 0 { Ok(()) } else { Err(format!("切换字幕失败 rc={rc}")) }
    }

    /// Reserved for the `10/x` external-subtitle messages (not implemented yet).
    #[allow(dead_code)]
    pub fn add_subtitle(&self, uri: &str) -> Result<(), String> {
        let curi = CString::new(uri).map_err(|_| "字幕地址包含 NUL".to_string())?;
        let rc = unsafe { (self.vlc.f.media_player_add_slave)(self.mp, SLAVE_TYPE_SUBTITLE, curi.as_ptr(), 1) };
        if rc == 0 { Ok(()) } else { Err(format!("加载外挂字幕失败 rc={rc}")) }
    }

    /// `libvlc_audio_output_channel_t`：1 立体声 / 2 反向立体声 / 3 左 / 4 右 /
    /// 5 杜比环绕 / 6 4.0 / 7 5.1 / 8 7.1；`None` 交回 libvlc 自己决定。
    ///
    /// VLC 4 把这一项拆成了 stereomode（1–5、7=单声道）和 mixmode（4.0/5.1/7.1），
    /// 数字对不上，必须按值分派。
    pub fn set_audio_channel(&self, channel: Option<i32>) -> i32 {
        let chan = channel.unwrap_or(0);
        if self.vlc.v4 {
            let f = &self.vlc.f;
            unsafe {
                match chan {
                    6 => {
                        if let Some(m) = f.audio_set_mixmode {
                            m(self.mp, 3);
                        }
                    }
                    7 => {
                        if let Some(m) = f.audio_set_mixmode {
                            m(self.mp, 4);
                        }
                    }
                    8 => {
                        if let Some(m) = f.audio_set_mixmode {
                            m(self.mp, 5);
                        }
                    }
                    _ => {
                        if let Some(s) = f.audio_set_stereomode {
                            s(self.mp, chan);
                        }
                    }
                }
            }
            return chan;
        }
        let Some(set) = self.vlc.f.audio_set_channel else { return chan };
        let Some(get) = self.vlc.f.audio_get_channel else { return chan };
        unsafe {
            set(self.mp, chan);
            get(self.mp)
        }
    }

    /// 打开图像调节（`adjust` 滤镜）。必须先 Enable，否则其它项写不进去。
    pub fn set_adjust(&self, option: c_int, value: f32) {
        unsafe {
            (self.vlc.f.video_set_adjust_float)(self.mp, option, value);
        }
    }

    pub fn set_adjust_enabled(&self, on: bool) {
        unsafe {
            (self.vlc.f.video_set_adjust_int)(self.mp, ADJUST_ENABLE, on as c_int);
        }
    }

    /// 字幕延迟（微秒）。libvlc 的 spu-delay 正负和官方一致：
    /// 正数让字幕晚出现。
    pub fn set_subtitle_delay(&self, us: i64) -> Result<(), String> {
        let Some(set) = self.vlc.f.video_set_spu_delay else {
            return Err("当前 libvlc 缺少 video_set_spu_delay".into());
        };
        let rc = unsafe { set(self.mp, us) };
        if rc == 0 { Ok(()) } else { Err(format!("设置字幕延迟失败 rc={rc}")) }
    }

    pub fn set_subtitle_scale(&self, scale: f32) -> Result<(), String> {
        let Some(set) = self.vlc.f.video_set_spu_text_scale else {
            return Err("当前 libvlc 不支持运行时字号（VLC 3）".into());
        };
        let rc = unsafe { set(self.mp, scale) };
        if rc == 0 { Ok(()) } else { Err(format!("设置字幕字号失败 rc={rc}")) }
    }

    /// VLC 没有运行时字幕位置/颜色接口；值随 4/3 上报保存。
    pub fn set_subtitle_position(&self, _pos: usize) -> Result<(), String> {
        Ok(())
    }
    pub fn set_subtitle_color(&self, _color: usize) -> Result<(), String> {
        Ok(())
    }

    pub fn adjust(&self, option: c_int) -> f32 {
        unsafe { (self.vlc.f.video_get_adjust_float)(self.mp, option) }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.vlc.stop_mp(self.mp);
        unsafe {
            if !self.media.is_null() {
                (self.vlc.f.media_player_set_media)(self.mp, std::ptr::null_mut());
                (self.vlc.f.media_release)(self.media);
            }
            (self.vlc.f.media_player_release)(self.mp);
        }
    }
}
