// Exercise the browser's save pipeline with controllable daemon replies.
const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");
const path = require("node:path");

const sourcePath =
  process.env.PROJECTS_JS ||
  path.join(__dirname, "../src/daemon/gui/projects.js");
const source = fs.readFileSync(sourcePath, "utf8");
function between(start, end) {
  const offset = source.indexOf(start);
  const limit = source.indexOf(end, offset);
  assert.ok(offset >= 0 && limit > offset, "save pipeline source");
  return source.slice(offset, limit);
}

function fixture() {
  const project = {
    path: "/workspace/reason",
    name: "reason",
    description: "Original",
    folders: ["/workspace/reason"],
    senders: ["teammate"],
    wake: false,
    pick: false,
    new_session_agent: "auto",
    revision: "loaded",
  };
  const requests = [];
  const context = vm.createContext({
    project,
    projects: [project],
    selectedPath: project.path,
    drafts: new Map(),
    agents: { auto: "自动选择", codex: "Codex", claude: "Claude Code", agy: "AGY" },
    editableFields: ["name", "description", "folders", "agent"],
    clone: (value) => JSON.parse(JSON.stringify(value)),
    checkDescription() {},
    foldersFrom: (folders) => folders,
    readForm() {},
    renderShell() {},
    renderStatus() {},
    toast() {},
    loaded: true,
    busy: false,
    refreshVersion: 0,
    document: { activeElement: null },
    $: () => ({ contains: () => false }),
    call(op, args) {
      return new Promise((reply) => requests.push({ op, args, reply }));
    },
  });
  const run = (script) =>
    vm.runInContext(script, context, { filename: sourcePath });
  run(
    between("function projectName(", "function readForm(") +
      between("function setBusy(", "// Another project that has this folder") +
      "drafts.set(project.path, makeDraft(project));",
  );
  return { project, run, requests };
}

test("saving the description leaves the other drafts and later edits pending", async () => {
  const { project, run, requests } = fixture();
  run(`
    draftFor().description = "Submitted";
    draftFor().folders.push("/workspace/another");
    draftFor().agent = "codex";
  `);
  const save = run('saveProject(["description"])');
  const { op, args, reply } = requests[0];
  assert.equal(op, "project_save");
  assert.equal(args.description, "Submitted");
  assert.equal(
    "folders" in args,
    false,
    "a description save must not submit the pending folder list",
  );
  assert.equal("new_session_agent" in args, false);
  assert.equal(args.revision, "loaded");
  assert.equal(args.wake, false);
  assert.equal(args.pick, false);
  assert.deepEqual(Array.from(args.senders), ["teammate"]);

  run(
    'draftFor().description = "Typed while saving"; selectedPath = "/workspace/other";',
  );
  reply({
    project: { ...project, description: "Submitted" },
    revision: "saved",
  });
  await save;
  const draft = run("draftFor(project.path)");
  assert.equal(draft.base.description, "Submitted");
  assert.equal(draft.base.revision, "saved");
  assert.equal(draft.description, "Typed while saving");
  assert.deepEqual(Array.from(draft.folders), [
    "/workspace/reason",
    "/workspace/another",
  ]);
  assert.equal(draft.agent, "codex");
});

test("a response without a description acknowledges clearing it", async () => {
  const { project, run, requests } = fixture();
  run('draftFor().description = "";');
  const save = run('saveProject(["description"])');
  const { description: _, ...withoutDescription } = project;
  assert.equal(requests[0].args.description, "");
  run('selectedPath = "/workspace/other";');
  requests[0].reply({ project: withoutDescription, revision: "cleared" });
  await save;
  const draft = run("draftFor(project.path)");
  assert.equal(draft.description, "");
  assert.equal(draft.base.description, undefined);
  assert.equal(run("isDirty(draftFor(project.path))"), false);
});

test("selecting agy as default project agent sends new_session_agent=agy", async () => {
  const { project, run, requests } = fixture();
  assert.equal(run('editable({ ...project, new_session_agent: "agy" }).agent'), "agy");
  run('draftFor().agent = "agy";');
  const save = run('saveProject(["agent"])');
  assert.equal(requests[0].args.new_session_agent, "agy");
  run('selectedPath = "/workspace/other";');
  requests[0].reply({
    project: { ...project, new_session_agent: "agy" },
    new_session_agent: "agy",
    revision: "saved-agy",
  });
  await save;
  assert.equal(run("draftFor(project.path)").agent, "agy");
});

test("inline draft actions render text save/cancel buttons and settings omits unimplemented placeholder", () => {
  const ctx = vm.createContext({
    agents: { auto: "自动选择", codex: "Codex", claude: "Claude Code", agy: "AGY" },
    esc: (v) => String(v ?? ""),
    icon: () => "<svg></svg>",
  });
  vm.runInContext(
    between("function iconButton(", "function folderRow(") +
      between("function inlineActions(", "function descriptionField(") +
      between("function receptionFields(", "function toggleReception("),
    ctx,
    { filename: sourcePath },
  );
  const actionsHtml = vm.runInContext(
    'inlineActions("folder", "folders", "关联文件夹", "文件夹变更尚未保存")',
    ctx,
  );
  assert.match(actionsHtml, /<button[^>]*id="cancel-folders"[^>]*data-cancel="folders"[^>]*>取消<\/button>/);
  assert.match(actionsHtml, /<button[^>]*id="save-folders"[^>]*data-save="folders"[^>]*>保存<\/button>/);

  const settingsHtml = vm.runInContext(
    'receptionFields({ agent: "auto" }, true)',
    ctx,
  );
  assert.doesNotMatch(settingsHtml, /默认执行|待实现/);
});

test("update control spins while checking, shows download spinner and progress bar when downloading, and restores version", () => {
  function fakeElement(initial = {}) {
    const attrs = new Map();
    const classes = new Set();
    const listeners = new Map();
    return {
      hidden: false,
      title: "",
      textContent: "",
      dataset: {},
      style: {},
      ...initial,
      classList: {
        add(name) {
          classes.add(name);
        },
        remove(name) {
          classes.delete(name);
        },
        toggle(name, force) {
          if (force) classes.add(name);
          else classes.delete(name);
        },
        contains(name) {
          return classes.has(name);
        },
      },
      setAttribute(name, value) {
        attrs.set(name, String(value));
      },
      getAttribute(name) {
        return attrs.has(name) ? attrs.get(name) : null;
      },
      removeAttribute(name) {
        attrs.delete(name);
      },
      addEventListener(type, fn) {
        listeners.set(type, fn);
      },
      emit(type, event = {}) {
        listeners.get(type)?.(event);
      },
    };
  }

  const elements = {
    "#update-footer": fakeElement({ hidden: true }),
    "#check-update": fakeElement({ title: "检查并安装 Peerly 更新" }),
    "#check-update-label": fakeElement({ textContent: "检查更新" }),
    "#update-status": fakeElement(),
    "#update-state-copy": fakeElement({ textContent: "检查并安装 Peerly 更新" }),
    "#update-version": fakeElement(),
    "#settings-nav-version": fakeElement({ hidden: true }),
    "#update-progress": fakeElement({ hidden: true, value: 0 }),
  };
  const windowListeners = new Map();
  const posted = [];
  const toasts = [];
  const ctx = vm.createContext({
    $: (selector) => {
      assert.ok(selector in elements, `unexpected selector ${selector}`);
      return elements[selector];
    },
    nativeBridge: {
      postMessage(msg) {
        posted.push(msg);
        return Promise.resolve(true);
      },
    },
    window: {
      addEventListener(type, fn) {
        windowListeners.set(type, fn);
      },
    },
    toast(msg, err) {
      toasts.push({ msg, err });
    },
    setTimeout,
    clearTimeout,
  });

  vm.runInContext(
    between("function initializeUpdates()", "initializeUpdates();") +
      "\ninitializeUpdates();",
    ctx,
    { filename: sourcePath },
  );

  const emitStatus = (detail) =>
    windowListeners.get("peerly-update-status")({ detail });

  assert.equal(elements["#update-footer"].hidden, false);
  assert.equal(posted[0].op, "updateStatus");

  emitStatus({ version: "1.0.33", state: "idle", detail: null, progress: null });
  assert.equal(elements["#update-version"].textContent, "v1.0.33");
  assert.equal(elements["#settings-nav-version"].textContent, "v1.0.33");
  assert.equal(elements["#settings-nav-version"].hidden, false);
  assert.equal(elements["#update-progress"].hidden, true);

  // Clicking check-for-updates enters checking state with spinner, no progress bar yet.
  elements["#check-update"].emit("click");
  assert.equal(posted[1].op, "checkForUpdates");
  assert.equal(elements["#update-footer"].dataset.state, "checking");
  assert.equal(elements["#check-update-label"].textContent, "检查中…");
  assert.equal(elements["#update-state-copy"].textContent, "正在检查更新…");
  assert.equal(elements["#check-update"].getAttribute("aria-disabled"), "true");
  assert.equal(elements["#update-progress"].hidden, true);

  // New version found with unknown size shows indeterminate progress bar.
  emitStatus({ version: "1.0.33", state: "downloading", detail: null, progress: null });
  assert.equal(elements["#update-footer"].dataset.state, "downloading");
  assert.equal(elements["#check-update-label"].textContent, "下载中…");
  assert.equal(elements["#update-progress"].hidden, false);
  assert.equal(elements["#update-progress"].classList.contains("indeterminate"), true);
  assert.equal(elements["#update-progress"].getAttribute("value"), null);
  assert.equal(elements["#update-version"].textContent, "v1.0.33");
  assert.equal(elements["#settings-nav-version"].textContent, "v1.0.33");

  // Determinate progress updates progress bar value and percentage label in both Settings and sidebar.
  emitStatus({ version: "1.0.33", state: "downloading", detail: null, progress: 42 });
  assert.equal(elements["#update-progress"].hidden, false);
  assert.equal(elements["#update-progress"].classList.contains("indeterminate"), false);
  assert.equal(elements["#update-progress"].value, 42);
  assert.equal(elements["#update-progress"].getAttribute("value"), "42");
  assert.equal(elements["#update-version"].textContent, "42%");
  assert.equal(elements["#settings-nav-version"].textContent, "42%");
  assert.equal(elements["#settings-nav-version"].classList.contains("is-progress"), true);

  // Installing keeps progress bar at 100% and restores the version label.
  emitStatus({ version: "1.0.33", state: "installing", detail: null, progress: null });
  assert.equal(elements["#update-footer"].dataset.state, "installing");
  assert.equal(elements["#update-progress"].hidden, false);
  assert.equal(elements["#update-progress"].value, 100);
  assert.equal(elements["#update-progress"].getAttribute("value"), "100");
  assert.equal(elements["#update-version"].textContent, "v1.0.33");
  assert.equal(elements["#settings-nav-version"].textContent, "v1.0.33");
  assert.equal(elements["#settings-nav-version"].classList.contains("is-progress"), false);

  // Installed hides the progress bar.
  emitStatus({ version: "1.0.33", state: "installed", detail: "1.0.34", progress: null });
  assert.equal(elements["#update-progress"].hidden, true);
  assert.equal(elements["#update-version"].textContent, "v1.0.33");
  assert.equal(elements["#settings-nav-version"].textContent, "v1.0.33");

  // HTML & CSS keep status screen-reader-only and wire checking spinner + download circle + progress bar.
  const html = fs.readFileSync(
    path.join(__dirname, "../src/daemon/gui/projects.html"),
    "utf8",
  );
  const css = fs.readFileSync(
    path.join(__dirname, "../src/daemon/gui/projects.css"),
    "utf8",
  );
  assert.match(html, /class="sr-only"\s+id="update-status"/);
  assert.match(html, /class="icon update-download"/);
  assert.match(html, /<progress[\s\S]*id="update-progress"/);
  assert.match(css, /#update-footer\[data-state="checking"\]\s+\.update-spinner/);
  assert.match(css, /#update-footer\[data-state="downloading"\]\s+\.update-download/);
  assert.match(css, /\.update-progress::-webkit-progress-value/);
  assert.equal(toasts.length, 0);
});

function workflowStartup(t, overrides = {}) {
  const nav = { disabled: true };
  const pane = { hidden: true };
  const elements = { "#workflows-nav": nav, "#grok-connection-open": { disabled: true } };
  const ctx = vm.createContext({
    $: (selector) => elements[selector],
    workflowsPane: pane,
    openWorkflows() { pane.hidden = false; },
    URLSearchParams,
    location: { hash: "", pathname: "/projects" },
    history: { replaceState() {} },
    authenticate: async () => {},
    autoReconnectTimer: undefined,
    clearTimeout,
    call: async () => {},
    refreshHostAgents: t.mock.fn(() => new Promise(() => {})),
    refreshProjects: async () => {},
    grokProjects: { refresh() {} },
    pendingPane: null,
    projects: [],
    room: {
      refresh: async () => {},
      view: () => ({ loaded: true }),
      hasTeam: () => false,
      enter: t.mock.fn(() => { pane.hidden = true; }),
    },
    ...overrides,
  });
  const run = (code) => vm.runInContext(code, ctx, { filename: sourcePath });
  run(between("async function initialize()", "let feishuView;") +
      "const actions = {" + between('  "open-workflows":', '  "wf-new":') + "};");
  return { ctx, run, nav, pane };
}

test("workflow navigation unlocks after authentication and startup finishes with host detection pending", async (t) => {
  const language = Promise.withResolvers();
  const { ctx, run, nav } = workflowStartup(t, {
    call: (op) => op === "language" ? language.promise : Promise.resolve(),
  });
  const initialized = run("initialize()");
  assert.equal(nav.disabled, true);
  await new Promise(setImmediate);
  assert.equal(nav.disabled, false, "workflow navigation should be enabled while language is pending");

  language.resolve();
  await new Promise(setImmediate);
  assert.equal(ctx.refreshHostAgents.mock.callCount(), 1);
  assert.equal(ctx.room.enter.mock.callCount(), 1, "startup should reach the default room while host detection is pending");
  await initialized;
});

test("clicking workflows supersedes a queued room request while projects are loading", async (t) => {
  const projects = Promise.withResolvers();
  const { ctx, run, nav, pane } = workflowStartup(t, {
    pendingPane: "room",
    refreshProjects: () => projects.promise,
  });
  const initialized = run("initialize()");
  await new Promise(setImmediate);
  assert.equal(nav.disabled, false);
  await run('actions["open-workflows"]()');
  assert.equal(pane.hidden, false);

  projects.resolve();
  await initialized;
  assert.equal(ctx.room.enter.mock.callCount(), 0, "the queued room must yield to the workflow click");
  assert.equal(pane.hidden, false);
});

test("initial load failure and retry-load request native reconnect in Peerly window", async () => {
  const posted = [];
  let bridgeShouldSucceed = true;
  const timers = [];
  const elements = {
    "#project-items": { innerHTML: "" },
    "#content": { innerHTML: "" },
    "#grok-connection-open": { disabled: true },
    "#workflows-nav": { disabled: true },
  };
  const ctx = vm.createContext({
    $: (sel) => elements[sel],
    esc: (v) => String(v ?? ""),
    URLSearchParams,
    location: { hash: "#token=abc", pathname: "/projects" },
    history: { replaceState() {} },
    loaded: false,
    pendingPane: "room",
    autoReconnectTried: false,
    autoReconnectTimer: undefined,
    room: { refresh: async () => {}, enter() {}, view: () => ({ loaded: false }), hasTeam: () => false },
    grokProjects: { refresh: async () => {} },
    refreshProjects: async () => {},
    refreshHostAgents: async () => {},
    toast() {},
    authenticate: async () => {
      throw Error("connect failed: auth timeout");
    },
    nativeBridge: {
      async postMessage(msg) {
        posted.push({ op: msg.op, pane: msg.pane });
        if (!bridgeShouldSucceed) throw Error("bridge unavailable");
        return true;
      },
    },
    setTimeout(fn, ms) {
      const id = timers.length + 1;
      timers.push({ id, fn, ms, cleared: false });
      return id;
    },
    clearTimeout(id) {
      const timer = timers.find((t) => t.id === id);
      if (timer) timer.cleared = true;
    },
  });

  vm.runInContext(
    between("function renderInitialError(", "let feishuView;"),
    ctx,
    { filename: sourcePath },
  );

  // First initial-load failure automatically asks the native host to reconnect once.
  await vm.runInContext("initialize()", ctx);
  assert.deepEqual(posted, [{ op: "reconnect", pane: "room" }]);
  assert.equal(vm.runInContext("initialLoadState.kind", ctx), "reconnecting");
  assert.match(elements["#content"].innerHTML, /class="full-empty"/);
  assert.doesNotMatch(elements["#content"].innerHTML, /data-action="retry-load"/);

  // If reconnect doesn't reload the window within timeout, fall back to the error UI with retry button.
  assert.equal(timers.length, 1);
  timers[0].fn();
  assert.equal(vm.runInContext("initialLoadState.kind", ctx), "error");
  assert.match(elements["#content"].innerHTML, /class="empty-error"/);
  assert.match(elements["#content"].innerHTML, /data-action="retry-load"/);

  // Clicking retry-load asks nativeBridge to reconnect again rather than retrying the dead port.
  await vm.runInContext("retryLoad()", ctx);
  assert.deepEqual(posted, [
    { op: "reconnect", pane: "room" },
    { op: "reconnect", pane: "room" },
  ]);
  assert.equal(vm.runInContext("initialLoadState.kind", ctx), "reconnecting");

  // If the native bridge fails, retryLoad falls back to initialize() and renders the error.
  bridgeShouldSucceed = false;
  await vm.runInContext("retryLoad()", ctx);
  assert.equal(posted.length, 3);
  assert.equal(vm.runInContext("initialLoadState.kind", ctx), "error");
  assert.match(elements["#content"].innerHTML, /class="empty-error"/);
  assert.match(elements["#content"].innerHTML, /connect failed: auth timeout/);
  assert.match(elements["#content"].innerHTML, /data-action="retry-load"/);
});

test("unauthorized response after load triggers native reconnect once and preserves active pane", async () => {
  const posted = [];
  const timers = [];
  let boardsVisible = true;
  let boardsLeft = 0;
  const elements = {
    "#project-items": { innerHTML: "" },
    "#content": { innerHTML: "" },
  };
  const ctx = vm.createContext({
    AbortController,
    $: (sel) => elements[sel],
    esc: (v) => String(v ?? ""),
    csrf: "token-1",
    loaded: true,
    pendingPane: null,
    autoReconnectTried: false,
    autoReconnectTimer: undefined,
    grokProjects: { active: () => false, leave() {} },
    room: { active: () => false, leave() {} },
    boards: {
      active: () => boardsVisible,
      leave() {
        boardsVisible = false;
        boardsLeft += 1;
      },
    },
    fetch: async () => ({ status: 401, ok: false }),
    nativeBridge: {
      async postMessage(msg) {
        posted.push({ op: msg.op, pane: msg.pane });
        return true;
      },
    },
    setTimeout(fn, ms) {
      const id = timers.length + 1;
      timers.push({ id, fn, ms, cleared: false });
      return id;
    },
    clearTimeout(id) {
      const timer = timers.find((t) => t.id === id);
      if (timer) timer.cleared = true;
    },
  });

  vm.runInContext(
    between("async function request(", "async function authenticate(") +
      "\n" +
      between("function renderInitialError(", "async function retryLoad("),
    ctx,
    { filename: sourcePath },
  );

  await assert.rejects(() => vm.runInContext('request("/api")', ctx));
  assert.equal(ctx.csrf, undefined);
  assert.equal(ctx.loaded, false);
  assert.equal(boardsLeft, 1);
  assert.equal(ctx.pendingPane, "boards");
  assert.deepEqual(posted, [{ op: "reconnect", pane: "boards" }]);
  assert.equal(vm.runInContext("initialLoadState.kind", ctx), "reconnecting");

  // A concurrent 401 while reconnecting does not trigger a second reconnect.
  await assert.rejects(() => vm.runInContext('request("/api")', ctx));
  assert.equal(posted.length, 1);

  // If the native reload times out, the window falls back to the retry-load error state.
  const reconnectTimer = timers.find((t) => !t.cleared && t.ms === 12000);
  assert.ok(reconnectTimer);
  reconnectTimer.fn();
  assert.equal(vm.runInContext("initialLoadState.kind", ctx), "error");
  assert.match(elements["#content"].innerHTML, /data-action="retry-load"/);
});

test("dragging inside non-interactive panel areas requests native window drag while controls and selectable text stay untouched", () => {
  const docListeners = new Map();
  const winListeners = new Map();
  const posted = [];
  let blurred = 0;
  const addListener = (map) => (type, fn) => {
    if (!map.has(type)) map.set(type, []);
    map.get(type).push(fn);
  };
  const body = { nodeType: 1 };
  const activeInput = {
    blur() {
      blurred += 1;
      doc.activeElement = body;
    },
  };
  const doc = {
    body,
    activeElement: activeInput,
    addEventListener: addListener(docListeners),
  };
  const emit = (map, type, event) => {
    for (const fn of map.get(type) || []) fn(event);
  };
  const makeEl = ({ matches = [], parent = null, rect = null, metrics = {} } = {}) => ({
    nodeType: 1,
    parentElement: parent,
    closest(selector) {
      const selectors = selector.split(",").map((s) => s.trim());
      for (const token of matches) {
        if (selectors.includes(token)) return this;
      }
      return parent ? parent.closest(selector) : null;
    },
    getBoundingClientRect: rect ? () => rect : undefined,
    ...metrics,
  });

  const ctx = vm.createContext({
    Math,
    document: doc,
    window: {
      addEventListener: addListener(winListeners),
    },
    nativeBridge: {
      postMessage(msg) {
        posted.push({ op: msg.op });
        return Promise.resolve(true);
      },
    },
  });

  const dragStart = source.indexOf("const WINDOW_DRAG_THRESHOLD = 3;");
  if (dragStart >= 0) {
    const dragEnd = source.indexOf("grokProjects = mountGrokProjects(", dragStart);
    assert.ok(dragEnd > dragStart, "window drag initializer source");
    vm.runInContext(source.slice(dragStart, dragEnd), ctx, { filename: sourcePath });
  }

  // 1. Clicking panel interior without moving does not start drag, allowing normal clicks.
  const panel = makeEl();
  let prevented = false;
  emit(docListeners, "mousedown", {
    button: 0,
    detail: 1,
    clientX: 100,
    clientY: 120,
    target: panel,
    preventDefault() {
      prevented = true;
    },
  });
  emit(winListeners, "mousemove", { buttons: 1, clientX: 101, clientY: 121 });
  emit(winListeners, "mouseup", {});
  assert.equal(posted.length, 0);

  // 2. Dragging >= 3px on panel interior triggers native startDrag exactly once.
  emit(docListeners, "mousedown", {
    button: 0,
    detail: 1,
    clientX: 100,
    clientY: 120,
    target: panel,
    preventDefault() {},
  });
  emit(winListeners, "mousemove", { buttons: 1, clientX: 104, clientY: 120 });
  emit(winListeners, "mousemove", { buttons: 1, clientX: 120, clientY: 140 });
  assert.deepEqual(posted, [{ op: "startDrag" }]);
  assert.equal(prevented, true);
  assert.equal(blurred, 1);

  // 3. Interactive controls and selectable values never start a window drag.
  for (const blocked of [
    makeEl({ matches: ["button"] }),
    makeEl({ matches: ["input"] }),
    makeEl({ matches: [".folder-path"] }),
    makeEl({ matches: ["[data-room-member]"] }),
    makeEl({ matches: [".room-popover"] }),
    makeEl({
      rect: { left: 0, top: 0 },
      metrics: { offsetWidth: 200, clientWidth: 185, scrollHeight: 500, clientHeight: 200, offsetHeight: 200, scrollWidth: 185 },
    }),
  ]) {
    let blockedPrevented = false;
    emit(docListeners, "mousedown", {
      button: 0,
      detail: 1,
      clientX: 192,
      clientY: 50,
      target: blocked,
      preventDefault() {
        blockedPrevented = true;
      },
    });
    assert.equal(blockedPrevented, false);
    emit(winListeners, "mousemove", { buttons: 1, clientX: 210, clientY: 50 });
  }
  assert.equal(posted.length, 1);
});

test("projects.css suppresses default blue focus rings and keeps blue focus scoped to the board task composer", () => {
  const css = fs.readFileSync(
    path.join(__dirname, "../src/daemon/gui/projects.css"),
    "utf8",
  );
  // Global reset prevents WebKit focus rings on programmatic focus targets (e.g. h1[tabindex=-1], dialog, summary).
  assert.match(css, /:focus,\s*:focus-visible\s*\{\s*outline:\s*none;\s*\}/);
  // No custom blue/accent outline anywhere, and blue focus borders/halos stay scoped to .board-create-card:focus-within.
  const otherPanelsCss = css.replace(
    /(^|\n)\.board-create-card:focus-within\s*\{[^}]*\}/g,
    "",
  );
  assert.doesNotMatch(css, /outline:\s*[^;]*var\(--accent\)/);
  assert.doesNotMatch(otherPanelsCss, /:focus[^{]*\{[^}]*border-color:\s*var\(--accent\)/);
  assert.doesNotMatch(otherPanelsCss, /:focus[^{]*\{[^}]*rgba\(53,\s*103,\s*176/);
  // Grok url/password inputs share the unified neutral focus rule with text/search/textarea/select.
  assert.match(css, /input\[type="url"\]:focus/);
  assert.match(css, /input\[type="password"\]:focus/);
});

test("sidebar footer consolidates into a single Settings entry with tabbed General, Local Agents, and Notifications panels", () => {
  const html = fs.readFileSync(
    path.join(__dirname, "../src/daemon/gui/projects.html"),
    "utf8",
  );
  const footerStart = html.indexOf('<div class="sidebar-footer">');
  const asideEnd = html.indexOf("</aside>", footerStart);
  assert.ok(footerStart >= 0 && asideEnd > footerStart, "sidebar-footer block");
  const footerHtml = html.slice(footerStart, asideEnd);

  // Only the unified Settings entry lives in the sidebar footer.
  assert.match(footerHtml, /id="open-settings"/);
  assert.match(footerHtml, /id="settings-nav-version"/);
  assert.match(footerHtml, /id="settings-nav-dot"/);
  assert.doesNotMatch(footerHtml, /id="open-agents"/);
  assert.doesNotMatch(footerHtml, /id="open-notifications"/);
  assert.doesNotMatch(footerHtml, /id="toggle-language"/);
  assert.doesNotMatch(footerHtml, /id="update-footer"/);

  // Settings pane hosts the three tabs and their panels inside main.
  assert.match(html, /id="settings-pane"/);
  assert.match(html, /id="settings-tab-general"/);
  assert.match(html, /id="settings-tab-agents"/);
  assert.match(html, /id="settings-tab-notifications"/);
  assert.match(html, /id="settings-general"/);
  assert.match(html, /id="lang-zh"/);
  assert.match(html, /id="lang-en"/);

  // Exercise openSettings, selectSettingsTab, showPane, and hideLocalPanes behavior.
  const makeNode = (hidden = true) => {
    const attrs = new Map();
    let focused = 0;
    return {
      hidden,
      scrollTop: 12,
      setAttribute(k, v) {
        attrs.set(k, String(v));
      },
      getAttribute(k) {
        return attrs.has(k) ? attrs.get(k) : null;
      },
      removeAttribute(k) {
        attrs.delete(k);
      },
      focus() {
        focused += 1;
      },
      get focused() {
        return focused;
      },
    };
  };
  const projectPane = makeNode(false);
  const settingsPane = makeNode(true);
  const settingsNav = makeNode(false);
  const settingsGeneral = makeNode(false);
  const agentsOverview = makeNode(true);
  const notificationOverview = makeNode(true);
  const notificationDetail = makeNode(true);
  const mainEl = makeNode(false);
  const elements = {
    ".main": mainEl,
    "#settings-title": makeNode(false),
    "#settings-tab-general": makeNode(false),
    "#settings-tab-agents": makeNode(false),
    "#settings-tab-notifications": makeNode(false),
    "#notifications-detail-title": makeNode(false),
  };
  let agentRefreshes = 0;
  let notifRefreshes = 0;
  let shellRenders = 0;
  const ctx = vm.createContext({
    $: (sel) => elements[sel] || null,
    projectPane,
    workflowsPane: makeNode(true),
    workflowsNav: makeNode(false),
    settingsPane,
    settingsNav,
    settingsGeneral,
    agentsOverview,
    notificationOverview,
    notificationDetail,
    activeSettingsTab: "general",
    notificationViewMode: "overview",
    grokProjects: { active: () => false, leave() {} },
    room: { active: () => false, leave() {} },
    readForm() {},
    renderShell() {
      shellRenders += 1;
    },
    refreshHostAgents() {
      agentRefreshes += 1;
    },
    refreshNotifications() {
      notifRefreshes += 1;
    },
  });
  vm.runInContext(
    between("function leaveWorkflows()", "function openProject("),
    ctx,
    { filename: sourcePath },
  );

  // Opening Settings defaults to General tab, hides projectPane, and sets aria-current.
  ctx.openSettings("general", { focusTitle: true });
  assert.equal(settingsPane.hidden, false);
  assert.equal(projectPane.hidden, true);
  assert.equal(settingsNav.getAttribute("aria-current"), "page");
  assert.equal(settingsGeneral.hidden, false);
  assert.equal(agentsOverview.hidden, true);
  assert.equal(notificationOverview.hidden, true);
  assert.equal(notificationDetail.hidden, true);
  assert.equal(elements["#settings-tab-general"].getAttribute("aria-selected"), "true");
  assert.equal(elements["#settings-tab-agents"].getAttribute("aria-selected"), "false");
  assert.equal(elements["#settings-title"].focused, 1);
  assert.equal(mainEl.scrollTop, 0);

  // Switching to Local Agents tab shows agentsOverview and refreshes host agents.
  ctx.selectSettingsTab("agents");
  assert.equal(settingsGeneral.hidden, true);
  assert.equal(agentsOverview.hidden, false);
  assert.equal(elements["#settings-tab-agents"].getAttribute("aria-selected"), "true");
  assert.equal(agentRefreshes, 1);

  // Switching to Notifications tab shows overview, then drilling into Feishu detail hides overview.
  ctx.selectSettingsTab("notifications");
  assert.equal(agentsOverview.hidden, true);
  assert.equal(notificationOverview.hidden, false);
  assert.equal(notificationDetail.hidden, true);
  assert.equal(notifRefreshes, 1);

  ctx.selectSettingsTab("notifications", { detail: true, focus: true });
  assert.equal(notificationOverview.hidden, true);
  assert.equal(notificationDetail.hidden, false);
  assert.equal(elements["#notifications-detail-title"].focused, 1);

  // Leaving for Room/Grok hides both project and settings panes and clears aria-current.
  ctx.hideLocalPanes();
  assert.equal(settingsPane.hidden, true);
  assert.equal(projectPane.hidden, true);
  assert.equal(settingsNav.getAttribute("aria-current"), null);
  assert.ok(shellRenders >= 1);
});

test("project execution_mode segmented control uses 3 columns, moves indicator pill, and syncs on save", async () => {
  const css = fs.readFileSync(
    path.join(__dirname, "../src/daemon/gui/projects.css"),
    "utf8",
  );
  assert.match(
    css,
    /\.agent-segments\s*\{[^}]*grid-template-columns:\s*repeat\(var\(--segment-count,\s*4\),\s*minmax\(0,\s*1fr\)\)/,
  );
  assert.match(
    css,
    /\.agent-segments::before\s*\{[^}]*width:\s*calc\(\(100%\s*-\s*6px\)\s*\/\s*var\(--segment-count,\s*4\)\)/,
  );
  assert.match(
    css,
    /\.agent-segments\[data-agent\]\s*\{[^}]*--segment-count:\s*5;/,
  );
  assert.match(
    css,
    /\.agent-segments\[data-agent="cursor"\]\s*\{[^}]*--agent-index:\s*4;/,
  );
  assert.match(
    css,
    /\.agent-segments\[data-execution-mode\]\s*\{[^}]*--segment-count:\s*3;/,
  );
  assert.match(
    css,
    /\.agent-segments\[data-execution-mode="auto"\]\s*\{[^}]*--agent-index:\s*1;/,
  );
  assert.match(
    css,
    /\.agent-segments\[data-execution-mode="review"\]\s*\{[^}]*--agent-index:\s*2;/,
  );

  // Verify saving executionMode submits execution_mode, updates form.elements.execution_mode, and flashes saved status.
  const project = {
    path: "/workspace/reason",
    name: "reason",
    description: "Original",
    folders: ["/workspace/reason"],
    senders: ["teammate"],
    wake: false,
    pick: false,
    new_session_agent: "auto",
    revision: "loaded",
  };
  const requests = [];
  const form = {
    elements: {
      description: { value: "Original" },
      agent: { value: "auto" },
      execution_mode: { value: "inherit" },
    },
    querySelector: () => ({ focus() {} }),
  };
  const statusEl = {
    children: [],
    replaceChildren(...nodes) {
      this.children = nodes;
    },
  };
  const elements = {
    "#project-form": form,
    "#description-editor": { hidden: true, contains: () => false },
    "#description-summary": { querySelector: () => ({ textContent: "" }) },
    "#reception-draft": { hidden: true },
    "#reception-status": statusEl,
  };
  const ctx = vm.createContext({
    project,
    projects: [project],
    selectedPath: project.path,
    drafts: new Map(),
    agents: { auto: "自动选择", codex: "Codex", claude: "Claude Code", agy: "AGY" },
    editableFields: ["name", "description", "folders", "agent", "executionMode"],
    clone: (value) => JSON.parse(JSON.stringify(value)),
    checkDescription() {},
    foldersFrom: (folders) => folders,
    readForm() {},
    renderShell() {},
    renderStatus() {},
    updateDescriptionSummary() {},
    toast() {},
    loaded: true,
    busy: false,
    refreshVersion: 0,
    document: {
      activeElement: null,
      body: {},
      createTextNode: (text) => ({ text, remove() {} }),
    },
    setTimeout: () => 0,
    $: (sel) => elements[sel] || { contains: () => false },
    call(op, args) {
      return new Promise((reply) => requests.push({ op, args, reply }));
    },
  });
  const run = (script) => vm.runInContext(script, ctx, { filename: sourcePath });
  run(
    between("function projectName(", "function readForm(") +
      between("const sectionStatus = {", "function renderStatus(") +
      between("function setBusy(", "// Another project that has this folder") +
      "drafts.set(project.path, makeDraft(project));",
  );

  run('draftFor().executionMode = "review";');
  const save = run('saveProject(["agent", "executionMode"])');
  assert.equal(requests.length, 1);
  assert.equal(requests[0].args.execution_mode, "review");
  requests[0].reply({
    project: { ...project, execution_mode: "review" },
    revision: "saved-review",
  });
  await save;
  assert.equal(run("draftFor(project.path).executionMode"), "review");
  assert.equal(form.elements.execution_mode.value, "review");
  assert.equal(statusEl.children.length, 1);
  assert.equal(statusEl.children[0].text, "已保存");
});

test("workflow canvas widens the inspector only on the canvas tab", () => {
  const dir = path.join(__dirname, "../ui/workflow-editor/src");
  const jsx = fs.readFileSync(path.join(dir, "main.jsx"), "utf8");
  const css = fs.readFileSync(path.join(dir, "styles.css"), "utf8");
  assert.match(jsx, /pwf-body\$\{tab === "canvas" \? " is-canvas-wide" : ""\}/);
  assert.match(css, /\.pwf-body\s*\{[^}]*grid-template-columns:\s*168px minmax\(0, 1fr\) 280px/);
  assert.match(css, /\.pwf-body\.is-canvas-wide\s*\{[^}]*clamp\(280px, 34vw, 400px\)/);
  assert.match(css, /@media \(max-width: 820px\)\s*\{\s*\.pwf-body\.is-canvas-wide\s*\{[^}]*136px minmax\(0, 1fr\) clamp\(280px, 34vw, 300px\)/);
  // At 280px the host row has 247px available for all five options.
  assert.match(css, /\.pwf-meta-group \.pwf-seg button\s*\{[^}]*padding-inline:\s*6px/);
});

test("agent, loop stage and branch share the native multiline instructions field", () => {
  const dir = path.join(__dirname, "../ui/workflow-editor/src");
  const jsx = fs.readFileSync(path.join(dir, "main.jsx"), "utf8");
  const css = fs.readFileSync(path.join(dir, "styles.css"), "utf8");
  const uses = [...jsx.matchAll(/<StageInspectorFields\s+stage=\{([^}]+)\}/g)];
  assert.deepEqual(uses.map(match => match[1]), ["selectedBlock.stage", "selectedLoopStage", "selectedBlock.stage"]);
  const field = jsx.match(/<textarea\s+[^>]*className="pwf-textarea pwf-instructions-textarea"[\s\S]*?\/>/)?.[0];
  assert.ok(field);
  assert.match(field, /value=\{stage\.instructions/);
  assert.doesNotMatch(field, /onKey(?:Down|Press|Up)|tabIndex/);
  assert.match(jsx, /pwf-inspector\$\{selectedBlock\?\.type === "branch" \? " is-branch" : ""\}/);

  const normal = css.match(/\.pwf-modal textarea\.pwf-instructions-textarea\s*\{([^}]+)\}/)[1];
  assert.match(normal, /flex:\s*1 1 auto/);
  assert.match(normal, /min-height:\s*220px/);
  assert.match(normal, /overflow-y:\s*auto/);
  assert.match(normal, /resize:\s*vertical/);
  assert.match(css, /\.is-branch textarea\.pwf-instructions-textarea\s*\{[^}]*min-height:\s*180px;[^}]*height:\s*200px;[^}]*max-height:\s*360px/);
  const short = css.slice(css.indexOf("@media (max-height: 560px)"));
  assert.match(short, /\.pwf-modal textarea\.pwf-instructions-textarea\s*\{[^}]*min-height:\s*150px/);
  assert.match(short, /\.is-branch textarea\.pwf-instructions-textarea\s*\{[^}]*min-height:\s*140px;[^}]*height:\s*150px/);
});

function workflowCanvasModel() {
  const jsx = fs.readFileSync(path.join(__dirname, "../ui/workflow-editor/src/main.jsx"), "utf8");
  return vm.runInNewContext(
    jsx.slice(jsx.indexOf("function uid("), jsx.indexOf("function ChevronSvg(")) +
    "({ workflowToBlocks, mapWorkflowStages, restoreSkillMentions, syncBlockSkills, blocksToPayload, savedCustomSkill, blocksToSkillMarkdown, skillMention })"
  );
}

test("workflow stages keep local skill names across save and use ordered dispatch IDs", () => {
  const model = workflowCanvasModel();
  const stage = (id, skill) => ({ id, name: "Review", skills: [skill] });
  const blocks = [
    { type: "branch", stage: stage("branch-x", "design") },
    { type: "loop", stages: [stage("loop-y", "code-review"), stage("loop-z", "format")] },
    { type: "agent", stage: stage("canvas-a", "test") },
  ];
  const payload = model.blocksToPayload("wf", "Review", blocks, "en", "");
  const flat = JSON.parse(JSON.stringify(payload.stages));
  assert.deepEqual(flat.map(s => s.skills), [["design"], ["code-review"], ["format"], ["test"]]);
  assert.deepEqual([...payload.skill.matchAll(/task_id: "(.*?)"/g)].map(m => m[1]),
    ["stage-1", "stage-2", "stage-3", "stage-4"]);
  assert.deepEqual(JSON.parse(payload.layout).blocks, blocks);
  assert.equal(model.blocksToPayload("wf", "Review", blocks, "en", "# My workflow").skill, "# My workflow");
  const linear = model.workflowToBlocks({stages: flat}, "en");
  assert.deepEqual(Array.from(linear, b => b.stage.skills[0]), ["design", "code-review", "format", "test"]);
});

test("parallel reviews round-trip inside and outside a loop with ordered members and skills", () => {
  const model = workflowCanvasModel();
  const reviewer = (id) => ({ id, name: id, instructions: "@lint" });
  const group = (id) => ({ id, type: "parallel", stages: [reviewer(id + "-a"), reviewer(id + "-b")] });
  const blocks = [group("main"), { id: "loop", type: "loop", stages: [reviewer("fix"), group("review")] }];
  const save = (blocks) => model.blocksToPayload("wf", "Review", model.syncBlockSkills(blocks, ["lint"]), "en", "");
  const first = save(blocks);
  assert.deepEqual(Array.from(first.stages, s => s.parallel_group), ["main", "main", undefined, "review", "review"]);
  assert.deepEqual(Array.from(first.stages, s => s.skills[0]), Array(5).fill("lint"));
  assert.deepEqual([...first.skill.matchAll(/task_id: "(stage-\d+)"/g)].map(m => m[1]),
    ["stage-1", "stage-2", "stage-3", "stage-4", "stage-5"]);
  assert.equal((first.skill.match(/`review`/g) || []).length, 2);
  assert.deepEqual(save(model.workflowToBlocks(first, "en")), first);
  const fromStages = save(model.workflowToBlocks({ stages: first.stages }, "en"));
  assert.deepEqual(fromStages.stages, first.stages);
});

test("missing references are restored before editing and survive save and reopen with an empty scan", () => {
  const model = workflowCanvasModel();
  const stage = (id) => ({ id, name: id, instructions: "Review @CODE-review", skills: ["missing", "code-review"] });
  const blocks = [
    { type: "agent", stage: stage("agent-a") },
    { type: "loop", stages: [stage("loop-b")] },
    { type: "branch", stage: stage("branch-c") },
  ];
  const name = "Review";
  const original = { name, layout: { blocks }, skill: model.blocksToSkillMarkdown(name, blocks, "zh", true) };
  const open = (workflow) => {
    const raw = model.workflowToBlocks(workflow, "en");
    const custom = model.savedCustomSkill(workflow, raw);
    const draft = model.mapWorkflowStages(raw, (s) => model.restoreSkillMentions(s, []));
    return model.blocksToPayload("wf", name, model.syncBlockSkills(draft, []), "en", custom);
  };
  const saved = open(original);
  for (const s of saved.stages) {
    assert.equal(s.instructions, "Review @CODE-review @missing");
    assert.deepEqual(Array.from(s.skills), ["code-review", "missing"]);
  }
  const layout = JSON.parse(saved.layout).blocks;
  assert.deepEqual([layout[0].stage, layout[1].stages[0], layout[2].stage].map(s => s.skills),
    Array.from(saved.stages, s => Array.from(s.skills)));
  assert.equal(saved.skill, model.blocksToSkillMarkdown(name, layout, "en"));
  assert.equal(open(saved).layout, saved.layout);
  assert.equal(open({ ...original, skill: "# Handwritten" }).skill, "# Handwritten");
  assert.equal(open({ name, stages: [stage("linear")] }).stages[0].instructions, "Review @CODE-review @missing");
});

test("stage skills follow known mentions in text order until the last reference is removed", () => {
  const model = workflowCanvasModel();
  const skills = ["missing"];
  const catalog = ["code", "code-review", "lint"];
  const selected = (instructions) => {
    const blocks = [{ type: "agent", stage: { id: "s", skills, instructions } }];
    return Array.from(model.syncBlockSkills(blocks, catalog)[0].stage.skills);
  };
  assert.deepEqual(selected("使用@CODE-review检查 @Missing, @lint. @missing"), ["code-review", "missing", "lint"]);
  assert.deepEqual(selected("@lint @missing"), ["lint", "missing"]);
  assert.deepEqual(selected("@lint"), ["lint"]);
  assert.deepEqual(selected("me@lint.com @code-other @unknown"), []);
});

test("skill suggestions keep their height and clip long descriptions inside the scrollable menu", () => {
  const css = fs.readFileSync(path.join(__dirname, "../ui/workflow-editor/src/styles.css"), "utf8");
  assert.match(css, /\.pwf-dd-menu\s*\{[^}]*max-height:\s*220px;[^}]*overflow-y:\s*auto/);
  assert.match(css, /\.pwf-dd-menu > \*\s*\{[^}]*flex-shrink:\s*0/);
  assert.match(css, /\.pwf-skill-description\s*\{[^}]*-webkit-line-clamp:\s*2;[^}]*overflow:\s*hidden/);
});

test("local skill mentions start after Chinese text or punctuation and exclude email addresses", () => {
  const { skillMention: mention } = workflowCanvasModel();
  const at = (value, end = value.length) => mention({value, selectionStart: end, selectionEnd: end});
  for (const text of ["@code", "使用@code", "审查，@code", "then @code"]) {
    assert.equal(at(text).query, "code");
    assert.equal(at(text).start, text.indexOf("@"));
  }
  assert.equal(at("使用@code检查", 7).end, 7);
  assert.equal(at("a@b.com"), null);
  assert.equal(at("foo.bar@baz"), null);
});

test("global workflows retry and edit a single ID without a registered project", async () => {
  const requests = [];
  const notices = [];
  const pane = { hidden: true, firstElementChild: {}, innerHTML: "" };
  const existing = { id: "kept", name: "Before", stages: [{ name: "Review", skills: ["code-review"] }] };
  const ctx = vm.createContext({
    workflowsPane: pane,
    workflows: [],
    editingWorkflow: null,
    busy: false,
    t: (_, en) => en,
    esc: String,
    clone: structuredClone,
    crypto: { randomUUID: () => ids.shift() },
    readForm() {},
    showPane(node) { node.hidden = false; },
    mountWorkflowCanvas() {},
    refreshHostAgents() {},
    PeerlyWorkflowCanvas: {},
    setBusy(v) { ctx.busy = v; },
    toast(message, isError = false) { notices.push({ message, isError }); },
    async call(op, args) {
      requests.push({ op, args });
      if (requests.length === 1) throw Error("duplicate ID kept in project app");
      if (op === "workflow_save") return { workflows: [args.workflow] };
      if (op === "workflow_delete") return { workflows: [] };
      return { workflows: [existing] };
    },
  });
  const ids = ["kept", "fresh"];
  const run = (code) => vm.runInContext(code, ctx);
  run(between("function workflowStageSummary(", "const WF_HOSTS") +
      between("async function loadWorkflows()", "function toggleReception(") +
      "const actions = {" + between('  "open-workflows":', '  "add-folder":') + "};");
  await run("openWorkflows()");
  assert.match(pane.innerHTML, /role="alert"[^>]*>duplicate ID kept in project app/);
  assert.match(pane.innerHTML, /data-action="open-workflows"/);
  await run('actions["open-workflows"]()');
  assert.match(pane.innerHTML, /data-wf-id="kept"/);
  run('actions["wf-new"]()');
  assert.equal(ctx.editingWorkflow.draft.id, "fresh");
  run('actions["wf-cancel"]()');
  run('actions["wf-edit"]({dataset:{wfId:"kept"}})');
  run('editingWorkflow.draft.name = "After"');
  await run('actions["wf-save"]()');
  assert.deepEqual(Object.keys(requests.at(-1).args), ["workflow"]);
  assert.equal(requests.at(-1).args.workflow.id, "kept");
  assert.equal(requests.at(-1).args.workflow.name, "After");
  assert.deepEqual(Array.from(requests.at(-1).args.workflow.stages[0].skills), ["code-review"]);
  assert.equal(notices.length, 1);
  assert.equal(notices[0].isError, false);
  await run('actions["wf-delete"]({dataset:{wfId:"kept"}})');
  assert.deepEqual(requests.map(r => r.op), ["workflows", "workflows", "workflow_save", "workflow_delete"]);
  assert.equal(requests.at(-1).args.id, "kept");
  assert.equal(notices.length, 2);
  assert.equal(notices[1].isError, false);
});

function mountTaskComposer(t, options) {
  const mod = vm.createContext({ setTimeout, clearTimeout, setInterval, clearInterval, URL, peerlyI18n: { isEn: () => true } });
  const boardSource = fs.readFileSync(path.join(path.dirname(sourcePath), "board.js"), "utf8");
  vm.runInContext(boardSource, mod, { filename: "board.js" });
  const listeners = {};
  const pane = {
    addEventListener(name, handler) { listeners[name] = handler; },
    querySelectorAll() { return []; },
  };
  mod.document = {
    querySelector(selector) { return selector === "#board-content" ? pane : null; },
    addEventListener() {},
  };
  const board = mod.mountBoard(options);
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
  return { board, pane, click, type };
}

test("task composer preserves a cross-project selection and its draft when the template disappears", async (t) => {
  const projects = [{ name: "first" }, { name: "second" }];
  let workflows = [{ id: "release", name: "Release" }];
  const requests = [];
  const notices = [];
  let rejectStart;
  const { board, pane, click, type } = mountTaskComposer(t, {
    getProjects: () => projects,
    loadWorkflows: async () => workflows,
    toast: (...args) => notices.push(args),
    async call(op, args) {
      if (op === "boards") return [];
      assert.equal(op, "board_start");
      requests.push(JSON.parse(JSON.stringify(args)));
      if (requests.length <= 2) return new Promise((_, reject) => { rejectStart = reject; });
      return { board: { board_id: "started", title: args.title }, tasks: [], events: [] };
    },
  });
  await click("toggle-create");
  type(" \n ");
  await click("submit-create");
  assert.equal(requests.length, 0);
  assert.equal(notices.at(-1)[1], true);
  const title = "  fix checkout\n<keep> & verify  ";
  type(title);
  await click("create-pick-workflow", "release");
  await click("create-pick-project", "second");
  assert.match(pane.innerHTML, /Release/);
  assert.match(pane.innerHTML, /  fix checkout\n&lt;keep&gt; &amp; verify  <\/textarea>/);
  const start = click("submit-create");
  assert.match(pane.innerHTML, /data-board-action="submit-create" disabled/);
  await click("submit-create");
  assert.equal(requests.length, 1);
  rejectStart(new Error("offline"));
  await start;
  assert.doesNotMatch(pane.innerHTML, /data-board-action="submit-create" disabled/);
  const retry = click("submit-create");
  workflows = [];
  rejectStart(new Error("removed release"));
  await retry;
  assert.deepEqual(notices.at(-1), ["removed release", true]);
  assert.match(pane.innerHTML, /role="alert"[^>]*>removed release/);
  assert.match(pane.innerHTML, /data-board-action="submit-create" disabled/);
  await click("submit-create");
  assert.equal(requests.length, 2);
  await click("create-pick-workflow", "");
  assert.doesNotMatch(pane.innerHTML, /data-board-action="submit-create" disabled/);
  await click("submit-create");
  const expected = { project: "second", workflow_id: "release", title, goal: "", stages: null };
  assert.deepEqual(requests, [expected, expected, { ...expected, workflow_id: null }]);
  assert.equal(board.view().selectedId, "started");
  assert.match(pane.innerHTML, /board-detail-head/);
  assert.doesNotMatch(pane.innerHTML, /data-board-create/);
});

test("task composer confirms fallback project instead of silently submitting after removal", async (t) => {
  const projects = [{ name: "-no-project" }];
  const requests = [];
  const notices = [];
  const { pane, click, type } = mountTaskComposer(t, {
    getProjects: () => projects,
    loadWorkflows: async () => [{ id: "release", name: "Release" }],
    toast: (...args) => notices.push(args),
    async call(op, args) {
      if (op === "boards") return [];
      assert.equal(op, "board_start");
      requests.push({ ...args });
      throw Error("offline"); // Keep the same draft open for the next project change.
    },
  });
  await click("toggle-create");
  assert.doesNotMatch(pane.innerHTML, /data-board-action="submit-create"/);
  await click("toggle-create");
  projects.push({ name: "first" });
  await click("toggle-create");
  assert.match(pane.innerHTML, /aria-label="Project: first"/);
  const title = "Keep this draft";
  type(title);
  await click("create-pick-workflow", "release");

  // Registration selected the first project in the draft, even if the list is reordered before submit.
  projects.unshift({ name: "next" });
  await click("submit-create");
  const expected = { project: "first", workflow_id: "release", title, goal: "", stages: null };
  assert.deepEqual(requests, [expected]);
  assert.match(pane.innerHTML, /aria-label="Project: first"/);

  // Unregister the selected project after rendering: first submit pauses to switch & alert instead of targeting another repo silently.
  projects.pop();
  await click("submit-create");
  assert.equal(requests.length, 1);
  assert.equal(notices.at(-1)[1], true);
  assert.match(pane.innerHTML, /role="alert"[^>]*>[^<]*first[^<]*next/);
  assert.match(pane.innerHTML, /aria-label="Project: next"/);
  assert.match(pane.innerHTML, /aria-label="Workflow: Release"/);
  assert.match(pane.innerHTML, /Keep this draft<\/textarea>/);

  // Clicking Start again confirms the displayed fallback project.
  await click("submit-create");
  assert.deepEqual(requests, [expected, { ...expected, project: "next" }]);

  projects.shift(); // Only the built-in projectless workspace remains.
  await click("submit-create");
  assert.equal(requests.length, 2);
  assert.doesNotMatch(pane.innerHTML, /data-board-action="submit-create"/);
});
