// Runs the real Peerly window Feishu functions against a small DOM substitute and loopback HTTP; no Feishu service or credentials.
const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const http = require('node:http');
const path = require('node:path');
const sourcePath = process.env.PROJECTS_JS || path.join(__dirname, '..', 'src', 'daemon', 'gui', 'projects.js');
const source = fs.readFileSync(sourcePath, 'utf8');
const sharedPath = path.join(__dirname, '..', 'src', 'daemon', 'gui', 'feishu.js');
const sharedSource = fs.readFileSync(sharedPath, 'utf8');
const requestSource = source.slice(source.indexOf('async function request('), source.indexOf('async function authenticate('));
const adapterStart = source.indexOf('let feishuView;');
const adapterEnd = source.indexOf('\nsettingsNav.addEventListener(', adapterStart);
assert.ok(adapterStart >= 0 && adapterEnd > adapterStart, 'feishu adapter source markers');
const adapterSource = source.slice(adapterStart, adapterEnd);
const view = (state, id, ready = false) => ({state, id, ready, bound: state !== 'disconnected', message: '', qr_svg: null});
async function fixture(t, initial) {
  const pending = [], waiting = [];
  const server = http.createServer(async (req, res) => {
    let raw = ''; for await (const b of req) raw += b;
    const item = {path: req.url, action: JSON.parse(raw), headers: req.headers,
      reply: (body, status = 200) => {res.writeHead(status, {'Content-Type': status === 200 ? 'application/json' : 'text/plain'}); res.end(status === 200 ? JSON.stringify(body) : body);}};
    if (waiting.length) waiting.shift()(item); else pending.push(item);
  });
  await new Promise(r => server.listen(0, '127.0.0.1', r));
  t.after(() => new Promise(r => {server.closeAllConnections(); server.close(r);}));
  const elements = new Map();
  function makeNode() {
    const classes = new Set();
    return {
      hidden: false,
      disabled: false,
      textContent: '',
      classList: {
        toggle(name, force) {
          if (force) classes.add(name); else classes.delete(name);
        },
      },
      setAttribute(k, v) { this[k] = v; },
      removeAttribute(k) { delete this[k]; },
      querySelectorAll() {
        return ['begin', 'cancel', 'test', 'confirm', 'callback_upgrade', 'callback_test', 'disconnect']
          .map(a => $('#notification-' + a));
      },
    };
  }
  function $(selector) {
    if (!elements.has(selector)) elements.set(selector, makeNode());
    return elements.get(selector);
  }
  const projectPane = {hidden: true};
  const settingsPane = {hidden: false};
  const feishuEntry = $('#channel-feishu-action');
  const notificationDetail = $('#notification-detail');
  const ctx = vm.createContext({
    $, csrf: 'fake-csrf', projectPane, settingsPane, activeSettingsTab: 'notifications', feishuEntry, notificationDetail,
    document: {hidden: false},
    fetch: (p, options) => fetch(`http://127.0.0.1:${server.address().port}${p}`, options),
    AbortController, setTimeout, clearTimeout, btoa,
    authenticate: async () => {},
  });
  vm.runInContext(sharedSource, ctx, {filename: sharedPath});
  vm.runInContext(requestSource + adapterSource, ctx, {filename: sourcePath});
  const next = () => pending.length ? Promise.resolve(pending.shift()) : new Promise(r => waiting.push(r));
  const refresh = () => vm.runInContext('feishu.refresh()', ctx);
  const click = action => vm.runInContext(`notificationAction(${JSON.stringify(action)})`, ctx);
  if (initial) {
    const loading = refresh();
    const status = await next();
    status.reply(initial);
    await loading;
  }
  return { $, next, refresh, click };
}
test('control: a completed test HTTP action does not mark ready before confirmation', async t => {
  const f = await fixture(t, view('bound', null));
  const click = f.click('test');
  const req = await f.next();
  assert.deepEqual(req.action, {action: 'test', id: null});
  assert.equal(req.path, '/feishu'); assert.equal(req.headers['x-csrf-token'], 'fake-csrf');
  assert.equal(f.$('#notification-test').disabled, true);
  req.reply(view('testing', 'new')); await click;
  assert.equal(f.$('#notification-test').disabled, false);
  assert.equal(f.$('#notification-confirm').hidden, true);
  assert.ok(!f.$('#notification-state').textContent.startsWith('通知就绪'));
});
test('retesting an enabled binding does not ask the person to enable notifications again', async t => {
  const f = await fixture(t, view('ready', 'old', true));
  const click = f.click('test');
  const request = await f.next();
  request.reply({
    ...view('test_sent', 'new', true),
    message: '飞书已接受测试卡。确认本人实际收到后，点击下方按钮启用通知。',
  });
  await click;
  assert.equal(f.$('#notification-confirm').hidden, true);
  assert.match(f.$('#notification-state').textContent, /测试卡已发送.*仍已启用/);
  assert.doesNotMatch(f.$('#notification-state').textContent, /点击下方按钮/);
});
test('a late ready status cannot overwrite a completed disconnect', async t => {
  const f = await fixture(t, view('ready', 'old', true));
  const refresh = f.refresh(); const stale = await f.next();
  const click = f.click('disconnect'); const req = await f.next();
  req.reply(view('disconnected', null)); await click;
  assert.equal(f.$('#notification-binding-status').textContent, '未连接');
  stale.reply(view('ready', 'old', true)); await refresh;
  assert.equal(f.$('#notification-binding-status').textContent, '未连接', 'late pre-disconnect status must not display ready or restore old binding controls');
});
test('a late test_sent status cannot expose confirmation after a failed retry', async t => {
  const f = await fixture(t, view('test_sent', 'old'));
  const refresh = f.refresh(); const stale = await f.next();
  const click = f.click('test'); const req = await f.next();
  req.reply({...view('failed', 'new'), message: '飞书未接受请求（错误码 230006，HTTP 200）'}); await click;
  assert.equal(f.$('#notification-confirm').hidden, true);
  stale.reply(view('test_sent', 'old')); await refresh;
  assert.equal(f.$('#notification-confirm').hidden, true, 'late old test result must not offer confirmation after the current test failed');
  const nextRefresh = f.refresh(); const nextStatus = await f.next();
  assert.equal(nextStatus.action.id, 'new');
  nextStatus.reply(view('failed', 'new')); await nextRefresh;
});
test('control: backend HTTP rejection is shown and cannot display ready', async t => {
  const f = await fixture(t, view('failed', 'new'));
  const click = f.click('confirm'); const req = await f.next();
  req.reply('连接状态已更新，请刷新后重试', 400); await click;
  assert.equal(f.$('#notification-detail-error').textContent, '连接状态已更新，请刷新后重试');
  assert.equal(f.$('#notification-confirm').disabled, false);
  assert.ok(!f.$('#notification-state').textContent.startsWith('通知就绪'));
});

test('a newer status wins when polling responses finish out of order', async t => {
  const f = await fixture(t, view('testing', 'new'));
  const first = f.refresh(); const older = await f.next();
  const second = f.refresh(); const newer = await f.next();
  newer.reply({...view('failed', 'new'), message: '当前测试未被飞书接受'}); await second;
  older.reply(view('test_sent', 'old')); await first;
  assert.equal(f.$('#notification-confirm').hidden, true);
  assert.ok(f.$('#notification-state').textContent.includes('当前测试未被飞书接受'));
  const nextRefresh = f.refresh(); const nextStatus = await f.next();
  assert.equal(nextStatus.action.id, 'new', 'an old response cannot restore an obsolete attempt id');
  nextStatus.reply(view('failed', 'new')); await nextRefresh;
});

test('an obsolete status error does not override a newer successful action', async t => {
  const f = await fixture(t, view('ready', 'old', true));
  const refresh = f.refresh(); const older = await f.next();
  const action = f.click('disconnect'); const current = await f.next();
  current.reply(view('disconnected', null)); await action;
  older.reply('旧状态请求失败', 400);
  await assert.doesNotReject(refresh, 'a superseded status error must not fail the current refresh');
  assert.equal(f.$('#notification-detail-error').textContent, '');
  assert.equal(f.$('#notification-binding-status').textContent, '未连接');
});

test('polling does not run while an action is in flight and resumes afterward', async t => {
  const f = await fixture(t, view('bound', 'old'));
  const action = f.click('test'); const current = await f.next();
  await f.refresh();
  current.reply(view('testing', 'new')); await action;
  const refresh = f.refresh(); const after = await f.next();
  assert.deepEqual(after.action, {action: 'status', id: 'new'});
  after.reply(view('test_sent', 'new')); await refresh;
  assert.equal(f.$('#notification-confirm').hidden, false);
});

// A current failure still reaches the ordinary page error handler.
test('the current status error is not swallowed', async t => {
  const f = await fixture(t);
  const refresh = f.refresh(); const current = await f.next();
  current.reply('当前状态请求失败', 400);
  await assert.rejects(refresh, /当前状态请求失败/);
});
