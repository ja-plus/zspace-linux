# 官方播放器功能还原对照（Windows / macOS）

> 来源：`uzplayer/UZPlayer.exe`（Qt6 Widgets + libVLC 4）里的 QSS 对象名、
> `:/resource/...` 图标清单、`*Popup::*` 符号，以及主进程 `background.js`
> 里已有的协议分支。**这是从二进制还原的清单，不是猜的。**

## 1. 底部控制栏（官方 `widgets/controlbar`）

| 官方控件 | 图标资源 | 协议 / 实现方式 | 我们现状 |
|---|---|---|---|
| `btnPlay` / `btnPause` | playWhite2x / pauseWhite2x | 本地引擎播放控制 | ✅ 控制栏按钮 + 空格 |
| `btnPreviousVideo` / `btnNext`（含 Disable 态） | previousVideoWhite2x / nextVideoWhite2x | `3/1` 切集 | ✅ 按钮 + 禁用态（无目标时灰显且点击无效） |
| `btnFastForward` / `btnRewind` | fastForward2x / rewind2x | 本地 seek ±10s | ✅ 控制栏 ±10s |
| `slider` + `sliderbtn` + `labPlayTime` | slider2x / sliderbtn2x | 本地 seek + 显示 | ✅ 颜色/粗细/滑块图均按 QSS 对齐；2ms 直读指针、拖动零 seek，首次移动暂停视频渲染、松手单次关键帧 seek 并续播，可切精确定位；seek 期间显示「正在加载…」 |
| `btnVolume` + `volumewidget`（滑杆）+ 静音 | volumeWhite2x / muteWhite2x | 本地音量 | ✅ 图标静音 + 可拖动滑杆 |
| `btnSpeed` | — | 本地 `rate` | ✅ 弹层 0.5/0.75/1.0/1.25/1.5/2.0x |
| `btnSubtitle` | subtitleWhite2x | `11/2` 选字幕；`10/x` 加字幕 | ✅ 弹层按 `12/2` 列表选（含关闭），头部三按钮已接通（2026-11-23） |
| `btnAudioTrack` | audioTrackWhite2x | `6/1` 选音轨 | ✅ 弹层列 libvlc 真实轨道名，选中发 `6/1` |
| `btnAudioChannel` | — | 本地引擎声道（立体声/左/右） | ✅ 设置页自动/立体声/双声道/4.0/5.1/7.1，mpv 与 VLC 均接通 |
| `btnEpisode` | episodesWhite2x | `12/1` 剧集列表 | ✅ 弹层列 `12/1` 列表，选中发 `3/1` |
| `btnFormat`（清晰度/码流） | blurayWhite2x | `7/1` 选码流 | ✅ 弹层列 `7/5` 码流，选中发 `7/1` |
| `btnFullScreen` / 退出全屏 | fullScreenWhite2x / exitFullScreenWhite2x | 本地窗口 | ✅ 控制栏按钮 + F 键 + 双击 |
| `btnSmallWindow` / 还原 | smallWindow2x / smallWindowReset2x | 本地窗口缩放 | ✅ `Ctrl+Shift+S` 小窗/还原 |
| `btnMore` | moreWhite2x | 打开 ConfigPopup | 🟡 设置面板含信息与手动 360°；分享、直播未做 |
| `IntroOutroFloating`（片头片尾跳转浮层） | IntroOutroFloating.png | `skip.start` / `skip.end` | ✅ 右下小卡片，带剩余秒数，点击 seek |

## 2. 弹层

| 官方弹层 | 内容 | 协议 | 我们现状 |
|---|---|---|---|
| `ConfigPopup`（设置面板） | 清晰度、音轨、字幕、解码方式、兼容模式、HDR、Dolby、倍速、音量、循环、睡眠定时、快捷键、信息、分享、画面调节 | 混合（`7/x`、`6/x`、`11/x` + 本地） | 🟡 720×490 两栏面板共 11 组：声道/图像/解码/解封装/HDR·杜比/个性化/快捷键开关/循环/定时/视频信息/手动 360°。mpv 的 HDR 三档使用不同色调映射/峰值检测/细节恢复参数并重开媒体；SDR 源不变。字幕样式在字幕弹层「调整」；分享、直播未做（2026-11-25） |
| `ConfigPopup` 画面调节 | 亮度/对比度/饱和度/色相 + 重置（`btnReset`） | 本地引擎滤镜 | ✅ mpv 用 `eq`/`hue`，VLC 用 `video_set_adjust_float`；−100..100 中点不变，支持点击/拖动/重置，像素回归已验证 |
| `ConfigPopup` 解码 | `硬解` / `软解`、`AVCodec` / `VLC` 解复用、兼容模式 | 本地引擎 | ✅ VLC 用 `:avcodec-hw=`/`:demux=avformat`；mpv 用 `hwdec`/`demuxer=lavf`，按当前进度重开媒体 |
| `VideoListPopup`（选集） | 剧集列表、升/降序、搜索、显示序号/文件名、片头片尾、连播策略（`After1/2/3/5 Ep`、`AfterCurrent`、`AllPlay`、随机/顺序/单集） | `12/1` 列表 + `3/1` 切集 | 🟡 列表/切集/升降序/序号与文件名显示/片头片尾预览与保存已做；连播策略真实生效；搜索未做 |
| `SubtitlePopup` | 添加本地（`10/1`）、添加 NAS（`10/2`）、在线搜索（`9/x`）、删除 | `10/x`、`9/x` | 🟡 三入口与 `9/1→9/2→9/3` 已接通；NAS/外挂字幕删除走 `9/4`，成功后刷新 `12/2`（2026-11-25） |
| `SubtitleSetPopup` | 字幕延迟、字号、位置、颜色 | `11/2` 带 `subtitle_setting` | 🟡 四个值可改并随 4/3 上报；VLC 4/mpv 字号与延迟实时生效，VLC 3 只有延迟；颜色/位置 VLC 侧仅保存（2026-11-23） |
| `SubtitleSearchPopup` | 搜索框 + 结果列表 + 下载 | `9/1`~`9/7` | ✅ 搜索框可输入，`9/1` 结果 → 点条目 `9/2` 文件列表 → 点文件 `9/3` 下载，下载后字幕列表更新（2026-11-23） |
| `LiveListPopup` | 直播分组/频道列表 | 直播协议（未实现） | ⬜ 未做 |

## 2.5 之前漏掉的功能（2026-11-18 从符号表补）

前面两张表是照 QSS 对象名和图标名整理的，**只覆盖「有控件的东西」**。
后来从 exe 里残留的 C++ 符号（Qt moc 元信息）扒出 14 个类 285 个方法，
发现下面这些功能一个都没记进去 —— 它们没有独立图标，所以之前看不见。
完整清单见 `PLAYER-INTERNALS.md`。

| 功能 | 符号证据 | 说明 | 我们现状 |
|---|---|---|---|
| 老板键 | `registerBossHotKey` | 一键隐藏窗口 | ✅ Alt+D；窗口隐藏时用全局 XGrabKey 恢复 |
| 预约定时 | `ScheduledTimerPopupCloseSlot` / `SettingSlot` / `PlaySlot`、`showScheduledTimerPopup` | 定时关闭/定时播放 | 🟡 睡眠定时与按集数连播已做；预约定时播放/关闭协议未取证 |
| PGS 图形字幕 | `TcpRecvDownloadPgsSubtitle`、`TcpRecvSwitchPgsSubtitle` | 蓝光字幕单独下载与切换 | ⬜ 缺协议证据 |
| 蓝光章节 | `BlurayListPopupSelectSlot`、`VBlurayListPlayVideo` | 章节列表播放 | ⬜ 缺协议证据 |
| 直播多码流 | `switchLiveStreamByIndex`、`liveReconnect`、`scheduleLiveReconnect` | 断流重连 + 切码流 | ⬜ 缺直播列表/重连协议 |
| 音量百分比提示 | `ShowVolumePercent` | 调音量时浮层显示 % | ✅ 居中音量百分比浮层 |
| 复制视频信息 | `CopyVideoInfo`、`TitleBarVideoInfo` | 复制编码/码率等信息 | ✅ Ctrl+I 信息面板 + X11 CLIPBOARD 复制 |
| 字幕继承 | `inheritSubtitles`、`incrementalUpdateSubtitles`、`SetRecordSubtitle` | 换集沿用字幕选择并记住 | ⬜ 缺主进程继承/哈希协议证据 |
| 清播放缓存 | `clearPlayerCache` | | ⬜ 引擎重建缓存会中断播放，官方缓存语义未取证，未做假开关 |
| 快捷键开关 | `ConfigSetShortcutEnableSlot` | 设置里能关掉快捷键 | ✅ 设置页开关；Alt+D 始终保留用于恢复隐藏窗口 |
| 窗口三态 | `Fullmized` / `Maximized` / `Normalmized` / `MinApp` | 全屏、最大化、还原是三个独立状态 | ✅ 全屏/最大化/小窗/缩放均接通 |
| 360 视角 | `ApplyVideo360Viewpoint`、`PlayerVideo360Changed` | | 🟡 mpv `v360` 手动投影、航向/俯仰/FOV 步进与拖动已做；自动识别缺协议标记 |
| 空闲隐藏 | `TimerHidectlTimeOut`、`TimerMouseClickTimeOut` | 鼠标空闲隐藏控制栏（已有类似逻辑） | ✅ 播放/暂停均按真实活动重置 3 秒计时 |
| 完整快捷键 | `KeyPressAltD` `CtrlEnter` `CtrlM` `CtrlX` `CtrlPlus/Minus` `PageUp/Down` `ShiftPlus/Minus` 等 15 个 | 见 `PLAYER-INTERNALS.md` | ✅ 设置页可查看；总开关可关闭（Alt+D 除外） |

## 3. 其它界面

| 官方 | 说明 | 我们现状 |
|---|---|---|
| `titlebar`（置顶 `pin`、信息 `info`、`360d`、最小化/最大化/关闭；mac 用 `mac/*.png`） | 自绘标题栏 | ⬜ 用系统标题栏 |
| `videoloading` / `errorshow` / `subnoserch` | 加载中、错误、字幕无结果 | 🟡 加载卡片 + 错误页已做；字幕无结果文案未做 |
| `playbegin`（开始播放引导）+ `guide`（鼠标操作提示） | 首次使用引导 | ⬜ 未做 |
| `widEnd` / `Eoftip`（播放结束：重播、下一集） | 结束页 | ✅ 暗底 + 重播/下一集（按 `12/1` 是否有下一集决定按钮） |
| `btnVideo360` / `ApplyVideo360Viewpoint` / `btnRestoreScreen` | 360° 全景（鼠标拖拽视角） | 🟡 mpv 手动 360° 投影/拖动/步进/重置已做；自动检测未做 |
| 视频信息面板（Format/Encode/BitRate/FrameRate/DataRate/Resolution/Size） | `btnInfo` | ✅ 真实引擎元数据 + 复制到系统剪贴板 |
| `btnShare` / `btnBluray` | 分享链接、蓝光码流标记 | ⬜ 缺分享/蓝光协议证据 |

## 4. 实施顺序（按"像不像官方"的收益排序）

1. **控制栏重排 + 全部按钮在位**（含 ±10s、快进快退、禁用态）——视觉骨架
2. **通用弹层菜单**，先接：倍速、音轨、字幕、清晰度、选集
3. **音量滑杆** + 静音
4. **更多面板**（循环、睡眠定时、信息、画面调节）
5. **片头片尾浮层**、结束页、加载/错误态
6. 小窗、360、直播、分享、蓝光标记

**当前进度（2026-11-25）**：控制栏、通用弹层、音量、设置面板、片头片尾、结束/加载/错误页、
窗口三态、老板键、信息复制、字幕删除、手动 360° 均已完成并通过自测。
mpv 成为默认后端（`gpu-next` + libplacebo），VLC 保留为回退。

**仍有明确证据缺口的项目**：自绘标题栏、首次引导、分享链接、直播列表/重连、
PGS 字幕、蓝光章节、字幕继承/哈希匹配、真清缓存语义、预约定时播放、自动 360° 识别。
这些项目不做假开关；需要官方协议字段或真实主进程日志后再接。

## 5. 样式基线（已对齐，2026-11-18）

素材来源：官方 `UZPlayer.exe`（V2.46.2026101501）里的 Qt 资源。
提取脚本 `native/player/tools/extract_uzplayer_assets.py`，
产物 `native/player/assets/`（`official.qss` 173 条规则 + 234 个原图）。

| 项 | 官方值 | QSS 出处 |
|---|---|---|
| 控制栏底色 | 黑色渐变叠 `#141620`（0% 透明 → 55% 黑 .6 → 100% 黑 .75） | `QWidget#widControl` |
| 主色 | `#425FFF` | `QSlider::sub-page:horizontal` |
| 进度轨道 | `rgba(255,255,255,0.15)` / 4px / 圆角 2 | `QSlider::groove:horizontal` |
| 未播放余量 | `rgba(228,228,228,0.15)` | `QSlider::add-page:horizontal` |
| 滑块 | `sliderbtn2x.png` | `:/resource/controlbar` |
| 倍速 | 文字胶囊 `rgba(255,255,255,0.15)` / 圆角 8 / 16px / padding 8 | `QPushButton#btnSpeed` |
| 清晰度 | 文字按钮 16px / padding 8 | `QPushButton#btnFormat` |
| 弹层项 | 16px / 选中 `rgba(130,149,255,0.12)` / 圆角 4 | 弹层 `QPushButton` |
| 按钮组分隔 | 1px `rgba(255,255,255,0.15)` | `QWidget#widButtons` |
| 弹层容器 | `rgba(0,0,0,0.85)` + 圆角 8 + 1px `rgba(179,193,205,0.15)` | `QWidget#widLiveBase` |
| 弹层标题栏 | 14px `rgba(255,255,255,0.55)` + 底边分隔线 + 右侧关闭叉 | `QWidget#widTitle` / `QLabel` / `btnClose` |
| 图标 | `controlbar/*.png`（80×80 2x，normal/Hover/Disable 三态） | `url(:/resource/...)` |

**拿不到、仍未对齐的**：

- 弹层的**窗口形状**：圆角画在图片内侧，窗口本身还是矩形（override-redirect
  没有 ARGB visual），四角外侧能看到一点底色。
- 按钮精确坐标与间距：由 Qt layout 计算，QSS 里没有。
- `popup/` 目录那一段的「数据块 ↔ 文件名」映射未校准
  （`popupClose2x.png` 提取出来是下箭头），弹层关闭叉暂用标题栏的
  `winClose2x.png`；做设置面板前要逐个核对这一段。
- `ConfigPopup` 两列设置面板的排版：已按 Windows 实测基线实现，部分组内细节仍非逐像素复刻。

**控制栏没有关闭按钮**：官方控制栏本来就没有，关闭走标题栏 / `q` / 关窗。
