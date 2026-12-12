const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const gui = path.join(__dirname, "../src/daemon/gui");
const read = name => fs.readFileSync(path.join(gui, name), "utf8");

function setup(lang = "zh", initial = [], boards) {
  const requests = [];
  const listeners = {};
  const groups = new Map();
  let rows = initial;
  const fields = Object.fromEntries(Object.entries({
    kind: "schedule", cadence: "daily", at: "09:30", every: "1", unit: "hours",
    ruleName: " Daily review ", project: "local", workflow: "review", prompt: " Review all changes. ",
  }).map(([key, value]) => [key, {value}]));
  const form = {
    dataset: {}, elements: fields, days: [], isConnected: true,
    querySelector(key) {
      if (!groups.has(key)) groups.set(key, {});
      return groups.get(key);
    },
  };
  const pane = {
    hidden: false,
    firstElementChild: null,
    set innerHTML(html) { this.html = html; this.firstElementChild = {}; },
    querySelector: selector => selector === "form" ? form : null,
    addEventListener: (name, handler) => { listeners[name] = handler; },
  };
  const context = vm.createContext({
    setInterval() {},
    FormData: class {
      constructor(node) { this.days = node.days; }
      getAll() { return this.days; }
    },
  });
  vm.runInContext(read("automation.js"), context);
  const count = {};
  Object.assign(context, {
    boards,
    $: selector => selector === "#automations-content" ? pane : count, toast() {},
    t: (zh, en) => lang === "en" ? en : zh,
    esc: value => String(value ?? "").replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll('"', "&quot;"),
    loadWorkflows: async () => [{id: "review", name: "Review"}],
    call: async (op, args) => {
      requests.push({op, args});
      if (op === "automation_save") rows = [{...args.automation, id: "rule1", next_run_at: 60_000}];
      if (op === "automation_delete") rows = [];
      return {automations: rows, projects: ["local"]};
    },
  });
  const mount = read("projects.js").match(/const automations = (mountAutomations\(\{[\s\S]*?\}\));/)[1];
  const ui = vm.runInContext(mount, context);
  const click = (action, id = "rule1", boardId) => listeners.click({
    target: {closest: () => ({dataset: {auto: action, boardId}, isConnected: true, closest: () => ({dataset: {rule: id}})})},
  });
  const submit = () => listeners.submit({target: form, preventDefault() {}});
  const change = () => listeners.change({target: {form}});
  return {ui, count, fields, form, pane, groups, requests, click, submit, change};
}

test("automation navigation follows Workflows and loads the pane", () => {
  const html = read("projects.html");
  assert.match(html, /id="workflows-nav"[\s\S]+id="automations-nav"[^>]+aria-controls="automations-content"/);
  assert.match(html, /id="automations-content"[^>]+hidden/);
  assert.ok(html.indexOf('src="/automation.js"') >= 0 && html.indexOf('src="/automation.js"') < html.indexOf('src="/projects.js"'));
});

test("new interval saves project, shared template and full Prompt, then deletes", async () => {
  const app = setup("en");
  await app.ui.open();
  assert.match(app.pane.html, /No automation rules yet/);
  await app.click("new");
  assert.match(app.pane.html, /Scheduling starts when you save/);
  assert.match(app.pane.html, /option value="review" selected|option value="review">Review/);
  app.fields.kind.value = "interval";
  app.change();
  assert.equal(app.groups.get("[data-schedule]").disabled, true);
  assert.equal(app.groups.get("[data-interval]").disabled, false);
  app.fields.every.value = "4294967295";
  app.fields.unit.value = "days";
  await app.submit();
  assert.deepEqual(JSON.parse(JSON.stringify(app.requests.at(-1))), {
    op: "automation_save", args: {automation: {id: null, name: "Daily review", project: "local", workflow_id: "review",
      prompt: "Review all changes.", trigger: {kind: "interval", every: 4294967295, unit: "days"}}},
  });
  assert.equal(app.count.textContent, "1 rule");
  assert.match(app.pane.html, /Every 4294967295 days/);
  await app.click("delete");
  assert.equal(app.requests.at(-1).args.id, "rule1");
  assert.equal(app.count.textContent, "0 rules");
});

test("interval rejects empty, zero, negative, fractional and overflowing values", async () => {
  const app = setup();
  await app.ui.open();
  await app.click("new");
  app.fields.kind.value = "interval";
  for (const value of ["", "0", "-1", "1.2", "1e1", "4294967296"]) {
    app.fields.every.value = value;
    await app.submit();
    assert.match(app.groups.get('[role="alert"]').textContent, /整数/);
    assert.equal(app.requests.length, 1);
  }
  app.fields.every.value = "1";
  app.fields.unit.value = "minutes";
  await app.submit();
  assert.equal(app.requests.at(-1).args.automation.trigger.every, 1);
  assert.match(app.pane.html, /每 1 分钟/);
});

test("weekly requires a weekday and preserves the selected wall time on edit", async () => {
  const app = setup();
  await app.ui.open();
  await app.click("new");
  app.fields.cadence.value = "weekly";
  app.change();
  assert.equal(app.groups.get(".auto-weekdays").hidden, false);
  assert.equal(app.groups.get("[data-interval]").hidden, true);
  await app.submit();
  assert.match(app.groups.get('[role="alert"]').textContent, /至少选择一天/);
  app.form.days = ["1", "5"];
  app.change();
  assert.match(app.groups.get("output").textContent, /下次执行/);
  await app.submit();
  const trigger = app.requests.at(-1).args.automation.trigger;
  assert.deepEqual(JSON.parse(JSON.stringify(trigger)), {kind: "schedule", cadence: "weekly", hour: 9, minute: 30, weekdays: [1,5]});
  await app.click("edit");
  assert.match(app.pane.html, /value="weekly" selected/);
  assert.match(app.pane.html, /name="at" value="09:30"/);
  assert.match(app.pane.html, /name="weekday" value="5" checked/);
});

test("list and editor expose a removed template in both languages and escape the Prompt", async () => {
  for (const [lang, label] of [["zh", "模板已失效"], ["en", "Workflow unavailable"]]) {
    const rule = {id: "rule1", name: "Daily", project: "local", workflow_id: "deleted", prompt: "<b>review",
      trigger: {kind: "schedule", cadence: "daily", hour: 9, minute: 0}, last_error: "<error>", last_board_id: "B1"};
    const app = setup(lang, [rule]);
    await app.ui.open();
    assert.ok(app.pane.html.includes(label));
    assert.match(app.pane.html, /&lt;b>review/);
    assert.match(app.pane.html, /&lt;error>/);
    assert.match(app.pane.html, /B1/);
    await app.click("edit");
    assert.match(app.pane.html, /value="deleted" selected disabled/);
    app.fields.workflow.value = "deleted";
    await app.submit();
    assert.equal(app.groups.get('[role="alert"]').textContent, label);
    assert.equal(app.requests.length, 1);
    app.fields.workflow.value = "";
    app.form.dataset.rule = rule.id;
    await app.submit();
    assert.equal(app.requests.at(-1).args.automation.workflow_id, null);
    assert.equal(app.requests.at(-1).args.automation.id, rule.id);
  }
});

test("latest board button enters the selected rule's detail even when the board is archived", async () => {
  const latest = "archived-board";
  const boardsCtx = vm.createContext({
    setInterval() {}, clearInterval() {},
    document: {querySelector: () => null, addEventListener() {}},
  });
  vm.runInContext(read("board.js"), boardsCtx);
  const requests = [];
  const response = Promise.withResolvers();
  const boards = boardsCtx.mountBoard({
    call: async (op, args) => {
      if (op === "boards") return [];
      assert.equal(op, "board_detail");
      requests.push(args.board_id);
      return args.board_id === latest ? response.promise : {board: {board_id: args.board_id}};
    },
  });
  const rule = {id: "first", project: "local", trigger: {kind: "interval", every: 1, unit: "hours"}};
  const app = setup("en", [
    rule, {...rule, id: "second", last_board_id: "previous-board"}, {...rule, id: "third", last_board_id: latest},
  ], boards);
  await app.ui.open();
  const cards = app.pane.html.split('<article class="auto-card"').slice(1);
  assert.doesNotMatch(cards[0], /data-auto="board"/);
  const links = cards.slice(1).map(card => {
    const button = card.match(/<button[^>]+data-auto="board"[^>]*>View latest board[^<]*<\/button>/);
    assert.ok(button, "a completed run must offer a View latest board button");
    return button[0].match(/data-board-id="([^"]+)"/)[1];
  });
  await app.click("board", "second", links[0]);
  assert.equal(boards.view().detail.board.board_id, "previous-board");
  boards.leave();
  const opening = app.click("board", "third", links[1]);
  assert.equal(boards.active(), true);
  assert.equal(boards.view().selectedId, latest);
  assert.equal(boards.view().detail, null, "the previous board must not be shown while the target loads");
  response.resolve({board: {board_id: latest, state: "archived"}});
  await opening;
  assert.equal(boards.view().detail.board.board_id, latest);
  assert.deepEqual(requests, ["previous-board", latest]);
  boards.leave();
});
