// Run with: node --test native/test/tray-click.test.js
const assert = require('node:assert/strict');
const {execFileSync} = require('node:child_process');
const {EventEmitter} = require('node:events');
const path = require('node:path');
const {test} = require('node:test');

// Exercise the handler emitted by the patcher, not a copy of its logic.
const patcher = path.join(__dirname, '../patches/patch_app.py');
const hooks = JSON.parse(execFileSync('python3', ['-I', '-c', `
import json, runpy, sys
patcher = runpy.run_path(sys.argv[1])
print(json.dumps({name: replacement for name, _, replacement in patcher['TRAY_PATCHES']}))
`, patcher]));
const register = new Function('require', 'process', 'setTimeout', 'clearTimeout', 'i', 'a', 'global', 'c', `
  let o, ${hooks['tray-show-position']};
  ${hooks['tray-linux-doubleclick']};
`);

function setup() {
  let cursor = {x: 2000, y: 1412};
  let nextId = 0;
  const timers = new Map();
  const actions = [];
  const tray = new EventEmitter();
  const win = {
    visible: false,
    isVisible() { return this.visible; },
    hide() { this.visible = false; actions.push('hide'); },
  };
  const state = {user: {token: 'signed-in'}, nas: {nasId: 'test'}};
  const subject = {
    tray,
    getTrayPopupPosition: anchor => anchor,
    createPopupWindow(show, anchor) {
      this.trayMsgWindow = win;
      win.visible = show;
      actions.push(['create', anchor]);
    },
    showMainWindow() { actions.push('main'); },
  };
  register.call(subject, name => {
    assert.equal(name, './zs-tray-position.js');
    return {
      captureAnchor: () => cursor,
      showPopup(window, bounds) { window.visible = true; actions.push(['show', bounds]); },
    };
  }, {platform: 'linux'}, (fn, delay) => {
    assert.equal(delay, 400);
    timers.set(++nextId, fn);
    return nextId;
  }, id => timers.delete(id), {screen: {}}, {a: {state}}, {sessionStorage: {allowSync: true}},
  () => subject.showMainWindow());
  return {
    actions, state,
    click: () => tray.emit('click'),
    move: point => { cursor = point; },
    replaceTray: () => { subject.tray = new EventEmitter(); },
    flush() {
      for (const [id, fn] of timers) {
        timers.delete(id);
        fn();
      }
    },
  };
}

test('first show and reopen each use their own click location, before any cursor movement', () => {
  const app = setup();
  const second = {x: 2080, y: 1412};
  app.click();
  app.move({x: 50, y: 50});
  app.flush();
  app.click();
  app.flush();
  app.move(second);
  app.click();
  app.move({x: 60, y: 60});
  app.flush();
  assert.deepEqual(app.actions, [['create', {x: 2000, y: 1412}], 'hide', ['show', second]]);
});

test('double click cancels the single-click popup and opens the main window once', () => {
  const app = setup();
  app.click();
  app.click();
  app.flush();
  assert.deepEqual(app.actions, ['main']);
});

test('signed-out click still opens the main window', () => {
  const app = setup();
  app.state.user.token = '';
  app.click();
  app.flush();
  assert.deepEqual(app.actions, ['main']);
});

test('a delayed click on a replaced tray is discarded', () => {
  const app = setup();
  app.click();
  app.replaceTray();
  app.flush();
  assert.deepEqual(app.actions, []);
});
