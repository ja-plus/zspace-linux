// Run with: node --test native/test/tray-position.test.js
const assert = require('node:assert/strict');
const {test} = require('node:test');
const {captureAnchor, popupBounds, showPopup} = require('../patches/tray-position.js');

const rect = (x, y, width, height) => ({x, y, width, height});
const primary = {
  nativeOrigin: {x: 0, y: 0}, scaleFactor: 1.5,
  bounds: rect(0, 0, 2560, 1440), workArea: rect(0, 0, 2560, 1386),
};
const secondary = {
  nativeOrigin: {x: -1920, y: 0}, scaleFactor: 1,
  bounds: rect(-1920, 0, 1920, 1080), workArea: rect(-1920, 48, 1920, 1032),
};
const stale = {x: 1843, y: 258};
const contains = (d, p) => p.x >= d.bounds.x && p.x < d.bounds.x + d.bounds.width &&
  p.y >= d.bounds.y && p.y < d.bounds.y + d.bounds.height;
const mockScreen = (displays = [primary, secondary]) => ({
  getAllDisplays: () => displays,
  getCursorScreenPoint: () => stale,
  getPrimaryDisplay: () => displays[0],
  getDisplayNearestPoint: (p) => displays.find(d => contains(d, p)) ?? displays[0],
});

test('fresh X11 click wins over cached Electron point and is scaled only once', () => {
  const screen = mockScreen();
  const anchor = captureAnchor(screen, () => ({x: 3195, y: 2119}));
  assert.deepEqual(anchor, {x: 2130, y: 1412});
  assert.deepEqual(popupBounds(screen, anchor), rect(1980, 964, 300, 418));
  assert.deepEqual(captureAnchor(screen, () => ({x:3839, y:2159})), {x:2559, y:1439});
});

test('converts a mixed-scale screen using the native and DIP origins', () => {
  const monitor = {...secondary, nativeOrigin: {x: -2880, y: 84}, scaleFactor: 1.5};
  const screen = mockScreen([primary, monitor]);
  const anchor = captureAnchor(screen, () => ({x: -2340, y: 105}));
  assert.deepEqual(anchor, {x: -1560, y: 14});
  assert.deepEqual(popupBounds(screen, anchor), rect(-1710, 52, 300, 418));
});

test('falls back to Electron when X11 is unavailable or point is outside all displays', () => {
  const screen = mockScreen();
  assert.deepEqual(captureAnchor(screen, () => undefined), stale);
  assert.deepEqual(captureAnchor(screen, () => ({x: 9000, y: 300})), stale);
});

test('bottom dock clamps horizontally at either end and clears expanded tray icons', () => {
  const screen = mockScreen();
  assert.deepEqual(popupBounds(screen, {x: 25, y: 1415}), rect(4, 964, 300, 418));
  assert.deepEqual(popupBounds(screen, {x: 2535, y: 1415}), rect(2256, 964, 300, 418));
  assert.deepEqual(popupBounds(screen, {x: 2100, y: 1300}), rect(1950, 866, 300, 418));
});

test('side docks preserve the click height and auto-hide uses the nearest edge', () => {
  const bounds = rect(0, 0, 1024, 800);
  const forArea = workArea => mockScreen([{bounds, workArea}]);
  assert.deepEqual(popupBounds(forArea(rect(52, 0, 972, 800)), {x: 22, y: 450}), rect(56, 241, 300, 418));
  assert.deepEqual(popupBounds(forArea(rect(0, 0, 972, 800)), {x: 999, y: 450}), rect(668, 241, 300, 418));
  assert.deepEqual(popupBounds(forArea(bounds), {x: 750, y: 12}), rect(600, 28, 300, 418));
});

test('preload uses a neutral point, not an earlier click or cached cursor', () => {
  assert.deepEqual(popupBounds(mockScreen()), rect(1130, 964, 300, 418));
});

test('maps after applying bounds, retries an ignored move once, and leaves hidden windows alone', async () => {
  const desired = rect(1980, 964, 300, 418);
  const calls = [];
  const win = {
    setBounds: value => calls.push(value),
    show: () => calls.push('show'),
    isVisible: () => true,
    isDestroyed: () => false,
    getBounds: () => rect(40, 100, 300, 418),
  };
  showPopup(win, desired);
  const hidden = {...win, isVisible: () => false};
  showPopup(hidden, desired);
  await new Promise(resolve => setTimeout(resolve, 80));
  assert.deepEqual(calls, [desired, 'show', desired, 'show', desired]);
});
