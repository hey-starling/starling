// Exercise the shipped cloud editor against controllable RPC replies and a small DOM.
const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");
const path = require("node:path");
const sourcePath = process.env.GROK_JS || path.join(__dirname, "../src/daemon/gui/grok.js");
const source = fs.readFileSync(sourcePath, "utf8");
const receiver = (changes = {}) => ({
  id: "receiver-1", project: "reason", project_name: "Reason 开发",
  description: "原说明",
  webhook_url: "https://grok.example/webhook", has_webhook_secret: true,
  enabled: true, revision: "1", status: { pending_count: 2, last_wake_at: null },
  ...changes,
});
const dto = (items = [receiver()], extra = {}) => ({
  account: { person: "alice", team_id: "team", active: true, revision: "account-1" },
  receivers: items, mcp_url: "https://relay.example/mcp", ...extra,
});
const flush = () => new Promise((resolve) => setImmediate(resolve));

function fixture() {
  const requests = [], views = [];
  const context = vm.createContext({ TextEncoder, URL, Date, setTimeout, clearTimeout });
  vm.runInContext(source, context, { filename: sourcePath });
  context.call = (op, args) => new Promise((resolve, reject) => requests.push({ op, args, resolve, reject }));
  context.onView = (view, reason) => views.push({ view, reason });
  const client = vm.runInContext("createGrokProjects({call,onView})", context);
  async function load(value = dto()) {
    const promise = client.refresh();
    requests.at(-1).resolve(value);
    await promise;
  }
  return { client, requests, views, load, context };
}

test("cloud save targets grok management and retains the draft when the service rejects it", async () => {
  const f = fixture();
  await f.load();
  f.client.edit({ description: "新的项目说明", project_name: "新的项目名称", webhook_secret: "new-test-key" });
  const save = f.client.save();
  const request = f.requests.at(-1);
  assert.equal(request.op, "grok");
  assert.equal(request.args.action, "save");
  assert.equal(request.args.data.id, "receiver-1");
  assert.equal(request.args.data.revision, "1");
  assert.equal(request.args.data.project, "reason");
  assert.equal("repository" in request.args.data, false);
  assert.equal("workdir" in request.args.data, false);
  assert.equal(request.args.data.webhook_secret, "new-test-key");
  request.reject(Error("云端配置已更新，请重新打开当前页面后再试"));
  assert.equal(await save, false);
  const view = f.client.view();
  assert.equal(view.draft.description, "新的项目说明");
  assert.equal(view.draft.project_name, "新的项目名称");
  assert.equal(view.draft.webhook_secret, "new-test-key");
  assert.equal(view.message, "");
  assert.match(view.error, /云端配置已更新/);
});

test("successful save clears the submitted secret but preserves an edit typed before the reply", async () => {
  const f = fixture();
  await f.load();
  f.client.edit({ description: "提交的说明", webhook_secret: "replacement-test-key" });
  const save = f.client.save();
  f.client.edit({ description: "之后输入的说明" });
  f.requests.at(-1).resolve(dto([receiver({ description: "提交的说明", revision: "2" })]));
  assert.equal(await save, true);
  const view = f.client.view();
  assert.equal(view.draft.base.revision, "2");
  assert.equal(view.draft.description, "之后输入的说明");
  assert.equal(view.draft.webhook_secret, "");
  assert.equal(view.dirty, true);
});

test("loading and saving never start the configured native Bot", async () => {
  const f = fixture();
  await f.load();
  f.client.edit({ description: "更新说明" });
  const save = f.client.save();
  f.requests.at(-1).resolve(dto([receiver({ description: "更新说明", revision: "2" })]));
  await save;
  assert.deepEqual(f.requests.map((r) => r.args.action), ["list", "save"]);
  f.client.edit({ webhook_url: "https://another.example/webhook" });
  assert.equal(await f.client.test(), false);
  assert.equal(f.requests.length, 2, "test cannot use the old webhook behind an unsaved edit");
  assert.match(f.client.view().error, /先保存/);
});

test("HTTP webhook acceptance is never shown as a read or a completed reply", async () => {
  const f = fixture();
  await f.load();
  const testing = f.client.test();
  assert.equal(f.requests.at(-1).args.action, "test");
  f.requests.at(-1).resolve(dto([receiver({ status: { pending_count: 2, last_http_status: 200 } })], {
    test: { accepted: true, http_status: 200 },
  }));
  await testing;
  const view = f.client.view();
  assert.equal(view.receivers[0].status.pending_count, 2);
  assert.match(view.message, /接受唤醒请求/);
  assert.doesNotMatch(view.message, /已读取|已回复|接入完成/);
  const failure = f.client.test();
  f.requests.at(-1).resolve(dto(undefined, { test: { accepted: false, http_status: 401, message: "Webhook 拒绝认证" } }));
  await failure;
  assert.equal(f.client.view().message, "");
  assert.equal(f.client.view().error, "Webhook 拒绝认证");
});

test("a stale background result cannot restore a receiver after cancellation", async () => {
  const f = fixture();
  await f.load();
  const refresh = f.client.refresh();
  const old = f.requests.at(-1);
  const removal = f.client.remove();
  f.requests.at(-1).resolve(dto([]));
  await removal;
  old.resolve(dto());
  await refresh;
  assert.equal(f.client.view().receivers.length, 0);
  assert.equal(f.client.view().selected, null);
});

test("connection credentials are shown only after issuance and can be explicitly forgotten", async () => {
  const f = fixture();
  await f.load(dto([], { account: null }));
  assert.equal(f.client.view().credential, "");
  const enrolled = f.client.enroll();
  f.requests.at(-1).resolve(dto([], { credential: "one-time-fixture-credential" }));
  await enrolled;
  assert.equal(f.client.view().credential, "one-time-fixture-credential");
  f.client.forgetCredential();
  await f.load(dto([]));
  assert.equal(f.client.view().credential, "");
  const rotation = f.client.rotate();
  assert.equal(f.requests.at(-1).args.data.revision, "account-1");
  f.requests.at(-1).resolve(dto([], { credential: "new-one-time-credential" }));
  await rotation;
  assert.equal(f.client.view().credential, "new-one-time-credential");
});

test("enrollment of an existing inactive account includes its current revision", async () => {
  const f = fixture();
  await f.load(dto([], { account: { person: "alice", active: false, revision: "inactive-2" } }));
  const enrolled = f.client.enroll();
  assert.equal(f.requests.at(-1).args.data.revision, "inactive-2");
  f.requests.at(-1).resolve(dto([], { credential: "reactivated-test-credential" }));
  await enrolled;
  assert.equal(f.client.view().account.active, true);
});

test("a cloud change preserves the draft and blocks a stale overwrite", async () => {
  const f = fixture();
  await f.load();
  f.client.edit({ description: "未保存的草稿" });
  await f.load(dto([receiver({ revision: "2", description: "另一页的修改" })]));
  assert.equal(f.client.view().draft.description, "未保存的草稿");
  assert.equal(f.client.view().draft.conflict, true);
  const count = f.requests.length;
  assert.equal(await f.client.save(), false);
  assert.equal(f.requests.length, count);
});

test("changing the webhook requires the corresponding key, while clearing it needs no key", async () => {
  const f = fixture();
  await f.load();
  f.client.edit({ webhook_url: "https://another.example/agent" });
  const count = f.requests.length;
  assert.equal(await f.client.save(), false);
  assert.equal(f.requests.length, count);
  assert.match(f.client.view().draft.error, /填写 Webhook 地址对应的密钥/);
  f.client.edit({ webhook_url: "" });
  const save = f.client.save();
  assert.equal(f.requests.at(-1).args.data.webhook_url, "");
  assert.equal("enabled" in f.requests.at(-1).args.data, false);
  assert.equal("webhook_secret" in f.requests.at(-1).args.data, false);
  f.requests.at(-1).resolve(dto([receiver({ webhook_url: "", enabled: false, has_webhook_secret: false, revision: "2" })]));
  await save;
  assert.equal(f.client.view().draft.base.has_webhook_secret, false);
});

// This DOM substitute records the rendered controls and drives their real event handlers.
// It does not reimplement the controller or its save/confirmation behavior.
function domFixture() {
  const nodes = new Map(), requests = [], confirmations = [], clipboard = [];
  let document;
  class Node {
    constructor(id = "") { this.id = id; this.listeners = {}; this.hidden = false; this.disabled = false; this.value = ""; this.dataset = {}; this.controls = []; this.classList = { toggle() {} }; }
    addEventListener(type, fn) { this.listeners[type] = fn; }
    setAttribute(name, value) { (this.attributes ??= {})[name] = value; }
    removeAttribute(name) { delete this.attributes?.[name]; }
    getAttribute(name) { return this.attributes?.[name] ?? null; }
    fire(type, target = this) { this.listeners[type]?.({ target, preventDefault() {} }); }
    closest(selector) { if (selector === "button" && this.tag === "button") return this; if (selector === "#grok-project-form" && this.form) return this.form; return null; }
    contains(node) { return node === this || this.controls.includes(node) || node?.root === this; }
    focus() { document.activeElement = this; }
    setSelectionRange() {}
    remove() { this.removed = true; }
    set innerHTML(html) {
      this.html = html;
      this.controls = [];
      if (this.id === "grok-content") {
        this.form = html.includes('id="grok-project-form"') ? new Node("grok-project-form") : null;
        if (this.form) { this.form.elements = {}; this.form.root = this; }
      }
      const attributes = (text) => Object.fromEntries([...text.matchAll(/([\w-]+)="([^"]*)"/g)].map((m) => [m[1], m[2]]));
      for (const match of html.matchAll(/<(input|button|select|textarea)\b([^>]*)(?:>([^<]*)<\/textarea>)?/g)) {
        const attrs = attributes(match[2]), node = new Node(attrs.id || "");
        node.tag = match[1]; node.name = attrs.name; node.type = attrs.type;
        node.value = attrs.value || (node.tag === "textarea" ? match[3] || "" : "");
        node.checked = /\bchecked\b/.test(match[2]); node.disabled = /\bdisabled\b/.test(match[2]); node.root = this;
        for (const [key, value] of Object.entries(attrs)) if (key.startsWith("data-")) node.dataset[key.slice(5).replace(/-([a-z])/g, (_, c) => c.toUpperCase())] = value;
        if (node.id) nodes.set("#" + node.id, node);
        if (this.form && node.name) { node.form = this.form; this.form.elements[node.name] = node; }
        this.controls.push(node);
      }
      if (this.form) { this.form.controls = this.controls; this.form.querySelector = (selector) => this.querySelector(selector); }
      if (html.includes('id="grok-form-status"')) nodes.set("#grok-form-status", new Node("grok-form-status"));
    }
    get innerHTML() { return this.html || ""; }
    querySelector(selector) {
      if (selector === "#grok-project-form") return this.form;
      if (selector.startsWith("#")) return nodes.get(selector) || null;
      const name = selector.match(/^\[name="(.*)"\]$/)?.[1];
      if (name) return this.controls.find((n) => n.name === name) || null;
      const action = selector.match(/^\[data-grok-action="(.*)"\]$/)?.[1];
      if (action) return this.controls.find((n) => n.dataset.grokAction === action) || null;
      if (selector === '[type="submit"]') return this.controls.find((n) => n.type === "submit") || null;
      return null;
    }
    querySelectorAll() { return this.controls; }
  }
  for (const id of ["local-project-navigation", "grok-project-navigation", "grok-project-list", "grok-content"]) nodes.set("#" + id, new Node(id));
  const content = nodes.get("#grok-content"), navigation = nodes.get("#grok-project-navigation");
  navigation.innerHTML = '<button type="button" data-grok-action="create"></button><button type="button" id="grok-connection-open" data-grok-action="connection"></button>';
  document = { querySelector: (selector) => nodes.get(selector), activeElement: null, hidden: false };
  const context = vm.createContext({ document, TextEncoder, Date, URL, setInterval: () => 1, clearInterval() {}, navigator: { clipboard: { async writeText(value) { clipboard.push(value); } } } });
  vm.runInContext(source, context, { filename: sourcePath });
  context.options = {
    call: (op, args) => new Promise((resolve, reject) => requests.push({ op, args, resolve, reject })),
    esc: (s) => String(s ?? "").replaceAll('"', "&quot;"),
    toast() {}, onEnter() {}, onLeave() {},
    getLocalProjects: () => [{ name: "reason", path: "/Users/alice/reason" }], // Exercise the old prefill path in the regression check.
    confirm: (title, description, label, operation) => confirmations.push({ title, description, label, operation }),
  };
  const mounted = vm.runInContext("mountGrokProjects(options)", context);
  async function open(value = dto()) { mounted.enter(); requests.at(-1).resolve(value); await flush(); }
  return { mounted, requests, confirmations, clipboard, nodes, content, open };
}

test("unread or unavailable account status never offers enrollment or sends credential writes", async () => {
  const f = domFixture();
  f.mounted.enter(true);
  assert.equal(f.content.querySelector('[data-grok-action="enroll"]'), null);
  f.requests.at(-1).reject(Error("云端管理接口暂不可用"));
  await flush();
  assert.equal(f.content.querySelector('[data-grok-action="enroll"]'), null);
  assert.equal(f.content.querySelector('[data-grok-action="rotate"]'), null);
  assert.equal(f.content.querySelector('[data-grok-action="refresh"]').disabled, false);
  f.mounted.leave();

  const c = fixture();
  const loading = c.client.refresh();
  c.requests.at(-1).reject(Error("云端管理接口暂不可用"));
  await loading;
  for (const action of ["enroll", "rotate"]) {
    const count = c.requests.length;
    const operation = c.client[action]();
    for (const request of c.requests.slice(count)) request.reject(Error("unexpected write"));
    assert.equal(await operation, false);
    assert.equal(c.requests.length, count, `${action} must not contact an unavailable service`);
  }
});

test("a successful empty account lookup allows explicit credential generation", async () => {
  const f = domFixture();
  f.mounted.enter(true);
  f.requests.at(-1).resolve(dto([], { account: null }));
  await flush();
  const enroll = f.content.querySelector('[data-grok-action="enroll"]');
  assert.ok(enroll);
  assert.equal(enroll.disabled, false);
  f.content.fire("click", enroll);
  assert.equal(f.requests.at(-1).args.action, "enroll");
  f.requests.at(-1).resolve(dto([], { credential: "explicit-fixture-credential" }));
  await flush();
  assert.equal(f.content.querySelector("#grok-credential").value, "Bearer explicit-fixture-credential");
  f.mounted.leave();
});

test("a failed refresh retains cached drafts but blocks cloud writes and wake tests", async () => {
  const c = fixture();
  await c.load();
  c.client.edit({ description: "失联时保留的草稿" });
  const loading = c.client.refresh();
  c.requests.at(-1).reject(Error("云端管理接口暂不可用"));
  await loading;
  assert.equal(c.client.view().loaded, false);
  assert.equal(c.client.view().account.person, "alice");
  for (const action of ["save", "remove", "rotate", "enroll", "test"]) {
    const count = c.requests.length;
    const operation = c.client[action]();
    for (const request of c.requests.slice(count)) request.reject(Error("unexpected write"));
    assert.equal(await operation, false);
    assert.equal(c.requests.length, count, `${action} must wait for a successful refresh`);
  }
  assert.equal(c.client.view().draft.description, "失联时保留的草稿");

  const f = domFixture();
  await f.open();
  const refresh = f.mounted.refresh();
  f.requests.at(-1).reject(Error("云端管理接口暂不可用"));
  await refresh;
  assert.equal(f.content.querySelector('[type="submit"]').disabled, true);
  assert.equal(f.content.querySelector('[data-grok-action="test"]').disabled, true);
  assert.equal(f.content.querySelector('[data-grok-action="remove"]').disabled, true);
  assert.equal(f.nodes.get("#grok-project-navigation").querySelector('[data-grok-action="create"]').disabled, true);
  f.nodes.get("#grok-project-navigation").fire("click", f.nodes.get("#grok-connection-open"));
  assert.equal(f.content.querySelector('[data-grok-action="rotate"]'), null);
  f.requests.at(-1).reject(Error("云端管理接口暂不可用"));
  await flush();
  f.mounted.leave();
});

test("a successful retry restores cloud actions without losing the edited project", async () => {
  const f = domFixture();
  await f.open();
  f.content.form.elements.description.value = "恢复连接后仍在的草稿";
  f.content.fire("input", f.content.form.elements.description);
  const failed = f.mounted.refresh();
  f.requests.at(-1).reject(Error("云端管理接口暂不可用"));
  await failed;
  assert.equal(f.content.querySelector('[type="submit"]').disabled, true);
  const recovered = f.mounted.refresh();
  f.requests.at(-1).resolve(dto());
  await recovered;
  assert.equal(f.content.form.elements.description.value, "恢复连接后仍在的草稿");
  const save = f.content.querySelector('[type="submit"]');
  assert.equal(save.disabled, false);
  f.content.fire("submit", f.content.form);
  assert.equal(f.requests.at(-1).args.action, "save");
  f.requests.at(-1).resolve(dto([receiver({ description: "恢复连接后仍在的草稿", revision: "2" })]));
  await flush();
  f.mounted.leave();
});

test("DOM: selecting cloud loads metadata without starting a Bot; a test click asks for confirmation first", async () => {
  const f = domFixture();
  await f.open();
  assert.deepEqual(f.requests.map((r) => r.args.action), ["list"]);
  assert.ok(f.content.querySelector("#grok-project-form"));
  assert.equal(f.content.form.elements.project_name.value, "Reason 开发");
  assert.equal(f.content.form.elements.webhook_secret.value, "");
  assert.ok(!f.content.querySelector('[data-grok-action="reload"]'), "the form has no reload button");
  assert.equal(f.content.querySelector('[data-grok-action="discard-draft"]'), null);
  const testButton = f.content.querySelector('[data-grok-action="test"]');
  assert.equal(testButton.disabled, false);
  f.content.fire("click", testButton);
  assert.equal(f.confirmations.length, 1);
  assert.equal(f.requests.length, 1, "clicking the test must first ask, without making a webhook request");
  const promise = f.confirmations[0].operation();
  assert.equal(f.requests.at(-1).args.action, "test");
  f.requests.at(-1).resolve(dto(undefined, { test: { accepted: true } }));
  await promise;
  f.mounted.leave();
});

test("DOM: only the project name is required to create a cloud project", async () => {
  const f = domFixture();
  const legacy = receiver({ project_name: undefined, agent_name: "旧 Bot 标签" });
  await f.open(dto([legacy]));
  const navigation = f.nodes.get("#grok-project-navigation");
  navigation.fire("click", navigation.querySelector('[data-grok-action="create"]'));
  const form = f.content.form;
  assert.ok(!f.content.querySelector("#grok-prefill"), "the local project picker should be absent");
  for (const name of ["project", "agent_name", "repository", "workdir"])
    assert.equal(form.elements[name], undefined);
  form.elements.project_name.value = "调研";
  f.content.fire("input", form.elements.project_name);
  f.content.fire("submit", form);
  const request = f.requests.at(-1);
  assert.equal(request.args.action, "save");
  assert.equal(request.args.data.project_name, "调研");
  assert.equal(request.args.data.revision, "account-1");
  for (const name of ["id", "project", "agent_name", "repository", "workdir"])
    assert.equal(name in request.args.data, false);
  request.resolve(dto([legacy, receiver({
    id: "receiver-2", project: "diao-yan", project_name: "调研",
    webhook_url: "", has_webhook_secret: false, enabled: false,
  })]));
  await flush();
  assert.equal(f.content.form.elements.project_name.value, "调研");
  assert.match(f.content.innerHTML, /id="grok-project-title">调研</);
  const list = f.nodes.get("#grok-project-list");
  assert.match(list.innerHTML, /data-grok-select="receiver-2" aria-current="page"/);
  assert.equal(list.controls.length, 2, "the saved draft should no longer be in the sidebar");
  navigation.fire("click", list.controls[0]);
  assert.equal(f.content.form.elements.project_name.value, "reason");
  f.mounted.leave();
});

test("DOM: failed save keeps the edited project name and existing address", async () => {
  const f = domFixture();
  await f.open();
  f.content.form.elements.project_name.value = "新的项目名称";
  f.content.fire("input", f.content.form.elements.project_name);
  f.content.fire("submit", f.content.form);
  assert.equal(f.requests.at(-1).args.action, "save");
  assert.equal(f.requests.at(-1).args.data.project_name, "新的项目名称");
  assert.equal(f.requests.at(-1).args.data.project, "reason");
  f.requests.at(-1).reject(Error("云端暂不可用"));
  await flush();
  assert.equal(f.content.form.elements.project_name.value, "新的项目名称");
  assert.match(f.content.innerHTML, /云端暂不可用/);
  f.mounted.leave();
});

test("DOM: saving the webhook enables wake without a separate control", async () => {
  const f = domFixture();
  await f.open(dto([receiver({ enabled: false })]));
  const form = f.content.form;
  assert.ok(!form.elements.enabled, "the wake toggle should be absent");
  assert.match(f.content.innerHTML, /重新填写密钥并保存可恢复/);
  form.elements.webhook_secret.value = "preview-test-key";
  f.content.fire("input", form.elements.webhook_secret);
  f.content.fire("submit", form);
  const request = f.requests.at(-1);
  assert.equal(request.args.action, "save");
  assert.equal(request.args.data.webhook_secret, "preview-test-key");
  assert.equal("enabled" in request.args.data, false);
  request.resolve(dto([receiver({ enabled: true, revision: "2" })]));
  await flush();
  assert.match(f.content.innerHTML, /<dt>自动唤醒<\/dt><dd>已开启/);
  assert.equal(f.content.querySelector('[data-grok-action="test"]').disabled, false);
  f.mounted.leave();
});

test("DOM: opening another cloud project fetches its latest configuration without issuing a wake request", async () => {
  const f = domFixture();
  const website = receiver({ id: "receiver-2", project: "website", project_name: "网站" });
  await f.open(dto([receiver(), website]));
  const row = f.nodes.get("#grok-project-list").controls.find((node) => node.dataset.grokSelect === "receiver-2");
  f.nodes.get("#grok-project-navigation").fire("click", row);
  assert.deepEqual(f.requests.map((r) => r.args.action), ["list", "list"]);
  f.requests.at(-1).resolve(dto([receiver(), { ...website, description: "云端最新说明", revision: "2" }]));
  await flush();
  assert.equal(f.content.form.elements.description.value, "云端最新说明");
  const button = f.content.querySelector('[data-grok-action="copy-routine"]');
  assert.equal(button.disabled, false);
  f.content.fire("click", button);
  await flush();
  assert.deepEqual(f.requests.map((r) => r.args.action), ["list", "list"]);
  assert.equal(f.clipboard.length, 1);
  assert.match(f.clipboard[0], /project 参数填写 "website"/);
  assert.match(f.clipboard[0], /reply_to 填写收到消息的 id/);
  assert.doesNotMatch(f.clipboard[0], /Bearer|new-test-key|仓库|workdir/);
  f.mounted.leave();
});

test("DOM: a conflicting draft can only be discarded after confirmation and a successful cloud read", async () => {
  const f = domFixture();
  await f.open();
  f.content.form.elements.description.value = "未保存的草稿";
  f.content.fire("input", f.content.form.elements.description);
  const latest = dto([receiver({ description: "云端最新说明", revision: "2" })]);
  const refresh = f.mounted.refresh();
  f.requests.at(-1).resolve(latest);
  await refresh;
  assert.equal(f.content.form.elements.description.value, "未保存的草稿");
  assert.equal(f.content.querySelector('[type="submit"]').disabled, true);
  const discard = f.content.querySelector('[data-grok-action="discard-draft"]');
  assert.ok(discard, "a conflicting draft can be explicitly discarded");
  f.content.fire("click", discard);
  assert.equal(f.requests.length, 2, "the click asks for confirmation before changing the draft");
  const failed = f.confirmations[0].operation();
  f.requests.at(-1).reject(Error("云端暂时无法连接"));
  await assert.rejects(failed, /云端暂时无法连接/);
  assert.equal(f.content.form.elements.description.value, "未保存的草稿");
  const retry = f.confirmations[0].operation();
  f.requests.at(-1).resolve(latest);
  await retry;
  assert.equal(f.content.form.elements.description.value, "云端最新说明");
  assert.equal(f.content.querySelector('[type="submit"]').disabled, false);
  assert.equal(f.content.querySelector('[data-grok-action="discard-draft"]'), null);
  f.mounted.leave();
});

test("DOM: cloud projects stay in the sidebar while local projects are open", async () => {
  const f = domFixture();
  const loading = f.mounted.refresh();
  assert.equal(f.requests.length, 1, "the sidebar loads cloud projects while local projects remain open");
  f.requests.at(-1).resolve(dto());
  await loading;
  const list = f.nodes.get("#grok-project-list");
  assert.equal(list.controls[0].dataset.grokSelect, "receiver-1");
  assert.equal(f.mounted.active(), false);
  f.nodes.get("#grok-project-navigation").fire("click", list.controls[0]);
  assert.equal(f.mounted.active(), true);
  assert.ok(f.content.querySelector("#grok-project-form"));
  f.requests.at(-1).resolve(dto());
  await flush();
  f.content.form.elements.description.value = "保留的云端草稿";
  f.content.fire("input", f.content.form.elements.description);
  f.mounted.leave();
  assert.equal(f.nodes.get("#local-project-navigation").hidden, false);
  assert.equal(f.nodes.get("#grok-project-navigation").hidden, false);
  assert.doesNotMatch(list.innerHTML, /aria-current/);
  f.nodes.get("#grok-project-navigation").fire("click", list.controls[0]);
  assert.equal(f.content.form.elements.description.value, "保留的云端草稿");
  f.mounted.leave();
});

test("DOM: the connection entry opens account settings without selecting a cloud project", async () => {
  const f = domFixture();
  await f.open();
  const connection = f.nodes.get("#grok-connection-open");
  f.nodes.get("#grok-project-navigation").fire("click", connection);
  assert.equal(connection.getAttribute("aria-current"), "page");
  assert.match(f.content.innerHTML, /MCP 服务地址/);
  assert.equal(f.content.querySelector("#grok-project-form"), null);
  assert.doesNotMatch(f.nodes.get("#grok-project-list").innerHTML, /aria-current/);
  f.mounted.leave();
  assert.equal(connection.getAttribute("aria-current"), null);
});
