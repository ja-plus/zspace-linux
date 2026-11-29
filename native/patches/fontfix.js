/* 统一字体：系统字体优先（渲染进程注入，由 background.js 在每个 webContents 的
 * dom-ready 阶段执行）。
 *
 * 现象：页面上中英文混排出现衬线体，和 Windows 官方客户端不一致。
 *
 * 根因：
 *   · NAS 页面把根节点字体栈写成全角逗号：
 *       <div id="app" style='font-family: "Microsoft YaHei，Arial，Verdana，sans-serif";'>
 *     Chromium 把整串当成一个字体名，必然找不到；
 *   · 页面/UA 兜底字体里有 Arial、Times 这类字体：英文落到 Times（衬线），
 *     中文再按 fontconfig 的“相似”排序落到宋体，于是一个界面两种字型。
 *   · 2026-11-23 补充：记事本页本身是 iframe（frm_notebook），TinyMCE 编辑区
 *     又是里面的一层 about:blank iframe。executeJavaScript 只注入主 document，
 *     原来的扫描不进 iframe，所以编辑区里的 h1 / 14pt 仍是衬线体。
 *
 * 做法（2026-11-22 改为系统字体优先，不再硬编码具体字体；11-23 支持 iframe）：
 *   1. 去掉 Arial / 微软雅黑 / 思源黑体的硬编码，也不再劫持 @font-face；
 *      统一用 CSS 标准族名 `system-ui`，让 Chromium 走 fontconfig，
 *      完全遵从系统/桌面环境设置的字体（本机 deepin 99-deepin.conf → 思源黑体）；
 *   2. 把 `system-ui,sans-serif` 前插到每个元素的字体栈最前面：
 *      页面写死的 Times/Arial 自动让位给系统字体；
 *   3. 等宽（mono/Consolas/...）与图标字体放行，它们跟随系统 mono 设置；
 *   4. 带全角逗号的 inline font-family 就地改写成系统字体栈；
 *   5. 前插幂等：先剥掉已有的 system-ui/sans-serif 前缀再拼，
 *      避免每轮扫描把 computed 栈反复拼接导致字体栈无限变长（实测曾累积 20+ 次）；
 *   6. 对主 document 及所有可访问的 iframe 递归执行同一套逻辑，
 *      并监听 iframe load + 周期重扫，覆盖 TinyMCE 动态创建的编辑 iframe。
 */
(function () {
  if (window.__zsFontFix) return;
  window.__zsFontFix = 1;

  // 系统字体优先：system-ui 走 fontconfig，遵从系统设置；sans-serif 仅作兜底。
  // 不再出现 Microsoft YaHei / 思源黑体等具体字体名；页面里的 Arial 会被剥掉。
  var SYSTEM_STACK = 'system-ui,sans-serif';
  var BROKEN = /，/; // 全角逗号：整串被当成一个字体名的标志
  var MONO_FAMILY = /mono|Consolas|Menlo|Courier|Monaco|Terminal|等宽/i;
  var ICON_FAMILY = /element-icons|iconfont|icon-?font|material\s*icons|fontawesome|glyphicon|zspacefont/i;
  // 从页面原有栈里剥掉的项：我们自己前插过的前缀（含旧版遗留 ZS-CJK/ZS-LATIN）
  // 和明确不要的 Arial。system-ui 已经在最前面，这些留着只会污染栈。
  var DROP = /^\s*(system-ui|sans-serif|ZS-LATIN|ZS-CJK|Arial)\s*$/i;

  function install(win, doc) {
    if (!win || !doc || !doc.documentElement || doc.__zsFontFixInstalled) return;
    try {
      doc.__zsFontFixInstalled = 1;
      win.__zsFontFix = 1;
    } catch (e) {
      return;
    }

    var hits = 0;
    var fixed = 0;

    function stripOwn(ff) {
      if (!ff) return '';
      var parts = String(ff).split(',');
      var kept = [];
      for (var i = 0; i < parts.length; i++) {
        if (!DROP.test(parts[i])) kept.push(parts[i].replace(/^\s+|\s+$/g, ''));
      }
      return kept.join(',');
    }

    // 全角逗号的 inline 栈整串失效：直接换成系统字体栈
    function fixInline(el) {
      var ff = el.style && el.style.fontFamily;
      if (!ff || !BROKEN.test(ff)) return false;
      el.style.setProperty('font-family', SYSTEM_STACK, 'important');
      hits++;
      return true;
    }

    // 把系统字体栈前插到元素字体栈最前面（幂等）
    function fixGlyphs(el) {
      if (!el || el.nodeType !== 1) return;
      // 已经是我们设的值就跳过；Vue 重渲染覆盖后会重新进来修。
      if (((el.style && el.style.fontFamily) || '').indexOf('system-ui') === 0) return;
      var tag = el.tagName;
      if (tag === 'SCRIPT' || tag === 'STYLE' || tag === 'NOSCRIPT') return;
      var cs;
      try { cs = win.getComputedStyle(el); } catch (e) { return; }
      var ff = cs.fontFamily || '';
      if (MONO_FAMILY.test(ff)) return;          // 等宽跟随系统 mono 设置
      if (ICON_FAMILY.test(ff)) return;          // 图标字体不能被改成文字
      var rest = stripOwn(ff);
      el.style.setProperty('font-family', SYSTEM_STACK + (rest ? ',' + rest : ''), 'important');
      fixed++;
    }

    function sweep(root, deep) {
      // 11 = DOCUMENT_FRAGMENT_NODE（ShadowRoot），必须放行
      if (!root || (root.nodeType !== 1 && root.nodeType !== 11)) return;
      fixInline(root);
      if (deep) fixGlyphs(root);
      var list;
      try { list = root.querySelectorAll('*'); } catch (e) { return; }
      for (var i = 0; i < list.length; i++) {
        var el = list[i];
        fixInline(el);
        if (deep) fixGlyphs(el);
        if (deep && el.shadowRoot) sweep(el.shadowRoot, true);
      }
      if (deep && root.shadowRoot && root.shadowRoot !== root) sweep(root.shadowRoot, true);
    }

    function deepSweep(tag) {
      if (!doc.documentElement) return;
      var before = fixed;
      sweep(doc.documentElement, true);
      console.log('[font] @' + tag + ' 修了 ' + (fixed - before) + ' 个元素（累计 ' + fixed + '）');
    }

    // 同源 iframe 递归安装：记事本页和 TinyMCE 编辑区都在这里。
    // 跨域 iframe 的 contentDocument 会抛 SecurityError，直接跳过。
    function installFrames() {
      var frames;
      try { frames = doc.querySelectorAll('iframe,frame'); } catch (e) { return; }
      for (var i = 0; i < frames.length; i++) {
        (function (frame) {
          try {
            var fw = frame.contentWindow;
            var fd = frame.contentDocument || (fw && fw.document);
            if (!fw || !fd) return;
            // 编辑 iframe 会重建 document，load 时再装一次（document 上有幂等标记）。
            if (!frame.__zsFontFrameBound) {
              frame.__zsFontFrameBound = 1;
              frame.addEventListener('load', function () {
                var f = this;
                try {
                  install(f.contentWindow, f.contentDocument ||
                    (f.contentWindow && f.contentWindow.document));
                } catch (x) { /* 跨域或已销毁 */ }
              }, true);
            }
            install(fw, fd);
          } catch (x) { /* 跨域或已销毁 */ }
        })(frames[i]);
      }
    }

    function boot() {
      var html = doc.documentElement;
      if (html) {
        var cur = html.style.fontFamily || '';
        if (cur.indexOf('system-ui') !== 0) {
          html.style.setProperty('font-family', SYSTEM_STACK, 'important');
        }
        sweep(html, false);
      }
      installFrames();
      setTimeout(function () { deepSweep('400ms'); installFrames(); }, 400);
      setTimeout(function () { deepSweep('1.5s'); installFrames(); }, 1500);
      for (var k = 1; k <= 5; k++) {
        (function (t) {
          setTimeout(function () { deepSweep(t); installFrames(); }, t);
        })(1500 + k * 1600);
      }
      // Vue 路由切换/列表重排会覆盖 inline style；已修元素只做一次字符串比较，很便宜。
      var fast = setInterval(function () { deepSweep('tick'); installFrames(); }, 2000);
      setTimeout(function () {
        clearInterval(fast);
        setInterval(function () { deepSweep('slow'); installFrames(); }, 10000);
      }, 60000);
      console.log('[font] system-ui first, ' + hits + ' inline stack(s) fixed');
    }

    var pending = 0;
    try {
      new win.MutationObserver(function (muts) {
        for (var i = 0; i < muts.length; i++) {
          var m = muts[i];
          if (m.type === 'attributes') { fixInline(m.target); fixGlyphs(m.target); continue; }
          for (var j = 0; j < m.addedNodes.length; j++) sweep(m.addedNodes[j], true);
        }
        installFrames();
        if (pending) return;
        pending = setTimeout(function () {
          pending = 0;
          if (doc.documentElement) sweep(doc.documentElement, true);
          installFrames();
        }, 500);
      }).observe(doc.documentElement, {
        childList: true, subtree: true, attributes: true, attributeFilter: ['style']
      });
    } catch (e) { /* 观察失败只影响后插入的节点，首屏仍然修好 */ }

    if (doc.readyState === 'loading') {
      doc.addEventListener('DOMContentLoaded', boot);
    } else {
      boot();
    }
  }

  install(window, document);
})();
