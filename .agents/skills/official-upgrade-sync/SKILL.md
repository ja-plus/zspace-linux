---
name: official-upgrade-sync
description: 官方发布新版极空间客户端时，拉取官方安装包、解包对比、审计并迁移 background.js 锚点补丁、重建并验收 deb。用户说升级到新版、官方出新版本、同步官方包、检查更新时使用；只打当前版本或只改播放器时不用。
---

# 官方版本升级同步

把「官方发新版」做成可重复的六步：**查版本 → 拉包解包 → 对照 → 锚点审计 → 重建 → 验收**。
核心风险不是下载，而是 `native/patches/patch_app.py` 里 29 处写死的锚点会随官方压缩产物漂移。

## 何时用 / 何时不用

用：用户说「官方出 2.47 了」「升级到新版」「同步官方包」「看看有没有新版本」「拉官方包对比一下」。

不用：只改播放器、只改挂载/同步、只是重打当前版本（那些走 `AGENTS.md` §1/§2）。

## 铁律

1. **先 `.new` 后切换**。新载荷永远先解到 `native/work/app/extracted.new`，审计通过再 `mv` 交换；绝不就地覆盖 `extracted`。
2. **下载超过 100 MB 先问用户**。官方 exe 约 321 MB。
3. **打包不能并发**，且必须跳出沙箱并清掉 rm 包装：
   `env -u BASH_ENV -u 'BASH_FUNC_rm%%' -u 'BASH_FUNC_unlink%%' -u 'BASH_FUNC_rmdir%%' bash -c '…'`
4. **脚本返回 0 ≠ 可用**。必须同时满足：审计 0 缺失、自检全 PASS、解包比对 SHA 一致。
5. 不把 `*.exe` / `*.7z` / `*.deb` / 第三方二进制提交进 git。

## 0. 开工必读

- `AGENTS.md`（口径与红线）
- `.agents/memory.md` 末尾（上一轮产物与坑）
- `.agents/sources.md`（官方接口、各运行时版本与 SHA）
- `native/patches/patch_app.py` 的补丁表与 `LEGACY`

## 1. 查版本

```bash
curl -s "http://upgrade.zenithspace.net/upgrade_server/v2/check_upgrade?_l=zh_cn&app_id=APP_ZSPACE_DESKTOP_WIN&app_version=V0.0.0&plat=app&channel=zspace&skip_app_sync_upgrade=1&webagent=v2" \
  | python3 -c 'import json,sys; d=json.load(sys.stdin)["data"]; [print(k,"=",d[k]) for k in ("app_version","download_url","package_size","update_time")]; print("---\n"+d["version_content"])'
```

判定：`data.app_version` 去掉开头 `V` 后与 `.agents/sources.md` §5 最后一行比较。相同就停，别重复劳动。

拿到新版本后**只追加**：`sources.md` §5 版本表加一行（版本 / 发布时间 / 本地是否有包）。

## 2. 拉包

```bash
mkdir -p native/work/downloads
curl -L --fail -o native/work/downloads/zspace_windows_<版本>_<时间戳>.exe "<download_url>"
stat -c%s native/work/downloads/*.exe     # 必须等于 package_size
```

**不要改文件名**，版本号与时间戳靠文件名解析。`native/work/` 已 gitignore。

## 3. 解包到 `.new`

```bash
cd native/work/downloads
7z x -y -o. zspace_windows_<版本>_<时间戳>.exe '$PLUGINSDIR/app-64.7z'
7z x -y -oapp '$PLUGINSDIR/app-64.7z'

APP=native/work/app/extracted.new
rm -rf "$APP" && mkdir -p "$APP"
npx --yes @electron/asar extract app/resources/app.asar "$APP"
cp -a app/resources/app.asar.unpacked/. "$APP"/       # 合并 unpacked（uzplayer/icons/dialog 等）
chmod -R u+rwX "$APP"                                  # asar 解包常带 0600，构建脚本会 chmod a+rX
```

要点：

- `app/` 里还有 Windows 的 `极空间.exe`、`*.dll`、`*.pak`、`icudtl.dat` —— 只需要 `resources/app.asar{,.unpacked}`。
- 如新包结构变化（没有 `app-64.7z`），先在 `7z l` 里找 electron-builder 的产物名，再调整；结构变了要写进 memory。

## 4. 对照旧载荷

```bash
OLD=native/work/app/extracted
diff <(python3 -c 'import json;print(json.load(open("'$OLD'/package.json"))["version"])') \
     <(python3 -c 'import json;print(json.load(open("'$APP'/package.json"))["version"])')
ls "$OLD/node_modules" > /tmp/nm.old; ls "$APP/node_modules" > /tmp/nm.new; diff /tmp/nm.old /tmp/nm.new | head -40
du -sh "$OLD"/{background.js,node_modules,uzplayer,sdk,bin,dialog,static} 2>/dev/null
du -sh "$APP"/{background.js,node_modules,uzplayer,sdk,bin,dialog,static} 2>/dev/null
```

关注点：

- `package.json.version` 必须等于接口返回的版本（构建时用 `--version` 传它）。
- `background.js` 体积/结构变化越大，锚点漂移越多。
- `uzplayer/`、`sdk/`、`bin/`（ZSpaceSync / ZSpaceMount）、`dialog/`、`static/` 是否有新增/改名。
- 官方 Electron 版本：看 `app/version` 或 `app/*.pak` 同级的 `version` 文件；与 `native/work/electron/dist/version` 比对。

## 5. 锚点审计（最关键，先做完再动手）

```bash
cd /home/japlus/code/zspace-linux
APP=native/work/app/extracted.new python3 - <<'PY'
import importlib.util, os
app = os.environ.get('APP', 'native/work/app/extracted')
spec = importlib.util.spec_from_file_location('pa', 'native/patches/patch_app.py')
m = importlib.util.module_from_spec(spec); spec.loader.exec_module(m)
src = open(os.path.join(app, 'background.js'), encoding='utf-8').read()
groups = ['PLAYER_PATCHES','SYNC_PATCHES','MOUNT_PATCHES','TRAY_PATCHES',
          'KEEP_LOGIN_PATCHES','FONT_PATCHES','NOTICE_PATCHES','UPGRADE_PATCHES']
bad = []
for g in groups:
    for name, old, new in getattr(m, g):
        if new in src:
            state = 'already'
        elif g == 'FONT_PATCHES' and 'zs-fontfix.js' in src:
            state = 'already(font, 锚点被 notice 改写)'
        else:
            n = src.count(old)
            state = 'ok' if n == 1 else 'MISSING' if n == 0 else 'MULTI x%d' % n
        if 'MISSING' in state or 'MULTI' in state:
            bad.append('%s/%s: %s' % (g, name, state))
        print('%-18s %-24s %s' % (g, name, state))
print('\n需要处理:', len(bad))
for b in bad: print(' -', b)
raise SystemExit(1 if bad else 0)
PY
```

判读：

- 全新官方包应全是 `ok`（=`old` 命中 1 次）或 `already`（载荷来自已打过补丁的目录）。
- `MISSING`：官方改了那段逻辑或压缩串变了 → 去新 `background.js` 里搜相邻语义找**唯一**新锚点，改 `patch_app.py`。
- `MULTI xN`：锚点不再唯一 → 加长锚点到唯一，或改成"带上下文"的替换。
- 旧补丁文本（线上已发过的版本）要进 `LEGACY`，否则对旧 `extracted` 目录原地升级时会重复插入。
- `font-unify` 显示 `already(font …)` 是预期：notice 补丁改写了它的锚点，**不要**当成缺失。

自检兜底映射（构建脚本里已经有，缺锚点会 FAIL）：A16 dll、A17/A18 播放器、A20/A22 同步、A23–A27 挂载、A30–A32 字体、A33–A35 笔记窗、A46–A48 开源提示、A49–A50 关闭更新检查。改完锚点后如果新增了独立功能，顺手加一条 `expect A5x`。

## 6. 原生组件与耦合面复核

- **Electron 运行时**：官方版本变了就换 `native/work/electron/dist` 为同版本 Linux 包
  （`electron-v<ver>-linux-x64.zip`），否则原生模块 ABI 对不上。
- **node_modules 预编译**：`strip_win32_bindings()` 会删 Windows `.node`；确认 `sqlite3`、`@lwahonen/ffi-napi` 有 linux x64 prebuild（自检 A45 会实际 require 一次）。
- **`native/libzrpc`**：登录 / 直连 / 同步都走它。官方改了握手、加密或帧格式时，我们的 `libzrpc.so` 要跟着改。
- **`native/player`**：启动参数、TCP 帧协议、上下行消息字段以官方 `background.js` 与实跑日志为准；`PATCH-SPEC.md` 的 6 处锚点要能重新对上。
- **mount / sync**：`bin/ZSpaceSync`、`bin/ZSpaceMount` 的 fork 版本变了，就改 `scripts/fetch_syncthing.sh` / `fetch_rclone.sh` 的版本与 SHA，并同步 `.agents/sources.md`。
- **设备端 UI（不在载荷里）**：设置面板、更新弹窗、字体注入点都由 NAS 前端决定。升级后必须复核：
  - `UPGRADE_PATCHES` 拦截的 `check_upgrade` URL 与 `app_id` 是否仍被设备页使用
    （看 `~/.config/zspace/clientConsole.txt` 里是否出现 `check_upgrade`）；
  - `zs-open-source-notice.js` 的文案正则是否还能命中面板/关于页；
  - `zs-fontfix.js` 的注入点（`web-contents-created` + `dom-ready`）是否还在。

## 7. 切换载荷并打补丁

```bash
cd /home/japlus/code/zspace-linux
mv native/work/app/extracted native/work/app/extracted.old-<旧版本>
mv native/work/app/extracted.new native/work/app/extracted
python3 native/patches/patch_app.py native/work/app/extracted | tee /tmp/patch.log
```

看 `patch.log`：应全部 `patched`/`already`，没有 `WARNING: anchor not found`。`Text file busy` 说明 dev 版 syncthing 还在跑，先 `pkill -x syncthing`。

回滚：`mv extracted extracted.broken && mv extracted.old-<旧版本> extracted`。

## 8. 构建与产物核对

```bash
ls build/*.deb | sort -V | tail -3          # 取最大 rev + 1
pgrep -f "^bash scripts/build_native_deb.sh"
env -u BASH_ENV -u 'BASH_FUNC_rm%%' -u 'BASH_FUNC_unlink%%' -u 'BASH_FUNC_rmdir%%' \
    bash -c 'bash scripts/build_native_deb.sh --version <新版本> --rev <N>'
```

- 一定显式传 `--version`：脚本默认值写死在 `2.46.2026101501`。
- 产物约 108–120 MB；`结论：全部检查通过` 才算过。
- 解包复核：

```bash
D=build/com.zspace.native.spark_<版本>+native.<N>-1_amd64.deb
rm -rf /tmp/verify && dpkg-deb -x "$D" /tmp/verify
node --check /tmp/verify/opt/durapps/com.zspace.native.spark/files/app/background.js
sha256sum /tmp/verify/opt/durapps/com.zspace.native.spark/files/app/uzplayer/zspace-player \
          native/player/target/release/zspace-player
grep -c 'official app update check suppressed' /tmp/verify/opt/durapps/com.zspace.native.spark/files/app/background.js
```

## 9. 安装与真机验收

```bash
pkexec env DEBIAN_FRONTEND=noninteractive apt-get install -y "$PWD/build/<deb>"
dpkg-query -W -f='${Version} ${Status}\n' com.zspace.native.spark
dpkg -V com.zspace.native.spark
```

**装完必须完全退出客户端再启动**。验收清单：

1. 登录 / 自动登录保持
2. 局域网直连（顶部是「同局域网连接」而不是「外网连接」）
3. 播放：起播、切码流、切字幕、切音轨、连续 seek
4. 挂载盘可读写
5. 同步状态正常
6. 托盘菜单（登录态 / 退出）与笔记窗
7. 设置面板：无红点、无「发现新版本」、版本行显示「此版本为开源实现，不随官方版本更新」
8. 主日志无 `[font] inject failed` / `[notice] inject failed` / `[upgrade] hook failed`

## 10. 收尾

- `.agents/memory.md` 追加一节：背景、根因/决定、证据、产物路径 + 大小 + SHA256、未做项。
- `.agents/sources.md` §5 追加新版本行；运行时版本变了同步改 §6–§9。
- 只提交源码改动（`native/patches/`、`scripts/`、文档），不提交载荷与包。

## 常见失败对照

| 现象 | 原因 | 处理 |
|---|---|---|
| 包只有 68 KB | 退化成假载荷 | 确认 `native/work/electron/dist` 与 `app/extracted` 都在 |
| `WARNING: anchor not found` | 官方压缩串变了 | 按 §5 找新锚点，改 `patch_app.py` |
| 自检 A19 失败 | asar 解包带 0600 | 构建脚本会 `chmod a+rX`；若仍失败看是否新目录 |
| 自检 A45 失败 | 新包 prebuild 不匹配 | 补对应 napi 版本的 linux x64 prebuild |
| `Text file busy` | syncthing 在跑 | `pkill -x syncthing` 后重跑补丁 |
| `safe-bin/rm: 权限不够` | 沙箱 / BASH_ENV 包装 | 跳出沙箱并 `env -u BASH_ENV -u 'BASH_FUNC_rm%%' …` |
| 包能装但功能少 | 只看了脚本返回 0 | 回到 §5 审计与 §8 解包比对 |
