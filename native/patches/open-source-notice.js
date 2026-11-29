/* 写死「开源实现」更新提示（渲染进程注入；由 background.js 在每个 webContents
 * 的 dom-ready 阶段执行，与 zs-fontfix.js 共用同一注入点）。
 *
 * 现象：设置 → 关于 → 检查更新，点「检查更新」后设备端前端弹 Element UI 的
 *   $message toast：
 *     V2.46.2026101501 发布于2026-10-15
 *     已经是最新的版本了
 *   或（官方发布新版时）：
 *     你有新的版本可以进行升级
 *
 * 根因：这个「关于/更新」页面是 NAS 设备端 /home/ 的动态前端，弹窗文案来自
 *   设备端 i18n 字典 chunk（common_settings_update_already_up_to_date /
 *   common_settings_update_new_version_available），版本号由客户端 IPC
 *   getAppVersion 提供。开源版不随官方版本更新，这个「已是最新 / 有新版本」
 *   的提示会误导用户，需要写死成固定说明。
 *
 * 做法：设备端 i18n 字典无法在客户端持久改写（随设备固件更新覆盖），因此在
 *   渲染进程 DOM 层拦截：用 MutationObserver 监听 .el-message__content 等
 *   toast 文本节点，凡是出现更新检查相关的文案就替换成写死的开源提示；
 *   已存在节点先扫一遍。纯文本替换，不动 DOM 结构、不动其他文案。
 *
 * 幂等：window.__zsOpenSourceNotice 标记防止重复注入；文本替换后不再命中
 *   同一正则，重复扫描天然幂等。同源 iframe 递归注入（与 fontfix 一致）。
 */
(function () {
  if (window.__zsOpenSourceNotice) return;
  window.__zsOpenSourceNotice = 1;

  var NOTICE = '此版本为开源实现，不随官方版本更新';

  // 需要改写的设备端文案（zh_cn + en_us，含 Element UI toast 的完整/局部文本）
  var REPLACE = [
    /已经是最新的版本了/,
    /Already up to date\./i,
    /你有新的版本可以进行升级/,
    /A new version is available for update\./i
  ];

  function isTarget(text) {
    if (!text) return false;
    for (var i = 0; i < REPLACE.length; i++) {
      if (REPLACE[i].test(text)) return true;
    }
    return false;
  }

  function rewriteTextNode(node) {
    if (!node || node.nodeType !== 3) return false;
    var text = node.nodeValue || '';
    if (!isTarget(text)) return false;
    // 整条 toast 命中就整体替换；否则只替换命中的子串，保留版本行等其他内容。
    var replaced = text;
    for (var i = 0; i < REPLACE.length; i++) {
      replaced = replaced.replace(REPLACE[i], NOTICE);
    }
    node.nodeValue = replaced;
    return true;
  }

  // 扫描一个 document：优先处理 Element UI message 的内容节点，兜底扫全文。
  function scan(doc) {
    if (!doc || !doc.documentElement) return;
    var roots = doc.querySelectorAll(
      '.el-message__content, .el-message, [class*="message"]'
    );
    var seen = [];
    for (var i = 0; i < roots.length; i++) seen.push(roots[i]);
    // 去重后逐个处理
    var uniq = [];
    for (var j = 0; j < seen.length; j++) {
      if (uniq.indexOf(seen[j]) === -1) uniq.push(seen[j]);
    }
    uniq.forEach(walk);
    // 兜底：整个 body 的文本节点（toast 结构若变化仍能命中）
    walk(doc.body || doc.documentElement);

    function walk(el) {
      if (!el || !el.childNodes) return;
      var tw = doc.createTreeWalker(el, 4 /* SHOW_TEXT */, null, false);
      var n;
      while ((n = tw.nextNode())) rewriteTextNode(n);
    }
  }

  function install(win, doc) {
    if (!win || !doc || !doc.documentElement || doc.__zsNoticeInstalled) return;
    try {
      doc.__zsNoticeInstalled = 1;
    } catch (e) {
      return;
    }
    scan(doc);
    var obs = new win.MutationObserver(function (muts) {
      for (var i = 0; i < muts.length; i++) {
        var m = muts[i];
        if (m.type === 'childList') {
          for (var k = 0; k < m.addedNodes.length; k++) {
            var n = m.addedNodes[k];
            if (n.nodeType === 3) rewriteTextNode(n);
            else if (n.nodeType === 1) walkNode(n);
          }
        } else if (m.type === 'characterData') {
          rewriteTextNode(m.target);
        }
      }
    });
    try {
      obs.observe(doc.body || doc.documentElement, {
        childList: true,
        subtree: true,
        characterData: true
      });
    } catch (e) {}

    function walkNode(el) {
      if (!el || !el.childNodes) return;
      var tw = doc.createTreeWalker(el, 4 /* SHOW_TEXT */, null, false);
      var n;
      while ((n = tw.nextNode())) rewriteTextNode(n);
    }

    // 递归进入同源 iframe（关于页本身可能在子窗口/iframe 中）
    installFrames(win, doc);
    doc.addEventListener('load', function () {
      scan(doc);
      installFrames(win, doc);
    }, true);
  }

  function installFrames(win, doc) {
    var frames = doc.getElementsByTagName('iframe');
    for (var i = 0; i < frames.length; i++) {
      try {
        var fw = frames[i].contentWindow;
        var fd = frames[i].contentDocument;
        if (fw && fd) install(fw, fd);
      } catch (e) {}
    }
  }

  install(window, document);
  // 周期重扫：覆盖 MutationObserver 建立前就已存在的 toast、以及跨文档场景。
  setInterval(function () {
    scan(document);
    installFrames(window, document);
  }, 1500);
})();
