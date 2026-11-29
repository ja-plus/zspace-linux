#!/bin/bash
# 极空间 Linux 原生版启动器
# 与 Wine 版 run.sh 的区别：不做 WINEPREFIX / 字体修正 / wineserver 处理，
# 也不加 --disable-gpu-compositing（那是 wined3d 的补丁，原生 Chromium 不需要）。
set -uo pipefail

HERE="$(cd "$(dirname "$(readlink -f "$0")")" && pwd)"
# run.sh 自己就在 files/ 里：electron/ 与 app/ 是它的同级目录。
FILES="$HERE"
ELECTRON_DIR="$FILES/electron"
APP_DIR="$FILES/app"
ELECTRON_BIN="${ZSPACE_ELECTRON:-$ELECTRON_DIR/electron}"

die() { echo "zspace-native: $*" >&2; exit 1; }

[ -x "$ELECTRON_BIN" ] || die "找不到可执行的 Electron 运行时：$ELECTRON_BIN"
[ -f "$APP_DIR/package.json" ] || die "应用目录不完整（缺 package.json）：$APP_DIR"

# Electron 的 resourcesPath 会用来解析应用名；包内已建好 resources/app 软链接，
# 这里只在缺失时兜底（普通用户对 /opt 无写权限，失败不致命）。
[ -e "$ELECTRON_DIR/resources/app" ] || ln -sfn "$APP_DIR" "$ELECTRON_DIR/resources/app" 2>/dev/null || true

# 部分环境无法启用 Chromium setuid sandbox；本包刻意不提供 4755 的 chrome-sandbox。
export ELECTRON_DISABLE_SANDBOX=1

# 这些变量会让 Electron 退化成纯 Node，直接崩在启动阶段。
unset NODE_OPTIONS ELECTRON_RUN_AS_NODE ELECTRON_NO_ATTACH_CONSOLE NODE_PATH

# 桌面代理工具会注入 http(s)_proxy，应用自身的 127.0.0.1 服务会被代理掉。
unset http_proxy https_proxy all_proxy HTTP_PROXY HTTPS_PROXY ALL_PROXY
export no_proxy="localhost,127.0.0.1,::1,10.0.0.0/8,172.16.0.0/12,192.168.0.0/16"
export NO_PROXY="$no_proxy"

# 以“打包应用”的方式启动：不要把 APP_DIR 当参数传给 electron。
#
# 官方主进程把 process.argv.length > 1 当作“从文件管理器右键上传文件”，会做两件事：
#   1) 把 argv[1] 记进 ContextUploaderItems.txt（日志 `Add file from context:…/app`）；
#   2) 把 Vuex 持久化切成只读（日志 `Set store as read only when context upload`）。
# 第 2 条会让所有个人设置都不落盘 —— 悬浮窗「隐藏悬浮窗」、同步图标、主题、挂载缓存等
# 重启即丢（vuex.json 一直停在旧值）。
#
# 包内已有 `electron/resources/app -> ../../app` 软链接，Electron 不带参数启动时会
# 自己加载它（实测 app.getAppPath() 指向 resources/app，process.argv 只剩二进制），
# 与 Windows/macOS 打包版的运行形态一致。软链接缺失时才回退成显式传目录。
# 调试时显式开：ZSPACE_NATIVE_ARGS="--remote-debugging-port=9222" run.sh
# （带任何额外参数都会重新触发上面的只读分支，只影响当次调试。）
# shellcheck disable=SC2086
if [ -f "$ELECTRON_DIR/resources/app/package.json" ]; then
    exec "$ELECTRON_BIN" ${ZSPACE_NATIVE_ARGS:-} "$@"
fi
exec "$ELECTRON_BIN" "$APP_DIR" ${ZSPACE_NATIVE_ARGS:-} "$@"
