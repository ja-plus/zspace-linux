/* 统一中文/西文字体栈（渲染进程注入，由 background.js 在每个 webContents 的
 * dom-ready 阶段执行）。
 *
 * 现象：页面上大量中文是宋体/思源宋体那种衬线体，同一个界面里字型不统一。
 *
 * 根因（2026-11-22 复现确认）：
 *   · NAS 页面把根节点的字体栈写成了**全角逗号**：
 *       <div id="app" style='font-family: "Microsoft YaHei，Arial，Verdana，sans-serif";'>
 *     Chromium 把整串当成一个字体名，必然找不到；
 *   · 机器上装了 winfonts（Arial / Times New Roman 这些**没有中文字形**的字体），
 *     字体栈里的 Arial、Helvetica 一类都能命中，于是中文只能走"缺字回退"；
 *     fontconfig 按"与 Times 相似"排序，中文就落到了思源宋体（衬线）。
 *   Windows 上 Arial 自带中文回退、也不存在这套 winfonts，所以官方没暴露。
 *
 * 做法：
 *   1. 声明一个**只覆盖中文字形**的族 `ZS-CJK`（unicode-range 排除私用区
 *      U+E000-F8FF，图标字体不受影响），字面用系统里的思源黑体；
 *   2. 把它**前插**到每个元素的字体栈最前面：中文一律走黑体，
 *      拉丁字母、等宽、图标仍然用元素原本指定的字体；
 *   3. 西文同理：再声明一个只覆盖西文字形的族 ZS-LATIN，命中衬线族
 *      （Times/Georgia/serif…）或根本没有字体栈时前插；等宽族放行；
 *   4. 顺手把带全角逗号的 inline font-family 改写掉（原来的修法保留）。
 *
 * 注意：`@font-face` 直接复用 "Times New Roman" 这类**已安装族名**在 Chromium
 * 里不生效（实测），所以必须是"新族名 + 前插"，不能覆盖同名族。
 */
(function () {
  if (window.__zsFontFix) return;
  window.__zsFontFix = 1;

  // 顺序与官方 Windows 客户端一致（页面本来就想用微软雅黑），后面依次是
  // 各发行版常见的黑体，最后才是通用 sans-serif —— 保证任何机器都落到无衬线。
  var CANON = '"Microsoft YaHei","Noto Sans CJK SC","Source Han Sans SC",' +
              '"Source Han Sans CN","PingFang SC",Arial,"Helvetica Neue",' +
              'Helvetica,sans-serif';
  var BROKEN = /，/; // 全角逗号：整串被当成一个字体名的标志
  // 中文字形区段（不含 U+E000-F8FF 私用区，否则会抢掉图标字体的字形）
  var CJK_RANGE = 'U+2E80-2EFF,U+3000-303F,U+3400-4DBF,U+4E00-9FFF,U+F900-FAFF,U+FF00-FFEF';
  // 拉丁/西文：同样只覆盖西文字形区段，避免动到图标（私用区）
  var LATIN_RANGE = 'U+0020-007E,U+00A0-024F,U+02B0-02FF,U+2000-206F,U+20A0-20CF';
  // 等宽字体单独放行：代码/日志要保留等宽，不能被换成 Arial
  var MONO_FAMILY = /mono|Consolas|Menlo|Courier|Monaco|Terminal|等宽/i;
  var hits = 0;
  var fixed = 0;

  function injectFace() {
    if (document.getElementById('zs-cjk-face')) return;
    var st = document.createElement('style');
    st.id = 'zs-cjk-face';
    st.textContent =
      '@font-face{font-family:ZS-CJK;' +
      'src:local("SourceHanSansSC-Regular"),local("Source Han Sans SC"),' +
      'local("思源黑体"),local("NotoSansCJKsc-Regular"),' +
      'local("Noto Sans CJK SC"),local("SourceHanSansCN-Regular"),' +
      'local("Source Han Sans CN");unicode-range:' + CJK_RANGE + '}' +
      // 西文兜底：只要命中的是衬线族（Times/Georgia/serif…）或者根本没有字体栈，
      // 就把西文换成无衬线。Arial 本身在 winfonts 里有，命中它没问题。
      '@font-face{font-family:ZS-LATIN;' +
      'src:local("Arial"),local("Liberation Sans"),local("DejaVu Sans"),' +
      'local("Nimbus Sans"),local("Helvetica");unicode-range:' + LATIN_RANGE + '}';
    (document.head || document.documentElement).appendChild(st);
  }

  function fixInline(el) {
    var ff = el.style && el.style.fontFamily;
    if (!ff || !BROKEN.test(ff)) return false;
    el.style.setProperty('font-family', CANON, 'important');
    hits++;
    return true;
  }

  // 把 ZS-CJK 前插到元素自己的字体栈前面。
  // 只处理"字体栈里没有中文字族"的元素：已经有微软雅黑/思源黑体的不用动，
  // 否则会平白多出几万个 inline style。
  function fixGlyphs(el) {
    if (!el || el.nodeType !== 1) return;
    // 不能用"处理过"的标记来判断：Vue 重新渲染时会把 inline style 覆盖回去，
    // 标记还在、样式已经没了，于是又变回衬线（实测踩过）。
    // 直接看当前 inline 值，不是我们设的就再修一次。
    if ((el.style && el.style.fontFamily || '').indexOf('ZS-LATIN') === 0) return;
    var tag = el.tagName;
    if (tag === 'SCRIPT' || tag === 'STYLE' || tag === 'NOSCRIPT') return;
    var cs;
    try { cs = getComputedStyle(el); } catch (e) { return; }
    var ff = cs.fontFamily || '';
    if (MONO_FAMILY.test(ff)) return;              // 等宽放行（代码/日志）
    // 图标字体放行：按**字体族**判断，不看 class ——
    // 有的图标字体用连字（ASCII 的 "home" 画成房子），改了族就成字母了；
    // 但 class 里带 icon 的普通文字仍要修，所以不能按 class 放行。
    if (/element-icons|iconfont|icon-?font|material\s*icons|fontawesome|glyphicon/i.test(ff)) return;
    // 西文一律无衬线，中文一律黑体。不按"猜这个族会不会落到衬线"来做，
    // 因为实测过：winfonts 里的 Arial/Times 都没有中文字形，而 fontconfig
    // 又会按"与 Times 相似"把中文配到思源宋体——从 CSS 上根本看不出来。
    // 直接前插两个只覆盖字形区段的族最稳：图标（私用区）和等宽不受影响。
    el.style.setProperty('font-family', 'ZS-LATIN,ZS-CJK,' + (ff || 'sans-serif'), 'important');
    fixed++;
  }

  function deepSweep(tag) {
    var before = fixed;
    if (document.documentElement) sweep(document.documentElement, true);
    console.log('[font] @' + tag + ' 修了 ' + (fixed - before) + ' 个元素（累计 ' + fixed + '）');
  }

  function sweep(root, deep) {
    // 11 = DOCUMENT_FRAGMENT_NODE（ShadowRoot），必须放行，
    // 否则 web component 里的文字永远扫不到（踩过：递归进去立刻 return）
    if (!root || (root.nodeType !== 1 && root.nodeType !== 11)) return;
    fixInline(root);
    if (deep) fixGlyphs(root);
    var list;
    try { list = root.querySelectorAll('*'); } catch (e) { return; }
    for (var i = 0; i < list.length; i++) {
      var el = list[i];
      fixInline(el);
      if (deep) fixGlyphs(el);
      // web component 的字样式在 shadow root 里，querySelectorAll 穿不过去
      if (deep && el.shadowRoot) sweep(el.shadowRoot, true);
    }
    if (deep && root.shadowRoot && root.shadowRoot !== root) sweep(root.shadowRoot, true);
  }

  function boot() {
    injectFace();
    var html = document.documentElement;
    if (html) {
      var cur = html.style.fontFamily || '';
      if (cur.indexOf('Microsoft YaHei') < 0) {
        html.style.setProperty('font-family', CANON, 'important');
      }
      sweep(html, false);
    }
    // 首屏扫描要遍历所有元素取 computed style，等差不多挂完再跑
    setTimeout(function () { deepSweep('400ms'); }, 400);
    setTimeout(function () { deepSweep('1.5s'); }, 1500);
    for (var k = 1; k <= 5; k++) {
      (function (t) { setTimeout(function () { deepSweep(t); }, t); })(1500 + k * 1600);
    }
    // 兜底：Vue 路由切换/列表重排会不断把样式写回去。
    // 因为"是否已处理"是看当前 inline 值，已经修过的元素只做一次字符串比较，
    // 不取 computed style，所以全量扫描很便宜。
    var fast = setInterval(function () { deepSweep('tick'); }, 2000);
    setTimeout(function () {
      clearInterval(fast);
      setInterval(function () { deepSweep('slow'); }, 10000);
    }, 60000);
    console.log('[font] unified ' + hits + ' inline stack(s)');
  }

  var pending = 0;
  try {
    new MutationObserver(function (muts) {
      for (var i = 0; i < muts.length; i++) {
        var m = muts[i];
        if (m.type === 'attributes') { fixInline(m.target); fixGlyphs(m.target); continue; }
        for (var j = 0; j < m.addedNodes.length; j++) sweep(m.addedNodes[j], true);
      }
      // 批量插入（Vue 一次渲染几百个节点）时别再同步跑一遍全量
      if (pending) return;
      pending = setTimeout(function () {
        pending = 0;
        sweep(document.documentElement, true);
      }, 500);
    }).observe(document.documentElement, {
      childList: true, subtree: true, attributes: true, attributeFilter: ['style']
    });
  } catch (e) { /* 观察失败只影响后插入的节点，首屏仍然修好 */ }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', boot);
  } else {
    boot();
  }
})();
