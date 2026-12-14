// Exercise the Peerly desktop Boards UI: grouping, detail rendering, bilingual switching, archive toggle, and CSP compliance.
const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");
const path = require("node:path");

const guiDir = path.join(__dirname, "../src/daemon/gui");
const i18nSource = fs.readFileSync(path.join(guiDir, "i18n.js"), "utf8");
const boardSource = fs.readFileSync(path.join(guiDir, "board.js"), "utf8");
const projectsHtml = fs.readFileSync(path.join(guiDir, "projects.html"), "utf8");
const projectsCss = fs.readFileSync(path.join(guiDir, "projects.css"), "utf8");

function rule(selector) {
  const match = projectsCss.match(new RegExp("^" + RegExp.escape(selector) + "\\s*\\{([^}]*)\\}", "m"));
  assert.ok(match, selector);
  return match[1];
}

function loadBoardContext(lang = "zh") {
  const ctx = vm.createContext({
    navigator: { language: lang === "en" ? "en-US" : "zh-CN" },
    Date,
    Math,
    JSON,
    Set,
    Map,
    Array,
    Object,
    String,
    Number,
    Boolean,
    RegExp,
    Error,
    Promise,
    URL,
    encodeURIComponent,
    setTimeout,
    clearTimeout,
    setInterval,
    clearInterval,
  });
  vm.runInContext(i18nSource, ctx, { filename: "i18n.js" });
  ctx.peerlyI18n.setLang(lang);
  vm.runInContext(boardSource, ctx, { filename: "board.js" });
  return ctx;
}

test("groupBoards separates active, 24h+ inactive (UI-only), and archived boards sorted by updated_at", () => {
  const mod = loadBoardContext("zh");
  const now = 1_750_000_000_000;
  const hour = 60 * 60 * 1000;
  const boards = [
    {
      board_id: "b-active-old",
      title: "Older active",
      state: "active",
      updated_at: now - 3 * hour,
      done_tasks: 1,
      total_tasks: 2,
    },
    {
      board_id: "b-active-new",
      title: "Newest active",
      state: "active",
      updated_at: now - 10 * 60 * 1000,
      done_tasks: 0,
      total_tasks: 3,
    },
    {
      board_id: "b-active-explicit",
      title: "Explicitly active despite >24h updated_at",
      state: "active",
      inactive: false,
      updated_at: now - 25 * hour,
      done_tasks: 0,
      total_tasks: 1,
      pending_count: 1,
    },
    {
      board_id: "b-inactive-time",
      title: "Quiet 25h",
      state: "active",
      updated_at: now - 25 * hour,
      done_tasks: 2,
      total_tasks: 4,
    },
    {
      board_id: "b-inactive-flag",
      title: "Flagged inactive",
      state: "active",
      inactive: true,
      updated_at: now - 2 * hour,
      done_tasks: 0,
      total_tasks: 1,
    },
    {
      board_id: "b-archived",
      title: "Finished sprint",
      state: "archived",
      updated_at: now - 1 * hour,
      done_tasks: 5,
      total_tasks: 5,
    },
  ];

  const grouped = mod.groupBoards(boards, now);
  assert.deepEqual(
    Array.from(grouped.active, (b) => b.board_id),
    ["b-active-new", "b-active-old", "b-active-explicit"],
  );
  assert.deepEqual(
    Array.from(grouped.inactive, (b) => b.board_id),
    ["b-inactive-flag", "b-inactive-time"],
  );
  assert.deepEqual(
    Array.from(grouped.archived, (b) => b.board_id),
    ["b-archived"],
  );

  // List HTML renders active & inactive groups, keeps archived hidden until toggled, and has no manual post input.
  const collapsedHtml = mod.renderBoardListHtml(
    boards,
    { showArchived: false },
    undefined,
    now,
  );
  assert.match(collapsedHtml, /data-board-group="active"/);
  assert.match(collapsedHtml, /data-board-group="inactive"/);
  assert.doesNotMatch(collapsedHtml, /data-board-group="archived"/);
  assert.match(collapsedHtml, /aria-expanded="false"/);
  assert.doesNotMatch(collapsedHtml, /<textarea|<input|<form/i);

  const expandedHtml = mod.renderBoardListHtml(
    boards,
    { showArchived: true },
    undefined,
    now,
  );
  assert.match(expandedHtml, /data-board-group="archived"/);
  assert.match(expandedHtml, /Finished sprint/);
  assert.match(expandedHtml, /aria-expanded="true"/);
});

test("an executing step keeps the active badge when its stall warning appears and clears", () => {
  for (const [lang, active, stalled] of [["zh", "进行中", "可能停滞"], ["en", "Active", "Stalled"]]) {
    const mod = loadBoardContext(lang);
    const board = {
      board_id: "work", state: "active", stalled: true,
      steps: [
        { id: "stage-1", title: "Plan", state: "done" },
        { id: "stage-2", title: "Build", state: "active", current: true },
      ],
    };
    const row = () => mod.renderBoardListHtml([board]).match(/<button type="button" class="board-row"[^>]*>([\s\S]*?)<\/button>/)[1];
    const withWarning = row();
    assert.ok(withWarning.includes(`data-board-flag="running">${active}<`));
    assert.equal(withWarning.split(stalled).length - 1, 1);
    board.stalled = false;
    const withoutWarning = row();
    assert.ok(withoutWarning.includes(`data-board-flag="running">${active}<`));
    assert.ok(!withoutWarning.includes(stalled));
  }
});

test("list progress and status follow queued, returned, blocked, and completed steps", () => {
  const mod = loadBoardContext();
  const board = {
    board_id: "phases", goal: "Verify the result", total_tasks: 1, done_tasks: 0,
    steps: [
      { id: "plan", title: "Plan", state: "queued" },
      { id: "review", title: "Review", state: "queued" },
    ],
  };
  const render = () => mod.renderBoardListHtml([board]);
  const queued = render();
  assert.match(queued, /data-board-flag="queued">待处理</);
  assert.match(queued, /0\/2 步[\s\S]*board-step-pipeline[\s\S]*Verify the result/);
  board.steps[0].state = "active";
  board.steps[0].current = true;
  board.steps[1].state = "blocked";
  const rework = render();
  assert.match(rework, /data-board-flag="running">进行中</);
  assert.match(rework, /data-step-state="active" aria-current="step"[\s\S]*?>Plan</);
  assert.match(rework, /data-step-state="blocked"[\s\S]*?>Review</);
  board.steps[0].state = "done";
  board.steps[0].current = false;
  board.stalled = true;
  assert.match(render(), /data-board-flag="blocked">已阻塞</);
  assert.doesNotMatch(render(), /可能停滞/);
  board.steps[1].state = "done";
  board.work_complete = true;
  board.stalled = false;
  assert.match(render(), /data-board-flag="done">已完成<[\s\S]*2\/2 步/);
});

test("folded step chains keep executing steps, their neighbors, and matched decisions", () => {
  const mod = loadBoardContext();
  const board = {
    board_id: "chain", has_pending_decision: true, auth_error: true, pending_count: 3,
    steps: Array.from({ length: 13 }, (_, i) => ({
      id: `s${i}`, title: `Step ${i}`, state: [4, 9].includes(i) ? "active" : "queued",
    })),
  };
  const render = () => mod.renderBoardListHtml([board]);
  const html = render();
  assert.match(html, /data-board-flag="auth-error"[\s\S]*待你决策[\s\S]*2 项待处理/);
  for (const i of [0, 3, 4, 5, 8, 9, 10, 12]) assert.ok(html.includes(`>Step ${i}<`));
  assert.ok(!html.includes(">Step 7<"));
  assert.match(html, /board-step-more">\+2</);
  assert.doesNotMatch(html, /board-step-decision/);
  board.pending_decision_task_id = "missing";
  assert.doesNotMatch(render(), /board-step-decision/);
  board.pending_decision_task_id = "s7";
  const matched = render();
  assert.equal(matched.split('class="board-step-decision"').length - 1, 1);
  assert.match(matched, />Step 7<\/span>\s*<span class="sr-only">[^<]*<\/span><span class="board-step-decision"/);
  board.has_pending_decision = false;
  assert.doesNotMatch(render(), /board-step-decision/);
});

const pollStart = 1_750_000_000_000;
const settlePoll = () => new Promise(setImmediate);

function mountPollingBoard(t, call, eventRows = [], options = {}) {
  const mod = loadBoardContext("en");
  let now = pollStart;
  let timer;
  mod.Date = class extends Date { static now() { return now; } };
  mod.window = new EventTarget();
  mod.setInterval = (fn, ms) => { assert.equal(ms, 5000); timer = fn; };
  const writes = [];
  const listeners = {};
  const pane = {
    timeNodes: [],
    addEventListener(name, fn) { listeners[name] = fn; },
    set innerHTML(html) {
      writes.push(html);
      this.timeNodes = Array.from(html.matchAll(/data-board-(rel-time|stall-since)="([^"]+)">([^<]*)<\/span>/g),
        ([, attr, timestamp, initial]) => ({
          dataset: attr === "rel-time" ? { boardRelTime: timestamp } : { boardStallSince: timestamp },
          updates: 0,
          get textContent() { return initial; },
          set textContent(value) { initial = value; this.updates++; },
        }));
    },
    querySelectorAll(selector) {
      if (selector === ".board-event-row") return eventRows;
      return this.timeNodes.filter(el => selector.includes(
        el.dataset.boardRelTime === undefined ? "[data-board-stall-since]" : "[data-board-rel-time]",
      ));
    },
  };
  mod.document = {
    querySelector(selector) { return selector === "#board-content" ? pane : null; },
    addEventListener() {},
  };
  const board = mod.mountBoard({ call, ...options });
  board.enter();
  t.after(() => board.leave());
  const click = closest => listeners.click({ target: { closest } });
  return {
    board, pane, writes, click, listeners, mod,
    resize() { mod.window.dispatchEvent(new Event("resize")); },
    async openBoard() {
      await click(s => s === "[data-board-id]" ? { dataset: { boardId: "one" } } : null);
      await settlePoll();
    },
    async poll() {
      now += 5000;
      timer();
      await settlePoll();
    },
  };
}

test("list polling updates staggered minute labels in place and renders changed board data", async (t) => {
  const items = Array.from({ length: 12 }, (_, i) => ({ board_id: String(i), updated_at: pollStart - i * 5000 }));
  const { pane, poll, writes } = mountPollingBoard(t, () => items);
  await settlePoll();
  const before = writes.length;
  const nodes = pane.timeNodes;
  assert.equal(nodes.length, items.length);
  for (let tick = 1; tick <= 12; tick++) {
    await poll();
    assert.equal(writes.length, before);
    nodes.forEach((node, i) => {
      const crossedMinute = tick + i >= 12;
      assert.equal(node.textContent, crossedMinute ? "1m ago" : "Just now");
      assert.equal(node.updates, crossedMinute ? 1 : 0);
    });
  }
  // The timestamp changes while its displayed age and its position stay the same.
  items[0].updated_at -= 1000;
  await poll();
  assert.equal(writes.length, before + 1);
  assert.equal(pane.timeNodes[0].dataset.boardRelTime, String(items[0].updated_at));
  items.push({ board_id: "new", updated_at: pollStart });
  await poll();
  assert.equal(writes.length, before + 2);
  assert.match(writes.at(-1), /data-board-id="new"/);
});

test("list polling moves a board to the inactive group at 24 hours", async (t) => {
  const items = [{ board_id: "quiet", updated_at: pollStart - 24 * 60 * 60 * 1000 + 5000 }];
  const { poll, writes } = mountPollingBoard(t, () => items);
  await settlePoll();
  assert.match(writes.at(-1), /data-board-group="active"[\s\S]*data-board-id="quiet"/);
  await poll();
  assert.match(writes.at(-1), /data-board-group="inactive"[\s\S]*data-board-id="quiet"/);
  assert.doesNotMatch(writes.at(-1), /data-board-group="active"/);
});

test("list polling preserves initial errors and loaded empty lists until a response changes them", async (t) => {
  let result = new Error("offline");
  const { board, poll, writes } = mountPollingBoard(t, () => {
    if (result instanceof Error) return Promise.reject(result);
    return result;
  });
  assert.equal(board.view().loading, true);
  assert.match(writes.at(-1), /Loading boards/);
  await settlePoll();
  assert.match(writes.at(-1), /offline/);
  const failed = writes.length;
  await poll();
  assert.equal(writes.length, failed);
  result = [];
  await poll();
  assert.equal(writes.length, failed + 1);
  assert.equal(board.view().loaded, true);
  assert.match(writes.at(-1), /No boards yet/);
  assert.doesNotMatch(writes.at(-1), /offline|Loading boards/);
  await poll();
  assert.equal(writes.length, failed + 1);
  result = new Error("disconnected");
  await poll();
  assert.match(writes.at(-1), /disconnected/);
  const retrying = writes.length;
  await poll();
  assert.equal(writes.length, retrying);
  result = [{ board_id: "back" }];
  await poll();
  assert.equal(writes.length, retrying + 1);
  assert.match(writes.at(-1), /data-board-id="back"/);
  assert.doesNotMatch(writes.at(-1), /disconnected|Loading boards/);
});

test("detail polling updates stall duration in place and renders a new floor", async (t) => {
  const detail = { board: { board_id: "one" }, stalled: true, stall_since: pollStart, events: [] };
  const { openBoard, pane, poll, writes } = mountPollingBoard(t, op => op === "boards" ? [detail.board] : detail);
  await openBoard();
  const before = writes.length;
  const node = pane.timeNodes[0];
  assert.equal(node.textContent, "No progress since Just now");
  for (let i = 0; i < 12; i++) await poll();
  assert.equal(writes.length, before);
  assert.equal(node.textContent, "No progress since 1m ago");
  assert.equal(node.updates, 1);
  detail.events.push({ seq: 1, body: "New floor" });
  await poll();
  assert.equal(writes.length, before + 1);
  assert.match(writes.at(-1), /id="board-seq-1"[\s\S]*New floor/);
});

test("detail polling updates comment delivery in place without losing the focused draft or caret", async (t) => {
  let detail = { board: { board_id: "one" }, workflow: {}, has_running_stage: true };
  const { mod, openBoard, pane, listeners, poll, writes } = mountPollingBoard(t, op =>
    op === "boards" ? [detail.board] : detail);
  await openBoard();
  assert.match(writes.at(-1), /data-board-action="comment"[^>]*>Queue</);

  const input = { dataset: { boardComment: "one" }, value: "Review this", selectionStart: 6, selectionEnd: 6 };
  const hint = {};
  const submit = {};
  pane.querySelector = selector => {
    if (selector === "#board-comment-hint") return hint;
    if (selector === '[data-board-action="comment"]') return submit;
    if (selector === "[data-board-comment]") return input;
    return null;
  };
  mod.document.activeElement = input;
  listeners.input({ target: input });
  const before = writes.length;
  detail = { ...detail, has_running_stage: false, events: [{ seq: 1, body: "Stage complete" }] };
  await poll();

  assert.equal(writes.length, before);
  assert.equal(mod.document.activeElement, input);
  assert.equal(input.value, "Review this");
  assert.deepEqual([input.selectionStart, input.selectionEnd], [6, 6]);
  assert.equal(hint.textContent, "Sent to the lead immediately.");
  assert.equal(submit.textContent, "Send");

  mod.document.activeElement = null;
  await poll();
  assert.match(writes.at(-1), /id="board-seq-1"/);
  assert.match(writes.at(-1), /<textarea[^>]*data-board-comment="one"[^>]*>Review this<\/textarea>/);
});

test("submitting a comment sends board_comment once and renders the returned floor", async (t) => {
  const detail = { board: { board_id: "one", head_seq: 1 }, workflow: {}, has_running_stage: true };
  const calls = [];
  const { openBoard, pane, listeners, click, writes } = mountPollingBoard(t, (op, args) => {
    if (op === "boards") return [detail.board];
    if (op === "board_detail") return detail;
    calls.push({ op, args: { ...args } });
    return {
      ...detail,
      board: { ...detail.board, head_seq: 2 },
      events: [{ seq: 2, kind: "post", op_id: "owner-note:2", body: args.body }],
    };
  });
  await openBoard();
  const submit = { dataset: { boardAction: "comment" } };
  pane.querySelector = selector => selector === '[data-board-action="comment"]' ? submit : null;
  const type = value => listeners.input({ target: { dataset: { boardComment: "one" }, value } });
  const send = () => click(selector => selector === "[data-board-action]" ? submit : null);
  type("   ");
  assert.equal(submit.disabled, true);
  await send();
  assert.equal(calls.length, 0);

  type("  Check the diff  ");
  assert.equal(submit.disabled, false);
  await send();
  assert.deepEqual(calls, [{ op: "board_comment", args: { board_id: "one", body: "Check the diff" } }]);
  assert.match(writes.at(-1), /id="board-seq-2"[\s\S]*Check the diff/);
  assert.match(writes.at(-1), /<textarea[^>]*data-board-comment="one"[^>]*><\/textarea>/);
});

for (const trigger of ["resize", "poll"]) {
  test(`a narrowed post becomes expandable on ${trigger} without replacing the row`, async (t) => {
    const content = { scrollHeight: 180, clientHeight: 220 };
    const classes = new Set();
    const row = {
      dataset: { seqRow: "1" },
      classList: {
        contains: name => classes.has(name),
        toggle(name, on) { if (on) classes.add(name); else classes.delete(name); },
      },
      querySelector(selector) { return selector === ".board-event-content" ? content : null; },
    };
    const detail = { board: { board_id: "one" }, events: [{ seq: 1, body: "Regular post" }] };
    const ui = mountPollingBoard(t, op => op === "boards" ? [detail.board] : detail, [row]);
    await ui.openBoard();
    const before = ui.writes.length;
    assert.match(ui.writes.at(-1), /data-seq-row="1" data-expanded="false"/);
    assert.equal(classes.has("is-collapsible"), false);
    content.scrollHeight = 320;
    await ui[trigger]();
    assert.equal(ui.writes.length, before);
    assert.ok(classes.has("is-collapsible"));
    await ui.click(s => s === ".board-event-row.is-collapsible" && classes.has("is-collapsible") ? row : null);
    assert.match(ui.writes.at(-1), /data-seq-row="1" data-expanded="true"/);
  });
}

test("board list rows align with group headings and retain their full-width hit area and divider", () => {
  const row = projectsCss.match(/^\.board-row\s*\{([^}]*)\}/m)?.[1] ?? "";
  assert.match(row, /(?:^|;)\s*padding:\s*12px 8px;[^}]*?padding-inline-start:\s*0;/);
  assert.match(row, /(?:^|;)\s*width:\s*100%;/);
  assert.match(row, /(?:^|;)\s*border-bottom:\s*1px solid var\(--line\);/);
  assert.match(row, /(?:^|;)\s*border-radius:\s*0;/);
  assert.match(row, /white-space:\s*normal;/);
  assert.match(row, /align-items:\s*stretch;/);
  assert.match(row, /font-weight:\s*400;/);
  assert.match(rule(".board-content"), /max-width:\s*780px;/);
  assert.match(rule(".board-content:has(> .board-list-header)"), /max-width:\s*1240px;/);
  assert.match(rule(".board-step-pipeline"), /flex-wrap:\s*wrap;/);
  assert.doesNotMatch(row, /margin-inline(?:-start|-end)?:[^;]*-\d/);
  assert.doesNotMatch(projectsCss, /\.board-row::after\b/);
});

test("archive toggle text aligns with group headings in both states", () => {
  const toggle = projectsCss.match(/^\.board-archived-toggle-btn\s*\{([^}]*)\}/m)?.[1] ?? "";
  assert.match(toggle, /(?:^|;)\s*margin-left:\s*-8px;/);
  assert.match(toggle, /(?:^|;)\s*padding:\s*4px 8px;/);
  assert.match(toggle, /(?:^|;)\s*border:\s*0;/);
});

test("renderBoardDetailHtml renders progress, banners, tasks, waiting edges, #seq timeline and comments on unarchived boards", () => {
  const mod = loadBoardContext("zh");
  const now = 1_750_000_000_000;
  const detail = {
    board: {
      board_id: "b-1",
      title: "阶段 2 黑板联调",
      goal: "打通存储、daemon 和 Peerly 看板",
      state: "active",
      head_seq: 3,
      created_at: now - 3_600_000,
      updated_at: now - 600_000,
      done_tasks: 1,
      total_tasks: 3,
    },
    stalled: true,
    stall_since: now - 900_000,
    pending_items: [
      {
        id: "att-1",
        title: "alice 的来信",
        summary: "请确认接口字段",
        body: "请确认接口字段",
        status: "inbox",
        sender: "alice",
        pending: true,
        action: { message_id: "MSG-001" },
      },
      {
        id: "att-2",
        title: "审批请求",
        summary: "执行脚本确认",
        body: "执行脚本确认",
        status: "ask",
        sender: "bob",
        pending: true,
        action: { message_id: "MSG-002" },
      },
    ],
    waiting: [
      {
        from: "alice/ui",
        to: "bob/daemon",
        message_id: "MSG-003",
        sent_at: now - 900_000,
        stalled: true,
      },
    ],
    tasks: [
      {
        board_id: "b-1",
        task_id: "t-storage",
        title: "SQLite 存储",
        assignee: "alice/storage",
        state: "done",
        note: "已完成，见 #1",
        last_seq: 1,
        updated_at: now - 3_000_000,
        agent: "codex",
        host_session_id: "thread-99",
        can_open: true,
      },
      {
        board_id: "b-1",
        task_id: "t-daemon",
        title: "Daemon 与 MCP",
        assignee: "bob/daemon",
        state: "active",
        note: "正在接 web.rs，参考 #2",
        last_seq: 2,
        updated_at: now - 1_200_000,
        agent: "claude",
        doing: "编辑 src/daemon/board.rs",
        branch: "feat/board-phase2",
        error: "clippy warning",
        conflict_with: ["alice/ui"],
        can_open: true,
        open_message_id: "MSG-OPEN-1",
      },
      {
        board_id: "b-1",
        task_id: "t-remote",
        title: "远端验证",
        assignee: "carol/verifier",
        state: "blocked",
        note: "",
        last_seq: 3,
        updated_at: now - 600_000,
        can_open: false,
        open_unavailable_reason: "会话已离线",
      },
    ],
    events: [
      {
        board_id: "b-1",
        seq: 1,
        op_id: "op-1",
        author_addr: "alice/storage",
        author_key: "k1",
        kind: "post",
        body: "建表完成",
        files: [{ name: "schema.sql", size: 120, hash: "abc123" }],
        created_at: now - 3_000_000,
      },
      {
        board_id: "b-1",
        seq: 2,
        op_id: "op-2",
        author_addr: "bob/daemon",
        author_key: "k2",
        kind: "task_upsert",
        body: "接通 #1 的接口",
        created_at: now - 1_200_000,
      },
    ],
  };

  const html = mod.renderBoardDetailHtml(detail, { highlightSeq: 2 }, undefined, now);

  // Header & task summary count (1/3 done, no fake progress bar)
  assert.match(html, /阶段 2 黑板联调/);
  assert.match(html, /打通存储、daemon 和 Peerly 看板/);
  assert.doesNotMatch(html, /<progress\b/i);
  assert.match(html, /已完成 1 \/ 3/);
  assert.match(html, /data-board-action="archive"/);

  // Stall & pending banners with one-click starling://messages/... URLs
  assert.match(html, /data-board-banner="stall"/);
  assert.match(html, /data-board-banner="pending"/);
  assert.match(html, /data-open-url="starling:\/\/messages\/MSG-001"/);
  assert.match(html, /data-open-url="starling:\/\/messages\/MSG-002"/);

  // Waiting edge
  assert.match(html, /data-board-waiting="1"/);
  assert.match(html, /alice\/ui 等待 bob\/daemon/);
  assert.match(html, /board-waiting-edge is-stale/);

  // Tasks: compact done row, active row with live doing/conflict/error (no branch clutter), clickable open button, unavailable reason
  assert.match(html, /data-board-conflict="1"/);
  assert.match(html, /alice\/ui/);
  assert.match(html, /编辑 src\/daemon\/board\.rs/);
  assert.doesNotMatch(html, /feat\/board-phase2/);
  assert.match(html, /clippy warning/);
  assert.match(html, /data-board-session="t-storage"/);
  assert.match(html, /data-board-session="t-daemon"/);
  assert.doesNotMatch(html, /data-board-session="t-remote"/);
  assert.match(html, /会话已离线/);

  // Click-to-open URLs
  assert.equal(mod.taskOpenUrl(detail.tasks[0]), "codex://threads/thread-99");
  assert.equal(mod.taskOpenUrl(detail.tasks[1]), "starling://messages/MSG-OPEN-1");
  assert.equal(mod.taskOpenUrl(detail.tasks[2]), null);

  // #seq timeline, clickable #seq refs, highlighted target, attachment file name
  assert.match(html, /id="board-seq-1"/);
  assert.match(html, /id="board-seq-2"/);
  assert.match(html, /board-event-row is-target" id="board-seq-2"/);
  assert.match(html, /<button[^>]*data-board-seq="1"[^>]*>#1<\/button>/);
  assert.match(html, /schema\.sql/);
  assert.match(html, /<textarea[^>]*data-board-comment="b-1"/);
  assert.match(html, /data-board-action="comment"[^>]*>发送</);
  assert.match(html, /发送后立即写入黑板/);
  const archived = mod.renderBoardDetailHtml({ ...detail, board: { ...detail.board, state: "archived" } });
  assert.doesNotMatch(archived, /data-board-comment|data-board-action="comment"/);
});

test("workflow comment copy queues running stages even when stalled and sends immediately when idle or awaiting a decision", () => {
  const mod = loadBoardContext("zh");
  const detail = { board: { board_id: "one", state: "active" }, workflow: {}, has_running_stage: false };
  for (const stalled of [false, true]) {
    const running = mod.renderBoardDetailHtml({ ...detail, has_running_stage: true, stalled });
    if (stalled) assert.match(running, /data-board-banner="stall"/);
    assert.match(running, /data-board-action="comment"[^>]*>排队发送</);
    assert.match(running, /立即写入黑板，本阶段结束后交给调度者/);
  }

  const idle = mod.renderBoardDetailHtml(detail);
  assert.match(idle, /data-board-action="comment"[^>]*>发送</);
  assert.match(idle, /发送后立即交给调度者/);

  const pending = mod.renderBoardDetailHtml({
    ...detail,
    pending_decision: {
      seq: 7,
      items: [{ id: "q-1", title: "选择方案", options: [{ id: "a", label: "方案 A" }] }],
    },
  });
  assert.match(pending, /data-board-decision="1"/);
  assert.match(pending, /<textarea[^>]*data-board-comment="one"/);
  assert.match(pending, /data-board-action="comment"[^>]*>发送</);
  assert.match(pending, /立即交给调度者答疑，保留上方决策卡/);
});

for (const inputSeqs of [[1, 2, 10], [2, 10, 1]]) {
  test(`renderBoardDetailHtml renders newest floors first and preserves input order [${inputSeqs}]`, () => {
    const mod = loadBoardContext();
    const detail = { events: inputSeqs.map((seq) => ({ seq, body: `Post ${seq}` })) };

    const html = mod.renderBoardDetailHtml(detail);
    const renderedSeqs = Array.from(html.matchAll(/id="board-seq-(\d+)"/g), (match) => Number(match[1]));

    assert.deepEqual(renderedSeqs, [10, 2, 1]);
    assert.deepEqual(detail.events.map((ev) => ev.seq), inputSeqs);
  });
}

test("board.js switches cleanly between zh and en via peerlyI18n", () => {
  const mod = loadBoardContext("zh");
  const now = 1_750_000_000_000;
  const sampleBoards = [
    {
      board_id: "b-1",
      title: "Alpha",
      state: "active",
      updated_at: now - 60_000,
      done_tasks: 1,
      total_tasks: 2,
    },
    {
      board_id: "b-2",
      title: "Beta",
      state: "active",
      updated_at: now - 30 * 60 * 60 * 1000,
      done_tasks: 0,
      total_tasks: 1,
    },
  ];
  const sampleDetail = {
    board: sampleBoards[0],
    stalled: true,
    waiting: [{ from: "a", to: "b", message_id: "m1", sent_at: now }],
    tasks: [
      {
        board_id: "b-1",
        task_id: "t1",
        title: "Task 1",
        assignee: "a",
        state: "review",
        note: "",
        last_seq: 1,
        updated_at: now,
        conflict_with: ["b"],
      },
    ],
    events: [],
  };

  const zhList = mod.renderBoardListHtml(sampleBoards, {}, undefined, now);
  const zhDetail = mod.renderBoardDetailHtml(sampleDetail, {}, undefined, now);
  assert.match(zhList, /<h1>看板<\/h1>/);
  assert.match(zhDetail, /返回看板列表/);
  assert.match(zhDetail, /a 等待 b/);
  assert.match(zhDetail, /待验收/);

  mod.peerlyI18n.setLang("en");
  const enList = mod.renderBoardListHtml(sampleBoards, {}, undefined, now);
  const enDetail = mod.renderBoardDetailHtml(sampleDetail, {}, undefined, now);
  assert.match(enList, /<h1>Boards<\/h1>/);
  assert.match(enList, /Inactive \(24h\+ quiet\)/);
  assert.match(enDetail, /Back to boards/);
  assert.match(enDetail, /a waiting on b/);
  assert.match(enDetail, /Review/);
  assert.match(enDetail, /Same-cwd conflict: b/);
  assert.match(enDetail, /Board may be stalled/);
});

test("createBoardClient sends exact RPC payloads for list, archived toggle, detail, archive, and reopen", async () => {
  const mod = loadBoardContext("zh");
  const calls = [];
  const client = mod.createBoardClient({
    async call(op, args) {
      calls.push(JSON.parse(JSON.stringify({ op, args })));
      if (op === "boards") {
        return [
          {
            board_id: "b-1",
            title: "Sprint",
            state: args.include_archived ? "archived" : "active",
            updated_at: Date.now(),
            done_tasks: 1,
            total_tasks: 1,
          },
        ];
      }
      if (op === "board_detail") {
        return {
          board: {
            board_id: args.board_id,
            title: "Sprint",
            state: "active",
            updated_at: Date.now(),
            done_tasks: 1,
            total_tasks: 1,
          },
          tasks: [],
          events: [],
        };
      }
      if (op === "board") {
        return { board_id: args.board_id, seq: 2, kind: "archive" };
      }
      throw new Error(`unexpected op ${op}`);
    },
  });

  await client.refreshList();
  assert.deepEqual(calls[0], { op: "boards", args: { include_archived: false } });

  await client.toggleArchived();
  assert.deepEqual(calls[1], { op: "boards", args: { include_archived: true } });

  await client.openBoard("b-1");
  assert.deepEqual(calls[2], { op: "board_detail", args: { board_id: "b-1" } });

  await client.setArchived("b-1", true);
  assert.deepEqual(calls[3], {
    op: "board",
    args: {
      key: "cli:terminal",
      action: "archive",
      board_id: "b-1",
      archived: true,
    },
  });

  await client.setArchived("b-1", false);
  const reopenCall = calls.find(
    (c) => c.op === "board" && c.args.archived === false,
  );
  assert.deepEqual(reopenCall, {
    op: "board",
    args: {
      key: "cli:terminal",
      action: "archive",
      board_id: "b-1",
      archived: false,
    },
  });

  // Expanding/collapsing timeline events & auto-expanding on highlightSeq
  assert.equal(client.view().expandedSeqs.has(2), false);
  client.toggleEventExpanded(2);
  assert.equal(client.view().expandedSeqs.has(2), true);
  client.toggleEventExpanded(2);
  assert.equal(client.view().expandedSeqs.has(2), false);
  client.setHighlightSeq(3);
  assert.equal(client.view().expandedSeqs.has(3), true);
});

test("renderBoardMarkdown renders bold, italic, inline code, lists, code blocks, quotes, #seq refs, and escapes HTML", () => {
  const mod = loadBoardContext("zh");
  const md = [
    "**进度汇总**，参考 #2 和 `src/proto.rs`",
    "",
    "- 完成 `boards` 建表",
    "- 处理 *边界情况* 与 <script>alert(1)</script>",
    "",
    "> 注意：不要写冗余状态",
    "",
    "```rust",
    "let ok = true; // #99",
    "```",
  ].join("\n");
  const html = mod.renderBoardMarkdown(md);
  assert.match(html, /<strong>进度汇总<\/strong>/);
  assert.match(html, /<button type="button" class="board-seq-ref" data-board-seq="2">#2<\/button>/);
  assert.match(html, /<code class="board-inline-code">src\/proto\.rs<\/code>/);
  assert.match(html, /<ul class="board-md-list"><li>完成 <code class="board-inline-code">boards<\/code> 建表<\/li>/);
  assert.match(html, /<em>边界情况<\/em>/);
  assert.match(html, /&lt;script&gt;alert\(1\)&lt;\/script&gt;/);
  assert.doesNotMatch(html, /<script>/);
  assert.match(html, /<blockquote class="board-md-quote">注意：不要写冗余状态<\/blockquote>/);
  assert.match(html, /<pre class="board-md-pre"><code>let ok = true; \/\/ #99<\/code><\/pre>/);
});

test("board links render in published PR posts, expanded details and visible task notes", () => {
  const mod = loadBoardContext();
  const pr = "https://example.com/org/repo/pull/99";
  const note = `[PR](${pr})`;
  const html = mod.renderBoardDetailHtml({
    tasks: [
      { task_id: "assigned", state: "review", assignee: "alice", note },
      { task_id: "unassigned", state: "queued", note },
    ],
    events: [{ seq: 1, body: `已提交并创建 PR：${pr}\n- 分支：\`fix\` → \`main\`\n---\n<${pr}#123>，见 #1` }],
  }, { expandedSeqs: new Set([1]) });
  const anchor = (url, label) =>
    `<a class="board-md-link" href="${url}" target="_blank" rel="noopener noreferrer">${label}</a>`;
  assert.ok(html.includes(`已提交并创建 PR：${anchor(pr, pr)}`), "published PR URL is a link");
  assert.ok(html.includes(`${anchor(pr + "#123", pr + "#123")}，见 <button`));
  assert.ok(html.includes(`class="board-task-note">${anchor(pr, "PR")}</span>`));
  assert.ok(html.includes(`class="board-task-assignee">${anchor(pr, "PR")}</span>`));
  assert.deepEqual([...html.matchAll(/data-board-seq="(\d+)"[^>]*>#\d+<\/button>/g)].map(m => m[1]), ["1", "1"]);
});

test("board links preserve URL characters, escape labels and exclude punctuation and code", () => {
  const mod = loadBoardContext();
  const url = "http://example.com/wiki/Foo_(bar)?q=*fix*&n=2#123";
  const href = url.replace("&", "&amp;");
  const html = mod.renderBoardMarkdown([
    `**[<PR> & #9](${url})**，<${url}>。(${url}). 裸链接：${url}，见 #3`,
    `\`${url}\` [bad](javascript:alert(1)) <file:///tmp/a> data:text/plain,x`,
    "[bad](data:text/html,no) [empty](https://) <https:///path> <https://bad:port>",
    "\`\`\`", url, "\`\`\`",
  ].join("\n"));
  const hrefs = [...html.matchAll(/<a [^>]*href="([^"]+)"/g)].map(m => m[1]);
  assert.deepEqual(hrefs, Array(4).fill(href));
  assert.match(html, /&lt;PR&gt; &amp; #9<\/a><\/strong>/);
  assert.match(html, /#123<\/a>\)\./);
  assert.deepEqual([...html.matchAll(/data-board-seq="(\d+)"/g)].map(m => m[1]), ["3"]);
  assert.ok(html.includes(`<code class="board-inline-code">${href}</code>`));
  assert.ok(html.includes(`<pre class="board-md-pre"><code>${href}</code></pre>`));
  const wrapped = mod.renderSeqBody("**PR: https://example.com/pr** [http://[::1]/wiki/Dog's_(life)]");
  assert.match(wrapped, /<strong>PR: <a [^>]*href="https:\/\/example.com\/pr"[^>]*>[^<]+<\/a><\/strong>/);
  assert.match(wrapped, /href="http:\/\/\[::1\]\/wiki\/Dog&#39;s_\(life\)"[^>]*>[^<]+<\/a>\]/);
});

test("external clicks bypass collapsible and session rows while #seq still expands and scrolls", async () => {
  const url = "https://example.com/org/repo/pull/99#123";
  for (const desktop of [false, true]) {
    const mod = loadBoardContext();
    const listeners = {};
    const scrolls = [];
    const pane = {
      addEventListener(name, handler) { listeners[name] = handler; },
      querySelector(id) { return { scrollIntoView() { scrolls.push(id); } }; },
    };
    mod.document = {
      querySelector(selector) { return selector === "#board-content" ? pane : null; },
      addEventListener() {},
    };
    const messages = [];
    const sessions = [];
    const notices = [];
    let opened = true;
    const board = mod.mountBoard({
      nativeBridge: desktop && { postMessage(msg) { messages.push({ ...msg }); return opened; } },
      toast: (...args) => notices.push(args),
      openUrl: value => sessions.push(value),
      call: async () => ({ tasks: [{ task_id: "t", can_open: true, open_message_id: "m" }] }),
    });
    async function click(elements) {
      let prevented = false;
      await listeners.click({
        target: { closest: selector => elements[selector] },
        preventDefault() { prevented = true; },
      });
      return prevented;
    }
    const row = { ".board-event-row.is-collapsible": { dataset: { seqRow: "9" } } };
    const task = { "[data-board-session]": { dataset: { boardSession: "t" } } };
    const link = { "a.board-md-link": { href: url } };
    await click({ "[data-board-id]": { dataset: { boardId: "b" } } });
    assert.equal(await click({ ...row, ...link }), desktop);
    assert.equal(await click({ ...task, ...link }), desktop);
    assert.deepEqual(messages, desktop ? Array(2).fill({ op: "openExternalUrl", url }) : []);
    assert.deepEqual(sessions, []);
    assert.equal(board.view().expandedSeqs.size, 0);
    assert.deepEqual(notices, []);
    if (desktop) {
      opened = false;
      await click({ ...row, ...link });
      assert.equal(notices.length, 1);
      assert.equal(board.view().expandedSeqs.size, 0);
    }
    await click({ ...row, "[data-board-seq]": { dataset: { boardSeq: "3" } } });
    assert.equal(board.view().highlightSeq, 3);
    assert.deepEqual([...board.view().expandedSeqs], [3]);
    assert.deepEqual(scrolls, ["#board-seq-3"]);
    await click(task);
    assert.deepEqual(sessions, ["starling://messages/m"]);
  }
});

test("task composer shows one input above the project and workflow choices", () => {
  const items = [{ board_id: "active", state: "active", updated_at: Date.now() }];
  const projects = [{ name: "app" }];
  const workflows = [{ id: "build", name: "Build", stages: [{ name: "Hidden stage", model: "hidden-model" }] }];
  for (const lang of ["zh", "en"]) {
    const mod = loadBoardContext(lang);
    const opts = { creating: true, showArchived: true, projects,
      createForm: { project: "app", workflowId: "build", workflows, openDd: "create-workflow", title: "draft\n</textarea>" } };
    const html = mod.renderBoardListHtml(items, opts);
    assert.equal((html.match(/<(?:textarea|input)\b/g) || []).length, 1);
    assert.match(html, /board-back-btn[^>]*data-board-action="toggle-create"/);
    assert.match(html, /board-create-center[\s\S]*data-board-create="1"/);
    assert.match(html, /<textarea\b[^>]*\brows="5"/);
    assert.match(html, /<textarea[^>]*data-create-field="title"[^>]*>[\s\S]*draft\n&lt;\/textarea&gt;<\/textarea>/);
    assert.match(html, /<\/textarea>[\s\S]*board-create-bar[\s\S]*data-board-dd="create-project"[\s\S]*data-board-dd="create-workflow"[\s\S]*data-board-action="submit-create"/);
    assert.match(html, lang === "en" ? /Project: app/ : /项目: app/);
    assert.doesNotMatch(html, /board-list-header|data-board-group|toggle-archived|class="board-empty"|wf-pipe|wf-inspector|data-wf-loop|Hidden stage|hidden-model/);
    assert.match(html, /data-board-action="create-pick-workflow" data-val=""/);
    assert.match(html, /aria-selected="true" data-board-action="create-pick-workflow" data-val="build"/);
    const stale = mod.renderBoardListHtml([], { ...opts, createForm: { ...opts.createForm, workflows: [] } });
    assert.match(stale, /data-board-action="submit-create" disabled/);
    assert.match(stale, /role="alert"[^>]*>[^<]*build/);
    assert.match(stale, /draft\n&lt;\/textarea&gt;/);
    const empty = mod.renderBoardListHtml([], { ...opts, projects: [] });
    assert.match(empty, /board-create-center[\s\S]*board-empty-sub/);
    assert.doesNotMatch(empty, /submit-create|toggle-archived|class="board-empty"/);
  }
});

test("task composer uses the viewport scroll limit and a single blue focus ring", () => {
  const input = rule(".board-create-input");
  assert.match(input, /min-height:\s*120px;/);
  assert.match(input, /max-height:\s*min\(48vh, 360px\);/);
  assert.match(input, /overflow-y:\s*auto;/);
  assert.match(input, /border:\s*0;/);
  assert.match(rule(".board-create-input:focus"), /box-shadow:\s*none;/);
  assert.doesNotMatch(input + rule(".board-create-input:focus"), /\boutline:/);
  assert.match(projectsCss, /@media \(forced-colors: active\)\s*\{[^}]*textarea:focus[^}]*outline:\s*1px solid Highlight;/);
  assert.match(rule(".board-create-card"), /max-width:\s*720px;/);
  const focus = rule(".board-create-card:focus-within");
  assert.match(focus, /border-color:\s*var\(--accent\);/);
  assert.match(focus, /box-shadow:\s*0 0 0 [1-9]/);
  assert.match(rule(".board-create-bar .primary"), /background:\s*var\(--accent\);/);
  assert.match(rule(".board-create-pickers .board-dd-trigger"), /background:\s*var\(--sidebar\);/);
});

test("task composer submits only retained screenshots and keeps the draft after either request fails", async t => {
  const uploads = [], starts = [], notices = [];
  let failure = "upload";
  const kept = new File(["retained screenshot"], "保留.png", { type: "image/png" });
  const removed = new File(["removed screenshot"], "removed.gif", { type: "image/gif" });
  const attachment = { name: kept.name, size: kept.size, hash: "b".repeat(64) };
  const { board, pane, click, listeners, mod, writes } = mountPollingBoard(t, async (op, payload) => {
    if (op === "boards") return [];
    assert.equal(op, "board_start");
    starts.push(JSON.parse(JSON.stringify(payload)));
    if (failure === "start") throw Error("start failed");
    return { board: { board_id: "started", title: payload.title }, tasks: [], events: [] };
  }, [], {
    getProjects: () => [{ name: "app" }],
    loadWorkflows: async () => [],
    toast: (...args) => notices.push(args),
    async uploadBoardImage(file) {
      uploads.push(file);
      if (failure === "upload") throw Error("upload failed");
      return attachment;
    },
  });
  mod.FileReader = class {
    readAsDataURL(file) {
      this.result = "data:" + file.type + ";base64,aW1hZ2U=";
      queueMicrotask(() => this.onload());
    }
  };
  const input = {
    dataset: { createField: "title" }, style: {}, scrollHeight: 120,
    selectionStart: 2, selectionEnd: 3, selectionDirection: "forward",
    closest: s => s === "[data-board-create]",
    focus() {}, setSelectionRange(...range) { assert.deepEqual(range, [2, 3, "forward"]); },
  };
  const thumb = {};
  pane.querySelector = s => s === ".board-create-input" ? input : s === '[data-create-image="0"]' ? thumb : null;
  const action = (boardAction, index) => click(s =>
    s === "[data-board-action]" ? { dataset: { boardAction, imageIndex: index } } : null);
  function transfer(type, data) {
    let prevented = false;
    listeners[type]({ target: input, [type === "paste" ? "clipboardData" : "dataTransfer"]: data,
      preventDefault() { prevented = true; } });
    return prevented;
  }
  await action("toggle-create");
  input.value = "文字";
  listeners.input({ target: input });
  assert.equal(transfer("paste", { files: [], items: [{ kind: "string", type: "text/plain" }] }), false);
  assert.equal(transfer("dragover", { types: ["Files"] }), true);
  assert.equal(transfer("paste", { items: [{ kind: "file", getAsFile: () => removed }] }), true);
  assert.equal(transfer("drop", { files: [kept] }), true);
  await action("create-remove-image", 1);
  await action("create-remove-image", 0);
  assert.doesNotMatch(writes.at(-1), /board-create-images|board-create-thumb/);
  assert.equal(transfer("paste", { files: [removed, kept] }), true);
  await action("create-remove-image", 0);
  assert.deepEqual(uploads, []);
  for (failure of ["upload", "start", null]) {
    const submit = action("submit-create");
    assert.match(writes.at(-1), /data-board-action="submit-create" disabled/);
    await action("submit-create");
    await submit;
    if (failure) {
      const html = writes.at(-1);
      assert.match(thumb.src, /^data:image\/png;/);
      assert.match(html, /board-create-images[\s\S]*<textarea[^>]*>\s*文字<\/textarea>/);
      assert.match(rule(".board-create-images"), /border-bottom:\s*1px solid/);
      assert.doesNotMatch(html, /removed.gif|data-board-action="submit-create" disabled/);
      assert.deepEqual(notices.at(-1), [failure + " failed", true]);
    }
  }
  assert.deepEqual(uploads, [kept, kept, kept]);
  assert.deepEqual(starts, Array(2).fill({ project: "app", workflow_id: null, title: "文字", goal: "", stages: null, files: [attachment] }));
  assert.equal(board.view().selectedId, "started");
});

test("task composer grows, remeasures a redrawn draft and shrinks after resize or deletion", async (t) => {
  const mod = loadBoardContext();
  mod.window = new EventTarget();
  const listeners = {};
  let input;
  let textHeight = 120;
  const pane = {
    addEventListener(name, handler) { listeners[name] = handler; },
    set innerHTML(html) {
      input = html.includes('data-create-field="title"') ? {
        dataset: { createField: "title" },
        style: {},
        get scrollHeight() { return Math.max(textHeight, parseFloat(this.style.height) || 0); },
      } : null;
    },
    querySelector(selector) { return selector === ".board-create-input" ? input : null; },
    querySelectorAll() { return []; },
  };
  mod.document = {
    querySelector(selector) { return selector === "#board-content" ? pane : null; },
    addEventListener() {},
  };
  const board = mod.mountBoard({
    getProjects: () => [{ name: "app" }],
    loadWorkflows: async () => [],
    call: async () => [],
  });
  function click(boardAction) {
    const button = { dataset: { boardAction } };
    return listeners.click({ target: { closest: s => s === "[data-board-action]" ? button : null } });
  }
  function type(value, height) {
    input.value = value;
    textHeight = height;
    listeners.input({ target: input });
  }
  board.enter();
  t.after(() => board.leave());
  await click("toggle-create");
  assert.equal(input.style.height, "120px");
  type("a long draft that wraps ".repeat(60), 552);
  assert.equal(input.style.height, "552px");
  const beforeRedraw = input;
  await click("create-pick-workflow");
  assert.notEqual(input, beforeRedraw);
  assert.equal(input.style.height, "552px");
  textHeight = 276;
  mod.window.dispatchEvent(new Event("resize"));
  assert.equal(input.style.height, "276px");
  // In a 400px window this still exceeds 48vh. CSS must be free to scroll it.
  assert.notEqual(input.style.overflowY, "hidden");
  type("short", 120);
  assert.equal(input.style.height, "120px");
});
test("workflow stage confirm/advance strips render and call exact RPCs", async () => {
  const mod = loadBoardContext("zh");
  const stages = [
    { name: "方案", agent: "agy", model: "", instructions: "", confirm_before_next: true },
    { name: "Review", agent: "codex", model: "gpt-5.4", instructions: "", confirm_before_next: false },
  ];
  const confirmHtml = mod.renderBoardDetailHtml({
    board: { board_id: "b-wf", title: "测试", state: "active", done_tasks: 1, total_tasks: 1 },
    tasks: [
      { task_id: "stage-1", title: "方案", state: "done", assignee: "" },
    ],
    events: [],
    workflow: {
      project: "reason",
      workflow_id: "wf-1",
      workflow_name: "方案 → 开发 → Review",
      stages,
      current_stage: 0,
      awaiting_confirm: true,
    },
  });
  assert.doesNotMatch(confirmHtml, /data-board-banner="workflow-/);
  assert.match(confirmHtml, /class="board-stage-action is-primary" data-board-action="advance-next"/);
  assert.match(confirmHtml, /进入「Review」/);

  // Active running stage with awaiting_confirm=false should NOT show any advance button,
  // and unstarted queued placeholder rows on workflow boards stay hidden.
  const runningHtml = mod.renderBoardDetailHtml({
    board: { board_id: "b-wf-run", title: "运行中", state: "active", done_tasks: 0, total_tasks: 2 },
    tasks: [
      { task_id: "stage-1", title: "方案", state: "active", assignee: "fitz/s1" },
      { task_id: "stage-2", title: "Review", state: "queued", assignee: "", note: "Codex · gpt-5.4" },
    ],
    events: [],
    workflow: {
      project: "reason",
      workflow_id: "wf-1",
      workflow_name: "方案 → 开发 → Review",
      stages,
      current_stage: 0,
      awaiting_confirm: false,
    },
  });
  assert.doesNotMatch(runningHtml, /data-board-action="advance-next"/);
  assert.doesNotMatch(runningHtml, /data-board-banner="workflow-/);
  assert.match(runningHtml, /data-task-id="stage-1"/);
  assert.doesNotMatch(runningHtml, /data-task-id="stage-2"/);

  // Blocked Codex stage with sandbox network error renders inline button and modal when codex_sandbox_network is false
  const blockedNetDetail = {
    board: { board_id: "b-net", title: "提交 PR", state: "active", done_tasks: 4, total_tasks: 5 },
    tasks: [
      { task_id: "stage-5", title: "提交pr", state: "blocked", agent: "codex", assignee: "chunlin/codex-1", last_seq: 11, note: "Codex · gpt-6.2-astra" },
    ],
    events: [
      { seq: 11, author_addr: "chunlin/codex-1", kind: "task_upsert", body: "沙箱执行 git push 时无法解析 github.com", created_at: 2000 },
    ],
    workflow: {
      project: "reason",
      workflow_id: "wf-1",
      workflow_name: "常规开发流程",
      stages,
      current_stage: 4,
      awaiting_confirm: false,
    },
  };
  const netBlockedHtml = mod.renderBoardDetailHtml(blockedNetDetail, {
    hostAgentsReport: { codex_sandbox_network: false },
    sandboxNetModal: { boardId: "b-net", taskId: "stage-5", stageName: "提交pr", busy: false },
  });
  assert.match(netBlockedHtml, /data-board-action="open-sandbox-net-modal"/);
  assert.match(netBlockedHtml, /开启沙箱联网并重试/);
  assert.match(netBlockedHtml, /data-board-modal="sandbox-net"/);
  assert.match(netBlockedHtml, /data-board-action="confirm-sandbox-net-modal"/);
  assert.match(netBlockedHtml, /<span class="board-event-author">chunlin · Codex<\/span>/);
  assert.doesNotMatch(netBlockedHtml, /<span class="board-event-author">chunlin\/codex-1<\/span>/);

  const netAllowedHtml = mod.renderBoardDetailHtml(blockedNetDetail, {
    hostAgentsReport: { codex_sandbox_network: true },
  });
  assert.doesNotMatch(netAllowedHtml, /data-board-action="open-sandbox-net-modal"/);
  assert.doesNotMatch(netAllowedHtml, /data-board-action="advance-bounce"/);
  assert.doesNotMatch(netAllowedHtml, /data-board-action="advance-next"/);

  // Summary/detail split by `---`: shows full summary + "展开详细分析" by default, reveals detail when expanded
  const splitDetail = {
    board: { board_id: "b-split", title: "公共 UI", state: "active", done_tasks: 1, total_tasks: 1 },
    tasks: [],
    events: [
      {
        seq: 3,
        author_addr: "chunlin/reason-agy-1",
        kind: "task_upsert",
        body: "**核心结论**\n1. 弹出菜单\n2. 图标按钮\n\n---\n\n## 详细逐文件分析\n这里是很长的细节",
        created_at: 3000,
      },
    ],
  };
  const splitCollapsed = mod.renderBoardDetailHtml(splitDetail);
  assert.match(splitCollapsed, /has-split/);
  assert.match(splitCollapsed, /<ol class="board-md-list"><li>弹出菜单<\/li><li>图标按钮<\/li><\/ol>/);
  assert.match(splitCollapsed, /展开详细分析/);
  assert.doesNotMatch(splitCollapsed, /这里是很长的细节/);

  const splitExpanded = mod.renderBoardDetailHtml(splitDetail, { expandedSeqs: new Set([3]) });
  assert.match(splitExpanded, /收起详细分析/);
  assert.match(splitExpanded, /这里是很长的细节/);

  // Empty initial meta / task_upsert events should not clutter the #seq timeline
  const emptySetupHtml = mod.renderBoardDetailHtml({
    board: { board_id: "b-empty", title: "新任务", state: "active", done_tasks: 0, total_tasks: 2 },
    tasks: [{ task_id: "stage-1", title: "出方案", state: "queued", assignee: "" }],
    events: [
      { seq: 1, author_addr: "chunlin/terminal", kind: "meta", body: "", created_at: 1000 },
      { seq: 2, author_addr: "chunlin/terminal", kind: "task_upsert", body: "   ", created_at: 1001 },
    ],
  });
  assert.doesNotMatch(emptySetupHtml, /id="board-seq-1"/);
  assert.doesNotMatch(emptySetupHtml, /id="board-seq-2"/);
  assert.match(emptySetupHtml, /黑板上还没有记录/);

  const calls = [];
  const client = mod.createBoardClient({
    async call(op, args) {
      calls.push({ op, args });
      if (op === "board_advance") return { board: { board_id: args.board_id, title: "t", state: "active" }, tasks: [], events: [] };
      if (op === "boards") return [];
      return {};
    },
  });
  await client.advanceBoard("b-new", "bounce");
  const adv = JSON.parse(JSON.stringify(calls.find((c) => c.op === "board_advance")));
  assert.deepEqual(adv, { op: "board_advance", args: { board_id: "b-new", action: "bounce" } });
});

test("board auth error renders persistent detail banner, list flag, and recoverBoardAuth RPC", async () => {
  const mod = loadBoardContext("zh");
  const listHtml = mod.renderBoardListHtml([
    {
      board_id: "b-auth",
      title: "看板任务",
      state: "active",
      done_tasks: 1,
      total_tasks: 2,
      auth_error: true,
      updated_at: 2000,
    },
  ]);
  assert.match(listHtml, /data-board-flag="auth-error"/);

  const authDetail = {
    board: { board_id: "b-auth", title: "看板任务", state: "active", done_tasks: 1, total_tasks: 2, auth_error: true },
    tasks: [],
    events: [],
    stalled: true,
    auth_error: {
      agent: "codex",
      message: "unauthorized: Your access token could not be refreshed.",
      session: "chunlin/starling-codex-lead",
      at: 2000,
    },
  };
  const bannerHtml = mod.renderBoardDetailHtml(authDetail, { recoveringAuth: false });
  assert.match(bannerHtml, /data-board-banner="auth-error"/);
  assert.match(bannerHtml, /data-board-action="recover-auth"/);
  assert.doesNotMatch(bannerHtml, /data-board-banner="stall"/);

  const busyHtml = mod.renderBoardDetailHtml(authDetail, { recoveringAuth: true });
  assert.match(busyHtml, /data-board-action="recover-auth" disabled/);

  const archivedHtml = mod.renderBoardDetailHtml({
    ...authDetail,
    board: { ...authDetail.board, state: "archived" },
  });
  assert.doesNotMatch(archivedHtml, /data-board-banner="auth-error"/);

  const calls = [];
  const client = mod.createBoardClient({
    async call(op, args) {
      calls.push({ op, args });
      if (op === "board_recover_auth") {
        return { board: { board_id: args.board_id, title: "看板任务", state: "active", auth_error: false }, tasks: [], events: [] };
      }
      if (op === "boards") return [];
      return {};
    },
  });
  await client.recoverBoardAuth("b-auth");
  const recoverCall = JSON.parse(JSON.stringify(calls.find((c) => c.op === "board_recover_auth")));
  assert.deepEqual(recoverCall, { op: "board_recover_auth", args: { board_id: "b-auth" } });
});

test("decision cards wrap within their columns and align controls with the first title line", () => {
  const card = rule(".board-decision-card");
  assert.match(card, /^\s*white-space:\s*normal;/m);
  assert.match(card, /^\s*justify-content:\s*flex-start;/m);
  assert.match(card, /^\s*min-width:\s*0;/m);
  assert.match(card, /^\s*font-weight:\s*400;/m);
  assert.match(rule(".board-decision-options"), /^\s*flex-direction:\s*column;/m);
  assert.match(rule(".board-decision-item-title"), /overflow-wrap:\s*break-word;/);
  assert.match(rule(".board-decision-item-context"), /overflow-wrap:\s*break-word;/);

  const desc = rule(".board-decision-card-desc");
  assert.match(desc, /^\s*min-width:\s*0;/m);
  assert.match(desc, /^\s*font-weight:\s*400;/m);
  assert.match(desc, /^\s*overflow-wrap:\s*anywhere;/m);

  const head = rule(".board-decision-card-head");
  assert.match(head, /^\s*align-items:\s*flex-start;/m);
  assert.match(head, /^\s*width:\s*100%;/m);
  assert.match(head, /^\s*min-width:\s*0;/m);
  const title = rule(".board-decision-card-title");
  assert.match(title, /^\s*line-height:\s*20px;/m);
  assert.match(title, /^\s*overflow-wrap:\s*break-word;/m);
  assert.match(rule(".board-decision-radio"), /margin-top:\s*2\.5px;/);

  const cardBadge = rule(".board-decision-card-head > .board-decision-rec-badge");
  assert.match(cardBadge, /^\s*line-height:\s*14px;/m);
  assert.match(cardBadge, /^\s*margin-top:\s*1px;/m);
  assert.doesNotMatch(rule(".board-decision-rec-badge"), /(?:^|;)\s*(?:line-height|margin-top)\s*:/);
});

test("board decision card renders step-by-step per-issue deck, collapsible custom option, omits synthetic card on blocked without pending_decision, and submits answers", async () => {
  const mod = loadBoardContext();
  const detailWithDecision = {
    board: {
      board_id: "b-dec",
      title: "Workflow migration",
      state: "active",
      done_tasks: 1,
      total_tasks: 3,
      has_pending_decision: true,
      pending_count: 1,
    },
    tasks: [{ task_id: "stage-2", title: "Review", state: "blocked", assignee: "chunlin/codex" }],
    events: [
      {
        seq: 9,
        author_addr: "chunlin/codex",
        kind: "task_upsert",
        body: "2 blocking items remain",
        control: { task_id: "stage-2", state: "blocked" },
        created_at: 2000,
      },
      {
        seq: 10,
        author_addr: "chunlin/lead",
        kind: "decision",
        body: "有 2 项评审问题需要决定",
        control: {
          ref_seq: 9,
          task_id: "stage-2",
          items: [
            {
              id: "q-1",
              title: "Old board template fallback",
              context: "Should deleted templates fall back to bare ID?",
              options: [
                { id: "opt-1", label: "Remove bare ID fallback", description: "Keep saved board stages", recommended: true },
                { id: "opt-2", label: "Keep bare ID fallback", description: "Preserve legacy lookup", recommended: false },
              ],
            },
            {
              id: "q-2",
              title: "Draft revision handling",
              context: "Should refresh overwrite unsaved draft revision?",
              options: [
                { id: "opt-1", label: "Lock baseline revision", description: "Prevent silent overwrite", recommended: true },
                { id: "opt-2", label: "Auto-sync revision", description: "Adopt latest", recommended: false },
              ],
            },
          ],
        },
        created_at: 3000,
      },
    ],
    pending_decision: {
      seq: 10,
      author_addr: "chunlin/lead",
      created_at: 3000,
      ref_seq: 9,
      task_id: "stage-2",
      items: [
        {
          id: "q-1",
          title: "Old board template fallback",
          context: "Should deleted templates fall back to bare ID?",
          options: [
            { id: "opt-1", label: "Remove bare ID fallback", description: "Keep saved board stages", recommended: true },
            { id: "opt-2", label: "Keep bare ID fallback", description: "Preserve legacy lookup", recommended: false },
          ],
        },
        {
          id: "q-2",
          title: "Draft revision handling",
          context: "Should refresh overwrite unsaved draft revision?",
          options: [
            { id: "opt-1", label: "Lock baseline revision", description: "Prevent silent overwrite", recommended: true },
            { id: "opt-2", label: "Auto-sync revision", description: "Adopt latest", recommended: false },
          ],
        },
      ],
    },
  };

  const listHtml = mod.renderBoardListHtml([detailWithDecision.board]);
  assert.match(listHtml, /board-row-flag is-decision/);

  // Step 1 renders item 1, stepper 1 / 2, collapsed custom card (no textarea yet), and Next button
  const step1Html = mod.renderBoardDetailHtml(detailWithDecision);
  assert.match(step1Html, /data-board-decision="1"/);
  assert.match(step1Html, /data-decision-mode="deck"/);
  assert.match(step1Html, /data-decision-step="0"/);
  assert.match(step1Html, /Old board template fallback/);
  assert.match(step1Html, /1 \/ 2/);
  assert.match(step1Html, /data-item-id="q-1"[^>]*data-option-id="opt-1"[^>]*aria-pressed="true"/);
  assert.match(step1Html, /data-board-action="decision-select-custom"[^>]*aria-expanded="false"/);
  assert.doesNotMatch(step1Html, /data-decision-input="custom"/);
  assert.match(step1Html, /data-board-action="decision-next"/);
  assert.match(step1Html, /data-board-seq="9"/);

  // Step 2 with custom option selected expands textarea and shows Submit button
  const drafts = new Map([
    [
      "b-dec:10",
      {
        stepIndex: 1,
        answers: {
          "q-1": { mode: "option", optionId: "opt-1", customInput: "" },
          "q-2": { mode: "custom", optionId: "", customInput: "Show conflict banner" },
        },
        busy: false,
      },
    ],
  ]);
  const step2Html = mod.renderBoardDetailHtml(detailWithDecision, { decisionDrafts: drafts });
  assert.match(step2Html, /data-decision-step="1"/);
  assert.match(step2Html, /Draft revision handling/);
  assert.match(step2Html, /2 \/ 2/);
  assert.match(step2Html, /data-board-action="decision-select-custom"[^>]*aria-expanded="true"/);
  assert.match(step2Html, /data-decision-input="custom"[^>]*data-item-id="q-2"/);
  assert.match(step2Html, /Show conflict banner<\/textarea>/);
  assert.match(step2Html, /data-board-action="decision-prev"/);
  assert.match(step2Html, /data-board-action="decision-submit"/);

  // Blocked workflow task without pending_decision renders no synthetic decision card or manual breakdown button
  // (the background Lead Agent automatically handles auto-bounce or posts structured per-issue decision cards).
  const blockedWithoutDecisionHtml = mod.renderBoardDetailHtml({
    board: { board_id: "b-fb", title: "Blocked flow", state: "active" },
    workflow: { project: "starling", workflow_name: "default", stages: [] },
    tasks: [{ task_id: "stage-2", title: "Review", state: "blocked", assignee: "chunlin/codex" }],
    events: [
      {
        seq: 7,
        author_addr: "chunlin/codex",
        kind: "task_upsert",
        body: "1. Lock migration race\n---\nDetailed trace",
        control: { task_id: "stage-2", state: "blocked" },
        created_at: 2000,
      },
    ],
  });
  assert.doesNotMatch(blockedWithoutDecisionHtml, /data-board-decision="1"/);
  assert.doesNotMatch(blockedWithoutDecisionHtml, /needs_breakdown|decision-breakdown|fallback-bounce|fallback-continue/);

  // Client decideBoard sends board_decide RPC with per-issue answers
  const calls = [];
  const client = mod.createBoardClient({
    async call(op, args) {
      calls.push({ op, args });
      if (op === "board_decide") {
        return { board: { board_id: args.board_id, title: "Workflow migration", state: "active" }, tasks: [], events: [] };
      }
      if (op === "boards") return [];
      return {};
    },
  });
  await client.decideBoard({
    boardId: "b-dec",
    decisionSeq: 10,
    answers: [
      { item_id: "q-1", item_title: "Old board template fallback", option_id: "opt-1", option_label: "Remove bare ID fallback", custom_input: "" },
      { item_id: "q-2", item_title: "Draft revision handling", option_id: null, option_label: null, custom_input: "Show conflict banner" },
    ],
  });
  const req = JSON.parse(JSON.stringify(calls.find((c) => c.op === "board_decide")));
  assert.deepEqual(req, {
    op: "board_decide",
    args: {
      board_id: "b-dec",
      decision_seq: 10,
      ref_seq: null,
      answers: [
        { item_id: "q-1", item_title: "Old board template fallback", option_id: "opt-1", option_label: "Remove bare ID fallback", custom_input: "" },
        { item_id: "q-2", item_title: "Draft revision handling", option_id: null, option_label: null, custom_input: "Show conflict banner" },
      ],
      option_id: null,
      option_label: null,
      custom_input: "",
    },
  });
});

test("board.js and projects.html stay compliant with strict CSP and wire #board-nav / #board-content", () => {
  assert.match(projectsHtml, /<script src="\/board\.js" defer><\/script>/);
  assert.match(projectsHtml, /id="board-nav"/);
  assert.match(projectsHtml, /id="board-content"/);
  assert.doesNotMatch(boardSource, /\sstyle="/);
  assert.doesNotMatch(boardSource, /\son(?:click|change|input|submit)=/i);
  assert.doesNotMatch(boardSource, /<select\b/i);
});

const proposalImages = [
  { name: "Overview.PNG", hash: "a".repeat(64) },
  { name: "Detail.webp", hash: "b".repeat(64) },
];

test("a collapsed proposal shows both image buttons outside its clipped content", () => {
  const mod = loadBoardContext("en");
  for (const body of ["Paragraph\n\n".repeat(80), "Proposal\n---\nHidden details"]) {
    const detail = {
      board: { board_id: "proposal", title: "Proposal" },
      events: [{ seq: 3, kind: "task_upsert", body, files: [
        ...proposalImages, { name: "notes.md" }, { name: "legacy.png" },
        { name: "bad.jpg", hash: "short" }, { name: "diagram.svg", hash: "c".repeat(64) },
      ] }],
    };
    const html = mod.renderBoardDetailHtml(detail);
    assert.match(html, /data-expanded="false"/);
    assert.match(html, /<code class="board-inline-code">diagram.svg<\/code><\/div>\s*<\/div>\s*<div class="board-event-images">/);
    assert.equal(html.match(/data-board-action="preview-image"/g)?.length, 2);
    for (const { name, hash } of proposalImages) {
      assert.ok(html.includes(`src="/api/boards/proposal/files/${hash}"`));
      assert.ok(html.includes(`data-image-name="${name}"`));
    }
    for (const name of ["notes.md", "legacy.png", "bad.jpg"]) {
      assert.ok(html.includes(`<code class="board-inline-code">${name}</code>`));
    }
    assert.doesNotMatch(html, /Hidden details/);
  }
});

test("image preview survives the polling redraw and closes when leaving the board", async () => {
  const mod = loadBoardContext("en");
  const paneHandlers = {}, keyHandlers = {};
  const pane = {
    addEventListener(name, fn) { paneHandlers[name] = fn; },
    querySelectorAll() { return []; },
  };
  let preview, poll;
  const body = { appendChild(el) { preview = el; } };
  mod.document = {
    body,
    querySelector(selector) {
      if (selector === "#board-content") return pane;
      if (selector === ".board-image-lightbox") return preview;
      return null;
    },
    addEventListener(name, fn) { keyHandlers[name] = fn; },
    createElement() {
      const button = { focus() {} }, img = { addEventListener() {} };
      return {
        setAttribute() {},
        querySelector(selector) { return selector === "button" ? button : img; },
        addEventListener() {},
        remove() { preview = null; },
      };
    },
  };
  mod.setInterval = (fn, ms) => { assert.equal(ms, 5000); poll = fn; };
  let reads = 0;
  const board = mod.mountBoard({
    async call(op, args) {
      if (op === "boards") return [];
      assert.equal(op, "board_detail");
      return { board: { board_id: args.board_id, title: "Proposal" }, events: [
        { seq: 3, body: `Revision ${++reads}`, files: proposalImages },
      ] };
    },
  });
  const click = (selector, dataset) => paneHandlers.click({ target: {
    closest(key) { return key === selector ? { dataset } : null; },
  } });
  const openImage = () => click("[data-board-action]", {
    boardAction: "preview-image", imageSrc: `/api/boards/one/files/${proposalImages[0].hash}`, imageName: "Overview.PNG",
  });
  board.enter();
  await click("[data-board-id]", { boardId: "one" });
  await new Promise(setImmediate);
  await openImage();
  assert.ok(preview, "preview is mounted on document.body");
  const opened = preview, beforePoll = pane.innerHTML;
  poll();
  await new Promise(setImmediate);
  assert.notEqual(pane.innerHTML, beforePoll);
  assert.equal(preview, opened);
  assert.equal(board.view().expandedSeqs.size, 0);
  keyHandlers.keydown({ key: "Escape", preventDefault() {} });
  assert.ok(!preview);
  await openImage();
  await click("[data-board-id]", { boardId: "two" });
  assert.ok(!preview);
  await openImage();
  await click("[data-board-action]", { boardAction: "back" });
  assert.ok(!preview);
  await click("[data-board-id]", { boardId: "one" });
  await openImage();
  board.leave();
  assert.ok(!preview);
});

function taskFloor(seq, task_id, state = "blocked") {
  return { seq, kind: "task_upsert", control: { task_id, state } };
}

function replyFloor(seq, control, body = "") {
  return { seq, kind: "decision_reply", control, body, author_addr: "owner/desktop", created_at: 2000 };
}

test("blocked tasks and answered decisions collapse the top decision panel so replies stay in the #seq timeline", () => {
  const mod = loadBoardContext();
  const detail = {
    board: { board_id: "b-collapse", title: "Decision history", state: "active" },
    workflow: {},
    tasks: ["A", "B"].map((task_id) => ({ task_id, state: "blocked" })),
    events: [taskFloor(7, "A"), taskFloor(8, "B")],
  };
  assert.equal(mod.resolveBoardDecisionView(detail, false, null), null);

  detail.events.push(replyFloor(9, { decision_seq: 6, option_label: "Use lock" }, "1. **Lock**：采用「Use lock」"));
  assert.equal(mod.resolveBoardDecisionView(detail, false, null), null);
  const html = mod.renderBoardDetailHtml(detail);
  assert.doesNotMatch(html, /class="board-decision-panel/);
  assert.doesNotMatch(html, /data-decision-resolved="1"/);
  assert.match(html, /id="board-seq-9"[\s\S]*Use lock/);
});

test("focused decision switches on reply, keeps the next card editable and rejects stale submissions", async (t) => {
  const mod = loadBoardContext("en");
  const listeners = {};
  const requests = [];
  const notices = [];
  let renders = 0;
  let html = "";
  const pane = {
    addEventListener(name, handler) { listeners[name] = handler; },
    querySelectorAll() { return []; },
    querySelector() { return null; },
    set innerHTML(value) { renders++; html = value; },
  };
  mod.document = {
    querySelector(selector) { return selector === "#board-content" ? pane : null; },
    addEventListener() {},
  };
  const pendingA = {
    seq: 7,
    task_id: "A",
    items: [{ id: "q-a", title: "Issue A", options: [{ id: "a", label: "Plan A", recommended: true }] }],
  };
  const pendingB = {
    seq: 8,
    task_id: "B",
    items: [{ id: "q-b", title: "Issue B", options: [{ id: "b", label: "Plan B", recommended: true }] }],
  };
  const detailA = {
    board: { board_id: "board" },
    workflow: {},
    tasks: [{ task_id: "A", state: "blocked" }],
    pending_decision: pendingA,
    events: [taskFloor(6, "A"), { seq: 7, kind: "decision", control: pendingA }],
  };
  const detailB = {
    ...detailA,
    pending_decision: pendingB,
    events: [
      ...detailA.events,
      { seq: 8, kind: "decision", control: pendingB },
      replyFloor(9, { decision_seq: 7, answers: [{ item_id: "q-a", item_title: "Issue A", custom_input: "Saved A" }] }, "Saved A"),
    ],
  };
  const done = {
    ...detailB,
    pending_decision: null,
    events: [
      ...detailB.events,
      replyFloor(
        10,
        { decision_seq: 8, answers: [{ item_id: "q-b", item_title: "Issue B", option_id: "b", option_label: "Plan B" }] },
        "Plan B",
      ),
    ],
  };
  let detail = detailA;
  let finishList;
  let delayList = false;
  const board = mod.mountBoard({
    toast: (...args) => notices.push(args),
    async call(op, args) {
      if (op === "boards") {
        if (delayList) return new Promise(resolve => { finishList = () => resolve([]); });
        return [];
      }
      if (op === "board_detail") return detail;
      assert.equal(op, "board_decide");
      requests.push(args);
      if (requests.length === 1) throw new Error("offline");
      detail = args.decision_seq === 7 ? detailB : done;
      return detail;
    },
  });
  function click(selector, dataset) {
    return listeners.click({ target: { closest: s => s === selector ? { dataset } : null } });
  }
  const submit = decisionKey => click("[data-board-action]", { boardAction: "decision-submit", decisionKey });
  const focus = decisionKey => {
    mod.document.activeElement = {
      closest: s => s === "[data-board-decision]" ? { dataset: { decisionKey } } : null,
    };
  };
  board.enter();
  t.after(() => board.leave());
  await click("[data-board-id]", { boardId: "board" });
  const keyA = "board:7";
  const keyB = "board:8";
  await click("[data-board-action]", { boardAction: "decision-select-custom", decisionKey: keyA, itemId: "q-a" });
  focus(keyA);
  listeners.input({ target: { dataset: { decisionInput: "custom", decisionKey: keyA, itemId: "q-a" }, value: "Saved A" } });
  const beforePoll = renders;
  await board.refresh();
  assert.equal(renders, beforePoll);
  const first = submit(keyA);
  assert.match(html, /data-board-action="decision-submit"[^>]*disabled/);
  await first;
  assert.deepEqual(notices.at(-1), ["offline", true]);
  assert.match(html, /Saved A<\/textarea>/);

  delayList = true;
  const retry = submit(keyA);
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(requests[1].decision_seq, 7);
  assert.equal(requests[1].answers[0].custom_input, "Saved A");
  assert.match(html, /data-decision-key="board:8"/);
  assert.match(html, /id="board-seq-9"[\s\S]*Saved A/);
  focus(keyB);
  const beforeList = renders;
  delayList = false;
  finishList();
  await retry;
  assert.equal(renders, beforeList);

  await submit(keyA);
  assert.equal(requests.length, 2);
  await submit(keyB);
  assert.equal(requests[2].decision_seq, 8);
  assert.equal(requests[2].answers[0].option_label, "Plan B");
  assert.doesNotMatch(html, /class="board-decision-panel/);
  assert.match(html, /id="board-seq-10"[\s\S]*Plan B/);
  assert.doesNotMatch(html, /data-board-action="decision-submit"|data-decision-input|data-option-id/);
  await submit(keyB);
  listeners.keydown({ target: { dataset: { decisionInput: "custom", decisionKey: keyB, itemId: "q-b" } },
    ctrlKey: true, key: "Enter", preventDefault() {} });
  assert.equal(requests.length, 3);
});

test("a poll that started before submission cannot restore the answered card", async () => {
  const mod = loadBoardContext();
  const pending = {
    seq: 7,
    task_id: "A",
    items: [{ id: "q-1", title: "Issue A", options: [{ id: "opt-1", label: "Keep A", recommended: true }] }],
  };
  const before = {
    board: { board_id: "b", head_seq: 7 },
    workflow: {},
    tasks: [{ task_id: "A", state: "blocked" }],
    pending_decision: pending,
    events: [{ seq: 7, kind: "decision", control: pending }],
  };
  const saved = {
    ...before,
    board: { board_id: "b", head_seq: 8 },
    pending_decision: null,
    events: [...before.events, replyFloor(8, { decision_seq: 7, custom_input: "Keep A" })],
  };
  let fetchDetail = () => before;
  const client = mod.createBoardClient({ call(op) {
    if (op === "board_detail") return fetchDetail();
    if (op === "board_decide") return saved;
    return [];
  } });
  await client.openBoard("b");
  let finishPoll;
  fetchDetail = () => new Promise(resolve => { finishPoll = resolve; });
  const poll = client.refreshDetail();
  await client.decideBoard({ boardId: "b", decisionSeq: 7, customInput: "Keep A" });
  finishPoll(before);
  await poll;
  const card = mod.resolveBoardDecisionView(client.view().detail, false, null);
  assert.equal(card, null);
  assert.equal(client.view().detail.board.head_seq, 8);
});

test("decision panel only surfaces image previews attached to the decision event itself", () => {
  const mod = loadBoardContext("zh");
  const hash1 = "a".repeat(64);
  const hash2 = "b".repeat(64);
  const hash3 = "c".repeat(64);
  const hash4 = "d".repeat(64);

  // 1. Decision event itself carries images (deduplicated by hash, non-images ignored); distinct images on ref_seq stay out of the decision card.
  const detailDirect = {
    board: { board_id: "b-img-1", title: "UI 方案", state: "active" },
    tasks: [{ task_id: "stage-1", title: "出方案", state: "blocked" }],
    events: [
      {
        seq: 3,
        author_addr: "chunlin/agy-1",
        kind: "task_upsert",
        body: "方案初稿",
        files: [
          { name: "ref-only.png", hash: hash4 },
          { name: "notes.md", hash: hash3 },
        ],
        created_at: 1000,
      },
      {
        seq: 4,
        author_addr: "chunlin/codex-lead",
        kind: "decision",
        body: "请选择界面方案",
        files: [
          { name: "ui-preview-1.png", hash: hash1 },
          { name: "ui-preview-1-dup.png", hash: hash1 },
          { name: "ui-preview-2.webp", hash: hash2 },
          { name: "notes.md", hash: hash3 },
        ],
        control: {
          question: "请确认两张界面图",
          ref_seq: 3,
          options: [{ id: "opt-1", label: "通过", recommended: true }],
        },
        created_at: 2000,
      },
    ],
    pending_decision: {
      seq: 4,
      ref_seq: 3,
      task_id: "stage-1",
      question: "请确认两张界面图",
      options: [{ id: "opt-1", label: "通过", recommended: true }],
    },
  };
  const directHtml = mod.renderBoardDetailHtml(detailDirect);
  const directPanel = directHtml.match(/<section[^>]*data-board-decision="1"[\s\S]*?<\/section>/)?.[0] || "";
  assert.match(directPanel, /data-decision-images="1"/);
  assert.equal((directPanel.match(/data-board-action="preview-image"/g) || []).length, 2);
  assert.match(directPanel, new RegExp(`/api/boards/b-img-1/files/${hash1}`));
  assert.match(directPanel, new RegExp(`/api/boards/b-img-1/files/${hash2}`));
  assert.doesNotMatch(directPanel, new RegExp(`/api/boards/b-img-1/files/${hash4}`));
  assert.doesNotMatch(directPanel, /notes\.md/);

  // 2. ref_seq carries proposal UI previews while the decision event itself carries none (e.g. backend/flow question):
  //    the decision card omits images, while the #7 timeline row still renders its own image previews.
  const detailRefOnly = {
    board: { board_id: "b-img-ref", title: "流程决策", state: "active" },
    tasks: [{ task_id: "stage-2", title: "方案 Review", state: "blocked" }],
    events: [
      {
        seq: 7,
        author_addr: "chunlin/agy-1",
        kind: "task_upsert",
        body: "修订方案",
        files: [
          { name: "ui-preview-1.png", hash: hash1 },
          { name: "ui-preview-2.png", hash: hash2 },
        ],
        created_at: 1000,
      },
      {
        seq: 9,
        author_addr: "chunlin/codex-rev",
        kind: "decision",
        body: "后端修正流向确认",
        control: {
          question: "这两处修正如何进入后续工作？",
          ref_seq: 7,
          options: [{ id: "opt-1", label: "带着修正进入实现", recommended: true }],
        },
        created_at: 2000,
      },
    ],
    pending_decision: {
      seq: 9,
      ref_seq: 7,
      task_id: "stage-2",
      question: "这两处修正如何进入后续工作？",
      options: [{ id: "opt-1", label: "带着修正进入实现", recommended: true }],
    },
  };
  const refOnlyHtml = mod.renderBoardDetailHtml(detailRefOnly);
  const refOnlyPanel = refOnlyHtml.match(/<section[^>]*data-board-decision="1"[\s\S]*?<\/section>/)?.[0] || "";
  assert.doesNotMatch(refOnlyPanel, /data-decision-images="1"/);
  assert.equal((refOnlyPanel.match(/data-board-action="preview-image"/g) || []).length, 0);
  const seq7Row = refOnlyHtml.match(/<article[^>]*id="board-seq-7"[\s\S]*?<\/article>/)?.[0] || "";
  assert.equal((seq7Row.match(/data-board-action="preview-image"/g) || []).length, 2);

  // 3. Earlier floor carries images, neither ref_seq nor decision carries images: decision panel omits images.
  const detailPrior = {
    board: { board_id: "b-img-2", title: "UI 方案", state: "active" },
    tasks: [{ task_id: "stage-1", title: "出方案", state: "blocked" }],
    events: [
      {
        seq: 3,
        author_addr: "chunlin/agy-1",
        kind: "task_upsert",
        body: "附界面图",
        files: [
          { name: "ui-preview-1.png", hash: hash1 },
          { name: "ui-preview-2.png", hash: hash2 },
        ],
        created_at: 1000,
      },
      {
        seq: 9,
        author_addr: "chunlin/agy-1",
        kind: "task_upsert",
        body: "blocked",
        created_at: 2000,
      },
      {
        seq: 10,
        author_addr: "chunlin/codex-lead",
        kind: "decision",
        body: "请决策",
        control: {
          question: "如何处理",
          ref_seq: 9,
          options: [{ id: "opt-1", label: "继续", recommended: true }],
        },
        created_at: 3000,
      },
    ],
    pending_decision: {
      seq: 10,
      ref_seq: 9,
      task_id: "stage-1",
      question: "如何处理",
      options: [{ id: "opt-1", label: "继续", recommended: true }],
    },
  };
  const priorHtml = mod.renderBoardDetailHtml(detailPrior);
  const priorPanel = priorHtml.match(/<section[^>]*data-board-decision="1"[\s\S]*?<\/section>/)?.[0] || "";
  assert.doesNotMatch(priorPanel, /data-decision-images="1"/);
});

test("workflow canvas skill compiler routes loop limits and stage confirmations through board decision without ask_user", () => {
  const bundleSource = fs.readFileSync(path.join(guiDir, "workflow-canvas.js"), "utf8");
  const ctx = vm.createContext({
    window: {},
    console,
    Date,
    Math,
    JSON,
    Set,
    Map,
    WeakMap,
    Array,
    Object,
    String,
    Number,
    Boolean,
    RegExp,
    Symbol,
    Error,
    Promise,
    setTimeout,
    clearTimeout,
  });
  vm.runInContext(bundleSource, ctx, { filename: "workflow-canvas.js" });
  const api = ctx.window.PeerlyWorkflowCanvas || ctx.PeerlyWorkflowCanvas;
  assert.equal(typeof api?.blocksToSkillMarkdown, "function");

  const blocks = [
    {
      id: "loop-1",
      type: "loop",
      name: "Review Loop",
      exitCondition: "Core requirements met",
      maxRounds: 2,
      onLimit: "pause",
      stages: [
        { id: "stage-1", name: "Plan", agent: "agy", model: "", instructions: "Keep user custom note", confirm: true },
        { id: "stage-2", name: "Review", agent: "codex", model: "gpt-5.4", instructions: "", confirm: false },
      ],
    },
  ];

  for (const lang of ["zh", "en"]) {
    const skill = api.blocksToSkillMarkdown("Dev Flow", blocks, lang);
    assert.doesNotMatch(skill, /ask_user/, `lang=${lang} must not emit forbidden ask_user tool call`);
    assert.match(skill, /decision/, `lang=${lang} must route owner decisions via board decision protocol`);
    assert.match(skill, /board\(post\)|board\(action:\s*"post"/, `lang=${lang} must reference board post action`);
    assert.match(skill, /Keep user custom note/);
  }
});

test("stalled workflow board renders advance-next recovery action unless archived or awaiting owner decision", () => {
  const mod = loadBoardContext("zh");
  const now = 1_710_000_000_000;
  const baseDetail = {
    board: {
      board_id: "b-stall-wf",
      title: "Workflow stall check",
      state: "active",
      done_tasks: 2,
      total_tasks: 2,
      updated_at: now - 900_000,
    },
    stalled: true,
    stall_since: now - 900_000,
    waiting: [{ from: "u/terminal", to: "u/lead", message_id: "m-wake", sent_at: now - 900_000, stalled: true }],
    tasks: [
      { board_id: "b-stall-wf", task_id: "stage-1", title: "Plan", assignee: "u/a1", state: "done", note: "" },
      { board_id: "b-stall-wf", task_id: "stage-2", title: "Review", assignee: "u/a2", state: "done", note: "" },
    ],
    events: [],
    workflow: {
      project: "starling",
      workflow_id: "wf-1",
      workflow_name: "Dev Flow",
      stages: [
        { name: "Plan", agent: "agy", instructions: "", confirm_before_next: false },
        { name: "Review", agent: "codex", instructions: "", confirm_before_next: false },
        { name: "Build", agent: "codex", instructions: "", confirm_before_next: false },
      ],
      current_stage: 1,
      awaiting_confirm: false,
      bounce_rounds: 0,
    },
  };

  const wfStallHtml = mod.renderBoardDetailHtml(baseDetail, {}, undefined, now);
  const stallBanner = wfStallHtml.match(/<div[^>]*data-board-banner="stall"[\s\S]*?<\/div>/)?.[0] || "";
  assert.ok(stallBanner, "expected stall banner to render");
  assert.match(stallBanner, /data-board-action="advance-next"/);

  // Ad-hoc board without an attached workflow omits `advance-next` in the stall banner.
  const noWfHtml = mod.renderBoardDetailHtml({ ...baseDetail, workflow: null }, {}, undefined, now);
  const noWfBanner = noWfHtml.match(/<div[^>]*data-board-banner="stall"[\s\S]*?<\/div>/)?.[0] || "";
  assert.ok(noWfBanner);
  assert.doesNotMatch(noWfBanner, /data-board-action="advance-next"/);

  // Archived workflow board omits `advance-next`.
  const archivedHtml = mod.renderBoardDetailHtml(
    { ...baseDetail, board: { ...baseDetail.board, state: "archived" } },
    {},
    undefined,
    now,
  );
  const archivedBanner = archivedHtml.match(/<div[^>]*data-board-banner="stall"[\s\S]*?<\/div>/)?.[0] || "";
  assert.doesNotMatch(archivedBanner, /data-board-action="advance-next"/);

  // Active pending decision omits `advance-next` so owner resolves the decision card instead.
  const withDecisionHtml = mod.renderBoardDetailHtml(
    {
      ...baseDetail,
      pending_decision: {
        seq: 5,
        author_addr: "u/lead",
        created_at: now - 1000,
        question: "Pick route",
        options: [{ id: "opt-1", label: "A", description: "", recommended: true }],
      },
    },
    {},
    undefined,
    now,
  );
  const decisionStallBanner = withDecisionHtml.match(/<div[^>]*data-board-banner="stall"[\s\S]*?<\/div>/)?.[0] || "";
  assert.doesNotMatch(decisionStallBanner, /data-board-action="advance-next"/);
});

test("savedCustomSkill recognizes legacy pre-decision generated loop skill so canvas edits regenerate skill on save", () => {
  const bundleSource = fs.readFileSync(path.join(guiDir, "workflow-canvas.js"), "utf8");
  const ctx = vm.createContext({
    window: {},
    console,
    Date,
    Math,
    JSON,
    Set,
    Map,
    WeakMap,
    Array,
    Object,
    String,
    Number,
    Boolean,
    RegExp,
    Symbol,
    Error,
    Promise,
    setTimeout,
    clearTimeout,
  });
  vm.runInContext(bundleSource, ctx, { filename: "workflow-canvas.js" });
  const api = ctx.window.PeerlyWorkflowCanvas || ctx.PeerlyWorkflowCanvas;
  assert.equal(typeof api?.savedCustomSkill, "function");
  assert.equal(typeof api?.blocksToPayload, "function");

  const initialBlocks = [
    {
      id: "loop-dev",
      type: "loop",
      name: "研发与 Review",
      exitCondition: "code review 通过，无问题",
      maxRounds: 3,
      onLimit: "pause",
      stages: [
        { id: "stage-1", name: "研发", agent: "codex", model: "gpt-6.2-astra", instructions: "按方案实现", confirm: false },
        { id: "stage-2", name: "code review", agent: "agy", model: "gemini-4-neon-medium", instructions: "评审 diff", confirm: false },
      ],
    },
    {
      id: "stage-3",
      type: "agent",
      stage: { id: "stage-3", name: "提交pr", agent: "codex", model: "gpt-6.2-sol", instructions: "创建 PR", confirm: false },
    },
  ];

  const legacySkill = [
    "# 工作流：常规开发流程",
    "",
    '请按以下流程，通过 `board(action: "dispatch", ...)` 依次派发各阶段执行：',
    "",
    "### 1. 循环：研发与 Review（最多 3 轮）",
    "- 退出条件：仅当完全满足「code review 通过，无问题」且无需修改时才标 `done` 跳出循环；只要评审/检查发现任何需修改、收窄或补充的问题，必须标 `blocked` 并列出修改清单，由调度者再次 `board(dispatch)` 循环第一步把意见发回**原会话**修改后再审。",
    "- 超限处理：满 3 轮仍未通过时，调用 `ask_user` 停下等主人人工决定。",
    '   1. **研发** (`task_id: "stage-1"`, `agent: "codex"`, model: "gpt-6.2-astra")',
    "   - 职责：按方案实现",
    '   2. **code review** (`task_id: "stage-2"`, `agent: "agy"`, model: "gemini-4-neon-medium")',
    "   - 职责：评审 diff",
    "",
    '2. **提交pr** (`task_id: "stage-3"`, `agent: "codex"`, model: "gpt-6.2-sol")',
    "   - 职责：创建 PR",
  ].join("\n");

  const workflow = {
    id: "wf-default-dev",
    name: "常规开发流程",
    skill: legacySkill,
    layout: JSON.stringify({ blocks: initialBlocks }),
  };

  const detectedCustom = api.savedCustomSkill(workflow, initialBlocks);
  assert.equal(detectedCustom, "", "legacy auto-generated workflow skill must not be misclassified as hand-edited customSkill");

  const editedBlocks = JSON.parse(JSON.stringify(initialBlocks));
  editedBlocks[1].stage.instructions = "创建 PR 并调用 pr_checks 等待 CI 全绿";
  const payload = api.blocksToPayload("wf-default-dev", "常规开发流程", editedBlocks, "zh", detectedCustom);
  assert.match(payload.skill, /pr_checks 等待 CI 全绿/);
  assert.doesNotMatch(payload.skill, /ask_user/);
});

test("decision panel anchors header badge to decision floor and falls back to decision summary when single-item context is empty", () => {
  const mod = loadBoardContext("zh");
  const detail = {
    board: { board_id: "b-self-contained", title: "输入框任务", state: "active" },
    tasks: [{ task_id: "stage-2", title: "方案 Review", state: "blocked" }],
    events: [
      {
        seq: 7,
        author_addr: "chunlin/agy-1",
        kind: "task_upsert",
        body: "6800 字方案全文",
        created_at: 1000,
      },
      {
        seq: 9,
        author_addr: "chunlin/codex-rev",
        kind: "decision",
        body: "1. 运行中输入框提示文案需确认\n2. 待拍板时新提问是否置顶需确认\n---\n逐行源码分析细节不应进入决策卡",
        control: {
          ref_seq: 7,
          task_id: "stage-2",
          items: [
            {
              id: "q-ux",
              title: "阶段运行中提交补充提问时如何提示？",
              context: "",
              options: [
                { id: "opt-1", label: "底部轻提示已排队", description: "阶段结束后自动转交", recommended: true },
                { id: "opt-2", label: "输入框旁常驻排队条数", description: "实时显示待处理条数", recommended: false },
              ],
            },
          ],
        },
        created_at: 2000,
      },
    ],
    pending_decision: {
      seq: 9,
      ref_seq: 7,
      task_id: "stage-2",
      items: [
        {
          id: "q-ux",
          title: "阶段运行中提交补充提问时如何提示？",
          context: "",
          options: [
            { id: "opt-1", label: "底部轻提示已排队", description: "阶段结束后自动转交", recommended: true },
            { id: "opt-2", label: "输入框旁常驻排队条数", description: "实时显示待处理条数", recommended: false },
          ],
        },
      ],
    },
  };

  const html = mod.renderBoardDetailHtml(detail);
  const panel = html.match(/<section[^>]*data-board-decision="1"[\s\S]*?<\/section>/)?.[0] || "";
  assert.match(panel, /class="board-seq-anchor board-decision-ref"[^>]*data-board-seq="9"/);
  assert.doesNotMatch(panel, /class="board-seq-anchor board-decision-ref"[^>]*data-board-seq="7"/);
  assert.match(panel, /<ol class="board-md-list"><li>运行中输入框提示文案需确认<\/li><li>待拍板时新提问是否置顶需确认<\/li><\/ol>/);
  assert.doesNotMatch(panel, /逐行源码分析细节不应进入决策卡/);
});
