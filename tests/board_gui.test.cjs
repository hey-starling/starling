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

test("board list rows align with group headings and retain their full-width hit area and divider", () => {
  const row = projectsCss.match(/^\.board-row\s*\{([^}]*)\}/m)?.[1] ?? "";
  assert.match(row, /(?:^|;)\s*padding:\s*12px 8px;[^}]*?padding-inline-start:\s*0;/);
  assert.match(row, /(?:^|;)\s*width:\s*100%;/);
  assert.match(row, /(?:^|;)\s*border-bottom:\s*1px solid var\(--line\);/);
  assert.match(row, /(?:^|;)\s*border-radius:\s*0;/);
  assert.doesNotMatch(row, /margin-inline(?:-start|-end)?:[^;]*-\d/);
  assert.doesNotMatch(projectsCss, /\.board-row::after\b/);
});

test("archive toggle text aligns with group headings in both states", () => {
  const toggle = projectsCss.match(/^\.board-archived-toggle-btn\s*\{([^}]*)\}/m)?.[1] ?? "";
  assert.match(toggle, /(?:^|;)\s*margin-left:\s*-8px;/);
  assert.match(toggle, /(?:^|;)\s*padding:\s*4px 8px;/);
  assert.match(toggle, /(?:^|;)\s*border:\s*0;/);
});

test("renderBoardDetailHtml renders progress, stall & pending banners, tasks with conflict/live/open info, waiting edges, and #seq timeline without any post box", () => {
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

  // #seq timeline, clickable #seq refs, highlighted target, attachment file name, no post box
  assert.match(html, /id="board-seq-1"/);
  assert.match(html, /id="board-seq-2"/);
  assert.match(html, /board-event-row is-target" id="board-seq-2"/);
  assert.match(html, /<button[^>]*data-board-seq="1"[^>]*>#1<\/button>/);
  assert.match(html, /schema\.sql/);
  assert.doesNotMatch(html, /<textarea|<input|<form/i);
});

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
  const projects = [{ name: "app", workflows: [
    { id: "build", name: "Build", stages: [{ name: "Hidden stage", model: "hidden-model" }] },
  ] }];
  for (const lang of ["zh", "en"]) {
    const mod = loadBoardContext(lang);
    const opts = { creating: true, showArchived: true, projects,
      createForm: { project: "app", workflowId: "build", title: "draft\n</textarea>" } };
    const html = mod.renderBoardListHtml(items, opts);
    assert.equal((html.match(/<(?:textarea|input)\b/g) || []).length, 1);
    assert.match(html, /board-back-btn[^>]*data-board-action="toggle-create"/);
    assert.match(html, /board-create-center[\s\S]*data-board-create="1"/);
    assert.match(html, /<textarea[^>]*data-create-field="title"[^>]*>[\s\S]*draft\n&lt;\/textarea&gt;<\/textarea>/);
    assert.match(html, /<\/textarea>[\s\S]*board-create-bar[\s\S]*data-board-dd="create-project"[\s\S]*data-board-dd="create-workflow"[\s\S]*data-board-action="submit-create"/);
    assert.match(html, lang === "en" ? /Project: app/ : /项目: app/);
    assert.doesNotMatch(html, /board-list-header|data-board-group|toggle-archived|class="board-empty"|wf-pipe|wf-inspector|data-wf-loop|Hidden stage|hidden-model/);
    const empty = mod.renderBoardListHtml([], { ...opts, projects: [] });
    assert.match(empty, /board-create-center[\s\S]*board-empty-sub/);
    assert.doesNotMatch(empty, /submit-create|toggle-archived|class="board-empty"/);
  }
});

test("task composer keeps the selected draft and retries the same board_start request", async (t) => {
  const mod = loadBoardContext("en");
  const listeners = {};
  const pane = {
    addEventListener(name, handler) { listeners[name] = handler; },
    querySelectorAll() { return []; },
  };
  mod.document = {
    querySelector(selector) { return selector === "#board-content" ? pane : null; },
    addEventListener() {},
  };
  const projects = [{ name: "first" }, { name: "second", workflows: [
    { id: "default", name: "Default" }, { id: "release", name: "Release" },
  ] }];
  const requests = [];
  const notices = [];
  let rejectStart;
  const board = mod.mountBoard({
    getProjects: () => projects,
    toast: (...args) => notices.push(args),
    async call(op, args) {
      if (op === "boards") return [];
      assert.equal(op, "board_start");
      requests.push(JSON.parse(JSON.stringify(args)));
      if (requests.length === 1) return new Promise((_, reject) => { rejectStart = reject; });
      return { board: { board_id: "started", title: args.title }, tasks: [], events: [] };
    },
  });
  function click(boardAction, val) {
    const button = { dataset: { boardAction, val } };
    return listeners.click({ target: {
      closest(selector) { return selector === "[data-board-action]" ? button : null; },
    } });
  }
  function type(value) {
    listeners.input({ target: { dataset: { createField: "title" }, value } });
  }
  board.enter();
  t.after(() => board.leave());
  await click("toggle-create");
  type(" \n ");
  await click("submit-create");
  assert.equal(requests.length, 0);
  assert.equal(notices.at(-1)[1], true);
  const title = "  fix checkout\n<keep> & verify  ";
  type(title);
  await click("create-pick-project", "second");
  assert.match(pane.innerHTML, /Default/);
  await click("create-pick-workflow", "release");
  assert.match(pane.innerHTML, /Release/);
  assert.match(pane.innerHTML, /  fix checkout\n&lt;keep&gt; &amp; verify  <\/textarea>/);
  const start = click("submit-create");
  assert.match(pane.innerHTML, /data-board-action="submit-create" disabled/);
  await click("submit-create");
  assert.equal(requests.length, 1);
  rejectStart(new Error("offline"));
  await start;
  assert.deepEqual(notices.at(-1), ["offline", true]);
  assert.doesNotMatch(pane.innerHTML, /data-board-action="submit-create" disabled/);
  await click("submit-create");
  const expected = { project: "second", workflow_id: "release", title, goal: "", stages: null };
  assert.deepEqual(requests, [expected, expected]);
  assert.equal(board.view().selectedId, "started");
  assert.match(pane.innerHTML, /board-detail-head/);
  assert.doesNotMatch(pane.innerHTML, /data-board-create/);
});

test("workflow stage confirm/advance strips render and call exact RPCs", async () => {
  const mod = loadBoardContext("zh");
  const projects = [
    {
      name: "reason",
      path: "/work/reason",
      workflows: [
        {
          id: "wf-1",
          name: "方案 → 开发 → Review",
          stages: [
            { name: "方案", agent: "agy", model: "", instructions: "", confirm_before_next: true },
            { name: "Review", agent: "codex", model: "gpt-5.4", instructions: "", confirm_before_next: false },
          ],
        },
      ],
    },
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
      stages: projects[0].workflows[0].stages,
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
      stages: projects[0].workflows[0].stages,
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
      stages: projects[0].workflows[0].stages,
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

test("board decision card renders step-by-step per-issue cards, collapsed custom option, breakdown prompt, and submits board_decide", async () => {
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
        body: "3 blocking items remain",
        control: { task_id: "stage-2", state: "blocked" },
        created_at: 2000,
      },
      {
        seq: 10,
        author_addr: "chunlin/lead",
        kind: "decision",
        body: "2 review issues",
        control: {
          ref_seq: 9,
          task_id: "stage-2",
          items: [
            {
              id: "q-1",
              title: "Old boards match original template only",
              context: "Delete global bare ID fallback?",
              options: [
                { id: "opt-1", label: "Drop bare ID fallback", description: "Use saved stages", recommended: true },
                { id: "opt-2", label: "Keep bare ID fallback", description: "Compat mode", recommended: false },
              ],
            },
            {
              id: "q-2",
              title: "Keep canvas draft on tab switch",
              context: "Preserve canvas state across tabs?",
              options: [
                { id: "opt-1", label: "Keep mounted", description: "Reuse draft", recommended: true },
                { id: "opt-2", label: "Prompt on leave", description: "Ask before leaving", recommended: false },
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
          title: "Old boards match original template only",
          context: "Delete global bare ID fallback?",
          options: [
            { id: "opt-1", label: "Drop bare ID fallback", description: "Use saved stages", recommended: true },
            { id: "opt-2", label: "Keep bare ID fallback", description: "Compat mode", recommended: false },
          ],
        },
        {
          id: "q-2",
          title: "Keep canvas draft on tab switch",
          context: "Preserve canvas state across tabs?",
          options: [
            { id: "opt-1", label: "Keep mounted", description: "Reuse draft", recommended: true },
            { id: "opt-2", label: "Prompt on leave", description: "Ask before leaving", recommended: false },
          ],
        },
      ],
    },
  };

  const listHtml = mod.renderBoardListHtml([detailWithDecision.board]);
  assert.match(listHtml, /board-row-flag is-decision/);

  // Step 1 renders stepper, recommended option pre-selected, custom input collapsed by default, and Next button
  const step1Html = mod.renderBoardDetailHtml(detailWithDecision);
  assert.match(step1Html, /data-board-decision="1"/);
  assert.match(step1Html, /data-decision-step="0"/);
  assert.match(step1Html, /aria-selected="true"[^>]*data-step-index="0"/);
  assert.match(step1Html, /aria-selected="false"[^>]*data-step-index="1"/);
  assert.match(step1Html, /data-option-id="opt-1"[^>]*aria-pressed="true"/);
  assert.match(step1Html, /data-board-action="decision-select-custom"[^>]*aria-expanded="false"/);
  assert.doesNotMatch(step1Html, /data-decision-input="custom"/);
  assert.match(step1Html, /data-board-action="decision-next"/);
  assert.match(step1Html, /data-board-seq="9"/);

  // Step 2 with custom mode selected expands textarea and shows Submit button
  const drafts = new Map([
    [
      "b-dec:10",
      {
        stepIndex: 1,
        busy: false,
        answers: {
          "q-1": { mode: "option", optionId: "opt-1", customInput: "" },
          "q-2": { mode: "custom", optionId: "", customInput: "Keep draft in memory" },
        },
      },
    ],
  ]);
  const step2Html = mod.renderBoardDetailHtml(detailWithDecision, { decisionDrafts: drafts });
  assert.match(step2Html, /data-decision-step="1"/);
  assert.match(step2Html, /data-board-action="decision-select-custom"[^>]*aria-expanded="true"/);
  assert.match(step2Html, /data-decision-input="custom"/);
  assert.match(step2Html, /data-board-action="decision-submit"/);

  // Blocked workflow without structured pending_decision shows breakdown action instead of generic bounce/continue
  const breakdownHtml = mod.renderBoardDetailHtml({
    board: { board_id: "b-fb", title: "Blocked flow", state: "active" },
    workflow: { project: "starling", workflow_name: "default", stages: [] },
    tasks: [{ task_id: "stage-2", title: "Review", state: "blocked", assignee: "chunlin/codex" }],
    events: [
      {
        seq: 7,
        author_addr: "chunlin/codex",
        kind: "task_upsert",
        body: "1. Issue A\n2. Issue B",
        control: { task_id: "stage-2", state: "blocked" },
        created_at: 2000,
      },
    ],
  });
  assert.match(breakdownHtml, /data-decision-mode="needs_breakdown"/);
  assert.match(breakdownHtml, /data-board-action="decision-breakdown"/);
  assert.doesNotMatch(breakdownHtml, /fallback-bounce/);

  // Client decideBoard sends structured per-item answers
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
      { item_id: "q-1", item_title: "Old boards", option_id: "opt-1", option_label: "Drop bare ID fallback", custom_input: "" },
      { item_id: "q-2", item_title: "Keep canvas draft", option_id: null, option_label: null, custom_input: "Keep in memory" },
    ],
  });
  const req = JSON.parse(JSON.stringify(calls.find((c) => c.op === "board_decide")));
  assert.deepEqual(req, {
    op: "board_decide",
    args: {
      board_id: "b-dec",
      decision_seq: 10,
      answers: [
        { item_id: "q-1", item_title: "Old boards", option_id: "opt-1", option_label: "Drop bare ID fallback", custom_input: "" },
        { item_id: "q-2", item_title: "Keep canvas draft", option_id: null, option_label: null, custom_input: "Keep in memory" },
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
