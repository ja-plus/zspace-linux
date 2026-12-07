// Main process only. On X11, a StatusNotifier click arrives over D-Bus, not
// through a Chromium window. Electron's cursor API can still return the last
// input position cached by Chromium, and the tray event can report (0, 0).
const POPUP_SIZE = {width: 300, height: 418}; // DIP
const GAP = 4;
let x11;

function queryX11Pointer() {
  if (!process.env.DISPLAY || process.env.XDG_SESSION_TYPE === 'wayland') return;
  if (x11 === null) return;
  try {
    x11 ??= require('@lwahonen/ffi-napi').Library('libX11.so.6', {
      XOpenDisplay: ['pointer', ['string']],
      XDefaultRootWindow: ['ulong', ['pointer']],
      XQueryPointer: ['int', ['pointer', 'ulong', ...Array(7).fill('pointer')]],
      XCloseDisplay: ['int', ['pointer']],
    });
    const display = x11.XOpenDisplay(process.env.DISPLAY);
    if (display.isNull()) return;
    try {
      // Two Window IDs (unsigned long), four ints and one unsigned int.
      // Eight bytes per output parameter suffice on Linux amd64.
      const out = Array.from({length: 7}, () => Buffer.alloc(8));
      if (x11.XQueryPointer(display, x11.XDefaultRootWindow(display), ...out)) {
        return {x: out[2].readInt32LE(), y: out[3].readInt32LE()};
      }
    } finally {
      x11.XCloseDisplay(display);
    }
  } catch (error) {
    console.warn('[tray] X11 pointer query unavailable:', error.message);
    x11 = null;
  }
}

function captureAnchor(screen, queryPointer = queryX11Pointer) {
  const root = queryPointer();
  if (root) {
    for (const {nativeOrigin, scaleFactor, bounds} of screen.getAllDisplays()) {
      if (!nativeOrigin || !(scaleFactor > 0)) continue;
      const x = (root.x - nativeOrigin.x) / scaleFactor;
      const y = (root.y - nativeOrigin.y) / scaleFactor;
      if (x >= 0 && y >= 0 && x < bounds.width && y < bounds.height) {
        // Keep the point on this display even at its last physical pixel.
        return {x: bounds.x + Math.floor(x), y: bounds.y + Math.floor(y)};
      }
    }
  }
  return screen.getCursorScreenPoint();
}

function popupBounds(screen, anchor) {
  const {bounds, workArea: w} = anchor ? screen.getDisplayNearestPoint(anchor) : screen.getPrimaryDisplay();
  const {width, height} = POPUP_SIZE;
  const right = w.x + w.width, bottom = w.y + w.height;
  const p = anchor || {x: w.x + w.width / 2, y: bounds.y + bounds.height - 1};
  const edges = [
    ['bottom', bottom, bounds.y + bounds.height - bottom, p.y],
    ['top', w.y, w.y - bounds.y, p.y],
    ['right', right, bounds.x + bounds.width - right, p.x],
    ['left', w.x, w.x - bounds.x, p.x],
  ];
  // Prefer reserved edges (the dock's strut); if the dock auto-hides, infer
  // the edge from the click. Among reserved edges, select the nearest one.
  const reserved = edges.filter(([, , inset]) => inset > 0);
  const edge = (reserved.length ? reserved : edges).reduce((best, current) =>
    Math.abs(current[1] - current[3]) < Math.abs(best[1] - best[3]) ? current : best
  )[0];
  // An expanded tray can put its icons inside the work area. In that case
  // open inward from the clicked icon, not over it at the dock edge.
  const clearance = 16;
  const x = edge === 'left' ? Math.max(w.x + GAP, p.x + clearance) :
    edge === 'right' ? Math.min(right - width - GAP, p.x - width - clearance) : p.x - width / 2;
  const y = edge === 'top' ? Math.max(w.y + GAP, p.y + clearance) :
    edge === 'bottom' ? Math.min(bottom - height - GAP, p.y - height - clearance) : p.y - height / 2;
  const fit = (value, start, length, size) => {
    const end = start + length - size;
    if (end < start + 2 * GAP) return Math.round((start + Math.max(start, end)) / 2);
    return Math.round(Math.max(start + GAP, Math.min(end - GAP, value)));
  };
  return {x: fit(x, w.x, w.width, width), y: fit(y, w.y, w.height, height), width, height};
}

function showPopup(win, bounds) {
  win.setBounds(bounds);
  win.show();
  // KWin may ignore the move while mapping a previously hidden window.
  // Retry only on the same window, and don't move it if it already arrived.
  setTimeout(() => {
    if (win.isDestroyed() || !win.isVisible()) return;
    const actual = win.getBounds();
    if (actual.x !== bounds.x || actual.y !== bounds.y) win.setBounds(bounds);
  }, 50);
}

module.exports = {captureAnchor, popupBounds, showPopup};
