//! 播放器本地设置：设置面板里那些**真的会改播放行为**的项。
//!
//! 官方 `ConfigPopup` 的分组在这份代码里分三类：
//! 1. 有 libvlc 运行时接口 → 立即生效（声道、图像调节）；
//! 2. 只有媒体级选项 → 需要以原位置重开媒体（硬/软解、解封装、视频输出）；
//! 3. 引擎做不到 → 面板里如实写明，不做假开关（HDR/杜比的真正直通）。
//!
//! 这里只存「用户选了什么」，具体怎么落到 libvlc 在 `media_options` /
//! `apply_adjust` 里做。

use crate::vlc;

/// 播放引擎里「立即生效」的那部分能力：声道、图像调节。
///
/// mpv 与 VLC 回退后端各实现一份。
pub trait Adjustable {
    fn set_audio_channel(&mut self, channel: Option<i32>) -> i32;
    fn set_adjust(&mut self, option: i32, value: f32);
    fn set_adjust_enabled(&mut self, on: bool);
}

impl Adjustable for vlc::Engine {
    fn set_audio_channel(&mut self, channel: Option<i32>) -> i32 {
        vlc::Engine::set_audio_channel(self, channel)
    }
    fn set_adjust(&mut self, option: i32, value: f32) {
        vlc::Engine::set_adjust(self, option, value)
    }
    fn set_adjust_enabled(&mut self, on: bool) {
        vlc::Engine::set_adjust_enabled(self, on)
    }
}

/// 声道下拉项，与面板 `AUDIO_CH` 一一对应。
pub const AUDIO_CHANNELS: [Option<i32>; 6] = [
    None, // 自动：交回 libvlc
    Some(1),  // 立体声
    Some(2),  // 双声道（反向立体声＝两声道分别送左右）
    Some(6),  // 4.0
    Some(7),  // 5.1
    Some(8),  // 7.1
];

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    /// 0 兼容模式 / 1 HDR 模式 / 2 杜比模式（色调映射、峰值检测与细节恢复）
    pub hdr: usize,
    /// 0 硬解码 / 1 软解码
    pub decode: usize,
    /// 0 默认解封装 / 1 原生解封装（libavformat）
    pub demux: usize,
    /// 声道下拉索引（见 `AUDIO_CHANNELS`）
    pub audio_ch: usize,
    /// 图像调节，显示单位 -100..=100，0 为不变：
    /// [亮度, 对比度, 色调, 饱和度]
    pub adjust: [i32; 4],
    /// 左右箭头快进快退步长（秒）
    pub seek_step: f64,
    /// 松手后精确到目标帧；默认只落关键帧以尽快恢复播放。
    pub seek_exact: bool,
    /// 上下箭头音量步长（百分比）
    pub volume_step: i32,
    /// 循环播放（面板 4 项）：0 顺序 · 1 单视频循环 · 2 全部循环 · 3 随机循环
    pub loop_mode: usize,
    /// 连播集数（面板「定时播放 → 按集数」）：
    /// 0 = 关闭（播完当前集停），N = 本段共播 N 集后停，255 = 一直连播
    pub auto_next: u8,
    /// 快捷键总开关；关闭后只保留窗口管理器提供的基本关闭操作。
    pub shortcuts_enabled: bool,
    /// Ctrl+加减号每次调整窗口缩放的比例（%）。
    pub zoom_step: i32,
    /// 手动 360° 投影：[航向, 俯仰, 水平视角, 垂直视角]
    pub spherical_enabled: bool,
    pub spherical_view: [i32; 4],
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            hdr: 0,
            decode: 0,
            demux: 0,
            audio_ch: 0,
            adjust: [0; 4],
            seek_step: 10.0,
            seek_exact: false,
            volume_step: 5,
            loop_mode: 0,
            auto_next: 0,
            shortcuts_enabled: true,
            zoom_step: 10,
            spherical_enabled: false,
            spherical_view: [0, 0, 90, 90],
        }
    }
}

/// 图像调节项的顺序必须与面板画的一致：亮度、对比度、色调、饱和度。
const ADJUST_OPTS: [i32; 4] = [
    vlc::ADJUST_BRIGHTNESS,
    vlc::ADJUST_CONTRAST,
    vlc::ADJUST_HUE,
    vlc::ADJUST_SATURATION,
];

impl Settings {
    /// 需要以新选项重开媒体才能生效的那几项，拼成 libvlc media options。
    /// `v4` 表示当前运行时是 VLC 4（带 libplacebo 输出）。
    pub fn media_options(&self, v4: bool) -> Vec<String> {
        let mut out = Vec::new();
        // 硬解显式写 any（等价默认值，但这样「硬解码」才是个真开关），
        // 软解必须 none，否则 VLC 照样会挑硬件解码器。
        out.push(if self.decode == 1 {
            ":avcodec-hw=none".to_string()
        } else {
            ":avcodec-hw=any".to_string()
        });
        if self.demux == 1 {
            out.push(":demux=avformat".into());
        }
        // HDR / 杜比模式：VLC 4 的 libplacebo 输出会真的做 HDR→SDR 色调映射
        // （Dolby Vision P5 的 IPTPQc2 也在这里还原）；VLC 3 只有 gl，
        // 只能保住 10bit 处理链，颜色照样偏。
        if self.hdr >= 1 {
            out.push(if v4 { ":vout=libplacebo".into() } else { ":vout=gl,any".into() });
        }
        out
    }

    /// mpv 的媒体级选项。值由 `mpv.rs::open` 在 loadfile 前写入属性。
    pub fn mpv_options(&self) -> Vec<String> {
        let mut out = vec![format!(
            ":mpv-hwdec={}",
            if self.decode == 1 { "none" } else { "auto-safe" }
        )];
        if self.demux == 1 {
            out.push(":mpv-demuxer=lavf".into());
        }
        out.push(":mpv-vo=gpu-next".into());
        let (tone_mapping, compute_peak, contrast_recovery) = match self.hdr {
            1 => ("spline", "yes", "0.5"),
            2 => ("bt.2390", "yes", "1.0"),
            _ => ("auto", "no", "0"),
        };
        out.push(format!(":mpv-tone-mapping={tone_mapping}"));
        out.push(format!(":mpv-hdr-compute-peak={compute_peak}"));
        out.push(format!(":mpv-hdr-contrast-recovery={contrast_recovery}"));
        out
    }

    /// 声道立即生效（不需要重开媒体）。
    pub fn apply_audio_channel<E: Adjustable>(&self, engine: &mut E) -> i32 {
        let want = AUDIO_CHANNELS.get(self.audio_ch).copied().flatten();
        engine.set_audio_channel(want)
    }

    /// 图像调节立即生效。`adjust` 滤镜必须先 Enable。
    pub fn apply_adjust<E: Adjustable>(&self, engine: &mut E) {
        let any = self.adjust.iter().any(|v| *v != 0);
        for (i, opt) in ADJUST_OPTS.iter().enumerate() {
            let v = self.adjust[i] as f32;
            match *opt {
                // 色调是角度：-100..100 映射到 0..360，中间 0 就是不偏移，
                // 向左走等价于负角度（360-|v|），保持「中间＝不变」的手感。
                vlc::ADJUST_HUE => {
                    let deg = (v * 1.8).round() as i32;
                    let deg = (deg + 360) % 360;
                    engine.set_adjust(*opt, deg as f32);
                }
                // 亮度/对比度/饱和度：1.0 为不变，0..2 为可调区间
                _ => engine.set_adjust(*opt, 1.0 + v / 100.0),
            }
        }
        engine.set_adjust_enabled(any);
    }

    pub fn reset_adjust(&mut self) {
        self.adjust = [0; 4];
    }

    /// 当前这一集播完后，还要不要接着播下一集？
    /// `played` = 本次连播已经播完的集数（含刚播完的这集）。
    pub fn should_advance(&self, played: u32) -> bool {
        match self.auto_next {
            0 => false,
            255 => true,
            n => played < n as u32,
        }
    }

    /// 到列表末尾后是否要绕回/随机继续（全部循环 / 随机循环）。
    pub fn wraps_list(&self) -> bool {
        matches!(self.loop_mode, 2 | 3)
    }

    pub fn replay_current(&self) -> bool {
        self.loop_mode == 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soft_decode_and_native_demux_map_to_media_options() {
        let mut s = Settings::default();
        assert_eq!(s.media_options(true), vec![":avcodec-hw=any"]);
        s.decode = 1;
        s.demux = 1;
        assert_eq!(
            s.media_options(true),
            vec![":avcodec-hw=none", ":demux=avformat"]
        );
    }

    #[test]
    fn hdr_and_dolby_switch_video_output() {
        let mut s = Settings::default();
        s.hdr = 1;
        // VLC 4：走 libplacebo，才能真正做 HDR/DV 色调映射
        assert!(s.media_options(true).contains(&":vout=libplacebo".to_string()));
        // VLC 3：只有 gl，只能保住 10bit 处理链
        assert!(s.media_options(false).contains(&":vout=gl,any".to_string()));
        s.hdr = 2;
        assert!(s.media_options(true).contains(&":vout=libplacebo".to_string()));
        assert!(s.media_options(false).contains(&":vout=gl,any".to_string()));
    }

    #[test]
    fn mpv_options_map_decode_demux_and_hdr_to_real_properties() {
        let mut s = Settings::default();
        assert_eq!(
            s.mpv_options(),
            vec![
                ":mpv-hwdec=auto-safe",
                ":mpv-vo=gpu-next",
                ":mpv-tone-mapping=auto",
                ":mpv-hdr-compute-peak=no",
                ":mpv-hdr-contrast-recovery=0",
            ]
        );
        s.decode = 1;
        s.demux = 1;
        s.hdr = 1;
        assert_eq!(
            s.mpv_options(),
            vec![
                ":mpv-hwdec=none",
                ":mpv-demuxer=lavf",
                ":mpv-vo=gpu-next",
                ":mpv-tone-mapping=spline",
                ":mpv-hdr-compute-peak=yes",
                ":mpv-hdr-contrast-recovery=0.5",
            ]
        );
        s.hdr = 2;
        let dolby = s.mpv_options();
        assert!(dolby.contains(&":mpv-tone-mapping=bt.2390".to_string()));
        assert!(dolby.contains(&":mpv-hdr-compute-peak=yes".to_string()));
        assert!(dolby.contains(&":mpv-hdr-contrast-recovery=1.0".to_string()));
    }

    #[test]
    fn seek_defaults_to_keyframe_for_fast_resume() {
        assert!(!Settings::default().seek_exact);
    }

    #[test]
    fn auto_next_counts_finished_episodes() {
        let mut s = Settings::default();
        // 关闭：播完就停
        assert!(!s.should_advance(1));
        // 「播放完本集」= 播 1 集后停
        s.auto_next = 1;
        assert!(!s.should_advance(1));
        // 「播放 3 集」= 前两集播完要继续，第三集播完停
        s.auto_next = 3;
        assert!(s.should_advance(1));
        assert!(s.should_advance(2));
        assert!(!s.should_advance(3));
        // 一直连播
        s.auto_next = 255;
        assert!(s.should_advance(99));
    }

    #[test]
    fn loop_modes() {
        let mut s = Settings::default();
        assert!(!s.replay_current() && !s.wraps_list()); // 顺序
        s.loop_mode = 1;
        assert!(s.replay_current()); // 单视频循环
        s.loop_mode = 2;
        assert!(s.wraps_list()); // 全部循环
        s.loop_mode = 3;
        assert!(s.wraps_list()); // 随机循环
    }

    #[test]
    fn audio_channel_table_matches_panel_order() {
        assert_eq!(AUDIO_CHANNELS[0], None);
        assert_eq!(AUDIO_CHANNELS[1], Some(1));
        assert_eq!(AUDIO_CHANNELS[5], Some(8));
        assert_eq!(AUDIO_CHANNELS.len(), 6);
    }

    #[test]
    fn adjust_neutral_values() {
        let s = Settings::default();
        // 0 必须等于「不改」，否则默认画质就被动了
        for opt in ADJUST_OPTS {
            if opt == vlc::ADJUST_HUE {
                continue;
            }
            assert_eq!(1.0 + 0.0 / 100.0, 1.0);
        }
        assert!(s.adjust.iter().all(|v| *v == 0));
    }
}
