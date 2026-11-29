# zspace-linux

极空间私有云的 **Linux 原生客户端**：不依赖 Wine，用官方 Electron 载荷
+ 自研 RPC 桥 + 自研原生播放器，打成符合星火规范的 deb。

> **AI 生成 / AI 维护**：本仓库的代码、补丁、脚本和文档由 AI Agent 在人的决策下写成，
> 依据、证据和与官方 Windows 版的差异见下方「声明」一节。

> 这是从 [zspace-wine](https://github.com/ja-plus/zspace-wine) 拆出来的独立仓库。
> **提交历史完整保留**：最早几个提交属于 Wine 打包阶段（那部分代码没有随仓库带过来），
> 之后才转入 Linux 原生实现。
> 那边只管 **Wine 版打包**（把官方 Windows 客户端用 Wine 跑起来），
> 这边只管 **原生实现**，两者包名不同、可以同时安装。

---

## 声明：这是一个 AI 生成的项目

**仓库里自研的代码、补丁、脚本、文档和实测记录，全部由 AI Agent 在人的决策下写成。
人负责决定做什么、以什么为准、验收；Agent 负责实现、排错、自测、打包、留痕。**

这不是事后贴的标签，仓库本身就是按这个方式组织的，可以逐条查：

| 可查证的点 | 在哪 |
|---|---|
| 行为契约第一句就是「这个仓库优先由 AI Agent 维护。人负责做决定，Agent 负责执行、自检和留痕」 | [AGENTS.md](AGENTS.md) |
| 跨会话记忆：140 多条按日期的决定、实测数据、产物 SHA256；新会话先读它再动手 | [.agents/memory.md](.agents/memory.md)（3000+ 行） |
| 提交信息统一为 `player:` / `app:` / `chore:` / `docs:`；改代码的提交都先跑对应测试与自检，产物记录带大小与 SHA256 | `git log` |
| 代码注释普遍写「为什么这么写」和契约来源，例如 `libzrpc` 标注契约来自 `REPORT-linux-native-re.md §2.1` | `native/` |
| 与官方逐项对照的结论都留成文档（Windows 版 UI 逐像素实测、播放器符号表、功能对照表） | [docs/](docs/) |

想验证也很直接：从 `.agents/memory.md` 里随便挑一条产物记录，比对 `build/` 下同名 deb
的 SHA256；或者看 `AGENTS.md`、`docs/WINDOWS-UI-MEASURED.md` 的写法——都是「结论 + 证据 + 复现命令」。

### 基于什么

| 来源 | 用途 |
|---|---|
| 官方 Windows 客户端 **V2.46.2026101501** | 解包官方 Electron 载荷（`app.asar`）作为客户端主体，打 Linux 补丁；界面不重写 |
| 官方 `libzrpc_x64.dll` | 只做行为还原（符号表 / 抓包 / 真实调用记录），`native/libzrpc/` 是 clean-room 的 Rust 重写 |
| 官方 `UZPlayer.exe` | 从符号表还原类结构与协议分支；`native/player/` 是全新实现，不复用 Qt / VLC 的 UI 代码 |
| [zspace-wine](https://github.com/ja-plus/zspace-wine) | 仓库从它拆出，最早几个提交属于 Wine 阶段 |
| 上游开源组件 | Electron 33.3.1、mpv v0.40（libplacebo 6.338）、rclone 1.70.2、syncthing 1.27.7、libvlc（回退后端） |

## 和原版 Windows 版的区别

客户端主体还是官方的，但 Windows 专有的落地方式全部换成了 Linux 原生实现——
不是「同一个程序换个壳打包」。

| 环节 | 官方 Windows 版 | 本仓库 |
|---|---|---|
| 运行时 | 官方 Electron（Windows 构建） | Electron 33.3.1（Linux）+ 打过补丁的官方 `app.asar` |
| RPC / 发现 | `libzrpc.dll`（C++） | `libzrpc.so`（Rust clean-room）：UDP 5577 广播发现、本地反向代理、zrpl 隧道 |
| 播放器 | `UZPlayer.exe`（Qt6 Widgets + VLC 4 nightly） | `zspace-player`：Rust + x11rb/cairo 自绘 UI，解码交给 **mpv 0.40 子进程** |
| 挂载 | `ZSpaceMountMonitor.exe` + `rclone.exe` | `ZSpaceMountMonitor`（Rust）+ 上游 rclone 1.70.2 |
| 同步 | `ZSpaceSync.exe`（syncthing fork） | 上游 syncthing 1.27.7 同版本二进制 |
| 托盘菜单 | 右键 `popUpContextMenu` | Linux 的 StatusNotifier 不发 right-click，改用 `setContextMenu`，并随登录态重建 |
| 字体 | 系统字体栈 | `native/patches/fontfix.js` 逐元素前插无衬线族（含 shadow DOM），中文 / 西文统一 |
| 分发 | NSIS 安装包 | deb，装到 `/opt/durapps/com.zspace.native.spark`，打包时跑 A/B/C 三组自检 |

### 播放器：Rust 重写 + mpv

官方 `UZPlayer.exe` 是 Windows 的 Qt6 Widgets 程序，Linux 侧没有可复用的构建；
这里没有照搬 Qt 工具包，而是整体重写：X11 窗口和控件用 x11rb + cairo 自绘，
解码渲染默认交给 **mpv 0.40**，libvlc 保留为可回退后端（`ZSPACE_BACKEND=vlc`）。

选 mpv 不是偏好，是因为 VLC 在 Linux 上还原不了 Dolby Vision Profile 5
（官方 Windows 版靠随附的 `libplacebo_plugin.dll` 才行）。同一个 Netflix DV P5 片源、
同一帧实测：

| 引擎 | Dolby Vision P5 画面 |
|---|---|
| VLC 3（系统包） | 明显发绿 |
| VLC 4 + `:vout=libplacebo`（gl 后端） | 仍发绿，libplacebo 日志只有 `(unknown shader)` |
| VLC 4 + `:vout=libplacebo_vk`（Vulkan 后端） | 仍发绿 |
| **mpv 0.40 + `--vo=gpu-next`** | **颜色正常**（软解、VA-API 硬解都正常） |

VLC 4 里虽然有 `map_dovi_metadata` / `vlc_placebo_DoviMetadata` 这些符号，
但它的 libplacebo 输出没有把 dovi 元数据喂给 libplacebo，IPTPQc2 被当普通 YCbCr 解，
结果整体偏绿。mpv 是唯一实测能正确还原 Dolby Vision Profile 5 的路径，因此：

- mpv 以子进程运行，`--wid` 嵌进自绘窗口，控制走 JSON IPC（`--input-ipc-server`）；
- 随包带 mpv 二进制 + 它独有的 143 个依赖库（约 6.4 MB），其余走系统 ffmpeg / libplacebo；
- libvlc 后端的代码完整保留，设 `ZSPACE_BACKEND=vlc` 可切回（默认仍是 mpv）。

## 架构

一句话：**官方 Electron 外壳 + 三个自研原生件**。界面和业务逻辑沿用官方 `app.asar`，
凡是 Windows 专有的落地方式（RPC 桥、播放器、挂载 / 同步进程）都换成 Linux 实现。

```text
Electron 33.3.1（Linux 原生运行时）
├── 官方 app.asar（V2.46.2026101501）← native/patches/patch_app.py 打补丁
│   ├── background.js   主进程：业务逻辑 + 播放器 / 同步 / 挂载调度
│   └── 渲染进程        Vue 界面，HTTP 请求发往本地代理
├── ffi-napi → app/sdk/libzrpc.so（Rust）
│   ├── discovery   UDP 5577 广播发现 NAS（AES-256-GCM）
│   ├── crypto      MT19937(4728423) 派生 key / iv
│   ├── proxy       127.0.0.1:<port> → NAS HTTPS 反向代理
│   └── relay       zrpl 强制隧道
└── spawn 子进程
    ├── app/uzplayer/zspace-player（Rust + x11rb/cairo，默认 mpv 后端）
    ├── app/bin/syncthing（同步线）
    └── app/bin/ZSpaceMountMonitor → ZSpaceMount（rclone，挂载线）
```

### 请求怎么走

1. **启动**：`/usr/bin/com.zspace.native.spark` → `files/run.sh` → Electron → 官方
   `background.js`；补丁把 `libzrpc.dll` 的加载换成 `libzrpc.so`。
2. **登录 / 文件列表**：渲染进程请求 `127.0.0.1:<local_port>`，由 `libzrpc.so` 反向代理到
   NAS HTTPS；局域网设备发现走 UDP 5577 广播。
3. **播放**：主进程 spawn `uzplayer/zspace-player`，播放器**反向连接**主进程的 TCP 端口；
   下行帧为 `len=<base64 长度>{<base64(JSON)>`，上行为裸 JSON
   （见 `native/player/src/protocol.rs`）。
4. **握手顺序**：主进程先发 `100/0`（cookie / apiHost），播放器回 `5/2` 要播放列表，
   之后按官方的 `5/x`、`6/1`、`7/1`、`11/2` 等分支通信。
5. **画面**：mpv 子进程用 `--wid` 嵌入播放器自绘的 X11 窗口，控制走 `--input-ipc-server`；
   设置页的兼容 / HDR / 杜比三档通过 libplacebo 参数区分，设 `ZSPACE_BACKEND=vlc` 可整体切回 libvlc。
6. **挂载 / 同步**：`ZSpaceMountMonitor` 写 rclone.conf（`type=webdav`，指向本地代理端口）
   并拉起 rclone；`syncthing` 走 REST + `X-API-Key`，端口被占时探测空闲端口并改写 config.xml。

### 打包链路

`native/work/`（Electron 运行时 + 解包应用 + 上游二进制）+
`packaging-native/`（control / desktop / 启动器 / postrm / 图标）→
`scripts/build_native_deb.sh` → `build/*.deb`。
脚本按 A（包结构）、B（脚本与 control）、C（星火红线）三组自检，任何一项不过就不留产物。

## 组成

| 目录 / 脚本 | 作用 |
|---|---|
| `native/work/` | 载荷工作区：`electron/dist`（Electron 运行时）、`app/extracted`（官方 app.asar 解包 + Linux 补丁）。**不进 git** |
| `native/libzrpc/` | 替代官方 `libzrpc.dll` 的 Linux 实现（Rust 动态库） |
| `native/player/` | 播放器 `zspace-player`：**Rust + cairo 自绘 UI**，**mpv 后端**（随包 mpv + libplacebo 渲染，Dolby Vision / HDR 必需），libvlc 保留为可回退后端（`ZSPACE_BACKEND=vlc`），顶替官方 `UZPlayer.exe`；命令行、TCP 帧协议、上下行消息与原版对齐 |
| `native/mount/` | 挂载线（mountV2）的 monitor，配合 rclone 挂云盘 |
| `native/sync/` | 同步线，配合 syncthing |
| `native/proto/` `native/patches/` `native/test/` | 协议样本、官方文件补丁、联调脚本 |
| `packaging-native/` | deb 静态素材：control / desktop / 启动器 / postinst / postrm / 图标 |
| `scripts/build_native_deb.sh` | 打 deb + 全套自检 |
| `scripts/play_native.sh` | 不装包，直接用原生播放器播当前视频（走 VA-API 硬解） |
| `docs/` | 播放器协议对照、官方实现结构、Windows 版 UI 实测基线 |
| `.agents/memory.md` | 跨会话记忆：做过的决定、产物记录、踩过的坑 |

## 快速开始

```bash
# 1) 拉依赖（不进 git 的上游二进制）
scripts/fetch_rclone.sh        # rclone 1.70.2
scripts/fetch_syncthing.sh     # syncthing 1.27.7
scripts/fetch_zspace_cli.sh    # 官方 Agent Toolkit 的 zspace-cli（只用不提交）

# 2) 打 deb（载荷缺失时用假载荷，只验结构）
scripts/build_native_deb.sh --rev 1

# 3) 装
sudo dpkg -i build/com.zspace.native.spark_2.46.2026101501+native.1-1_amd64.deb
```

`build_native_deb.sh` 自带体检：包结构、desktop 名、启动器、依赖、图标、
无 setuid、启动器清理代理变量……**任何一项不过都不会留下可用产物**。

## 和 Wine 版的关系

Wine 版在独立仓库：[zspace-wine](https://github.com/ja-plus/zspace-wine)。

| | 本仓库 | [zspace-wine](https://github.com/ja-plus/zspace-wine) |
|---|---|---|
| 包名 | `com.zspace.native.spark` | `com.zspace.spark` |
| 运行时 | Electron（Linux 原生） | deepin-wine / wine |
| 播放器 | `zspace-player`（Rust + mpv / libplacebo） | 官方 `UZPlayer.exe` |
| 安装目录 | `/opt/durapps/com.zspace.native.spark` | `/opt/durapps/com.zspace.spark` |

两者可以并存安装，互不影响。

## 当前状态（native.127）

- 客户端主体：登录、文件列表、上传下载、挂载、同步均已接通
- 播放器：控制栏 / 弹层 / 设置面板按 Windows 版**真机逐像素实测**重排
  （见 `docs/WINDOWS-UI-MEASURED.md`）；小弹层（倍速 / 清晰度 / 音轨 / 字幕）
  高度按条目数自适应、底边贴控制栏，内容过多时上限 360px 并滚动
- 未完成：画面调节、字幕样式面板、在线字幕搜索、直播、360、小窗

## 想继续开发？直接向 AI 许愿

这个仓库就是按「AI 能接手」设计的：`AGENTS.md` 是行为契约，`.agents/memory.md`
是跨会话记忆，`docs/` 里是和官方逐项对照的实测基线。所以不用先把两万多行代码读完：

1. 把仓库交给任意编码 Agent（Trae / Claude Code / Codex 等），让它先读
   `AGENTS.md` 和 `.agents/memory.md`；
2. 用自然语言说清三件事：**想要什么、怎么算做对、不能碰什么**；
3. Agent 按仓库纪律实现 → 跑单测 / 端到端自测 / deb 自检 → 把结论和产物 SHA256
   追加进 `.agents/memory.md`。

许愿示例：

> 播放器加一个「画面旋转 90°」，位置对齐 Windows 版设置面板。
> 验收：点一次转 90°、再点回 0°；`cargo test --release` 全过；不要动 `native/libzrpc/`。

写得越像验收标准，交付越稳。「优化一下播放器」这种没有判据的愿望，
通常只会换来一堆来回改的 diff。

## 免责

本仓库是**个人自用**构建：改动了官方二进制与配置，不投稿星火商店，
也不得公开分发。官方用户协议可能不允许再分发，公开发布前请自行确认授权。
