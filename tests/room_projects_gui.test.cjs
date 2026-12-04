// Exercise the Peerly desktop Room client, constellation layout, and strict CSP compliance.
const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");
const path = require("node:path");

const roomJsPath = path.join(__dirname, "../src/daemon/gui/room.js");
const projectsHtmlPath = path.join(__dirname, "../src/daemon/gui/projects.html");
const roomSource = fs.readFileSync(roomJsPath, "utf8");
const projectsHtml = fs.readFileSync(projectsHtmlPath, "utf8");

function loadRoomModule() {
  const context = vm.createContext({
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
    setTimeout,
    clearTimeout,
    setInterval,
    clearInterval,
  });
  vm.runInContext(roomSource, context, { filename: roomJsPath });
  return context;
}

test("extractInviteToken extracts invite links and tickets from pasted prose", () => {
  const mod = loadRoomModule();
  assert.equal(
    mod.extractInviteToken(
      "Join the Reason Network: https://relay.maxgent.cc/join/k9Xm2pQ7#A8f3。",
    ),
    "https://relay.maxgent.cc/join/k9Xm2pQ7#A8f3",
  );
  assert.equal(
    mod.extractInviteToken("快来加入我们的房间 rn1-AbCdEf_12345 一起开发"),
    "rn1-AbCdEf_12345",
  );
  assert.equal(
    mod.extractInviteToken("  plum-tiger-lake-orbit  "),
    "plum-tiger-lake-orbit",
  );
  assert.equal(mod.extractInviteToken("   "), "");
});

test("parseRoomError translates daemon errors into actionable Chinese guidance", () => {
  const mod = loadRoomModule();
  const ownerErr = mod.parseRoomError(
    Error("this invite is for alice's own machines"),
  );
  assert.equal(ownerErr.kind, "personal_owner");
  assert.equal(ownerErr.owner, "alice");
  assert.match(ownerErr.text, /alice/);

  const takenErr = mod.parseRoomError(Error("alice is already in this team"));
  assert.equal(takenErr.kind, "name_taken");
  assert.match(takenErr.text, /另一台电脑/);

  const offlineLeave = mod.parseRoomError(
    Error("no teammate is online to hear that this machine left"),
  );
  assert.equal(offlineLeave.kind, "leave_offline");
  assert.match(offlineLeave.text, /强制离开/);
});

test("buildRoomModel aggregates multi-device peers, nicknames, and local project paths", () => {
  const mod = loadRoomModule();
  const unjoined = mod.buildRoomModel({
    team: null,
    person: "chen-han-bin",
    machine: "fitz-mbp",
    machines: [],
    sessions: [],
  });
  assert.equal(unjoined.hasTeam, false);
  assert.deepEqual(Array.from(unjoined.members), []);

  const now = 1_700_000_000_000;
  const model = mod.buildRoomModel(
    {
      team: "研发一组",
      person: "chen-han-bin",
      machine: "fitz-mbp",
      invite_line: "Join: https://relay.maxgent.cc/join/abc#def",
      machines: [
        {
          person: "chen-han-bin",
          machine: "fitz-mbp",
          is_me: true,
          online: true,
        },
        {
          person: "alice",
          machine: "alice-studio",
          is_me: false,
          online: true,
          link: "direct",
          rtt_ms: 4,
        },
        {
          person: "alice",
          machine: "alice-air",
          is_me: false,
          online: false,
          last_seen: now - 3_600_000,
        },
        {
          person: "bob",
          machine: "bob-linux",
          is_me: false,
          online: false,
          last_seen: now - 7_200_000,
        },
      ],
      sessions: [
        {
          address: "chen-han-bin/reason",
          name: "reason",
          person: "chen-han-bin",
          machine: "fitz-mbp",
          agent: "project",
          status: "busy",
          doing: "Peerly 桌面端 · 2 sessions online",
          sessions: 2,
          members: [
            { name: "codex-1", agent: "codex", status: "busy" },
            { name: "cc-1", agent: "claude-code", status: "idle" },
          ],
          person_name: "陈汉斌",
        },
        {
          address: "alice/api-gateway",
          name: "api-gateway",
          person: "alice",
          machine: "alice-studio",
          agent: "project",
          status: "idle",
          doing: "鉴权网关 · no session online",
          sessions: 0,
          members: [],
          person_name: "春林",
        },
        {
          address: "alice@alice-air/docs",
          name: "docs",
          person: "alice",
          machine: "alice-air",
          agent: "project",
          status: "idle",
          doing: "接口文档",
          sessions: 0,
          members: [],
          person_name: "春林",
        },
      ],
    },
    {
      displayName: { person: "chen-han-bin", name: "陈汉斌" },
      localProjects: [{ path: "/Users/fitz/Desktop/reason", name: "reason" }],
      now,
    },
  );

  assert.equal(model.hasTeam, true);
  assert.equal(model.teamName, "研发一组");
  assert.equal(model.onlineCount, 2);
  assert.equal(model.totalCount, 3);
  // Sorted online first, then alphabetical by person id (not forcing "me" to index 0).
  assert.deepEqual(
    Array.from(model.members.map((m) => m.id)),
    ["alice", "chen-han-bin", "bob"],
  );

  const alice = model.members.find((m) => m.id === "alice");
  assert.equal(alice.online, true);
  assert.equal(alice.displayName, "春林");
  assert.match(alice.deviceInfo, /直连 4ms · 共 2 台设备/);
  assert.equal(alice.projects.length, 2);
  assert.equal(
    alice.projects.find((p) => p.name === "docs").status,
    "offline",
  );
  assert.equal(
    alice.projects.find((p) => p.name === "api-gateway").address,
    "@alice/api-gateway",
  );

  const me = model.members.find((m) => m.isMe);
  assert.equal(me.busy, true);
  assert.equal(me.projects[0].localPath, "/Users/fitz/Desktop/reason");
  assert.deepEqual(
    Array.from(me.projects[0].sessions.map((s) => s.agent)),
    ["Codex", "Claude Code"],
  );
  assert.equal(me.projects[0].doing, "Peerly 桌面端");
});

test("buildRoomModel distinguishes local and Grok cloud devices and displays Chinese project names", () => {
  const mod = loadRoomModule();
  const now = 1_700_000_000_000;
  const model = mod.buildRoomModel(
    {
      team: "研发一组",
      person: "chunlin",
      machine: "2014demacbook-pro",
      machines: [
        { person: "chunlin", machine: "2014demacbook-pro", is_me: true, online: true },
        { person: "chunlin", machine: "grok-cloud", is_me: false, online: true, link: "relay", rtt_ms: 42 },
        { person: "alice", machine: "alice-mbp", is_me: false, online: false, last_seen: now - 3_600_000 },
        { person: "alice", machine: "grok-cloud", is_me: false, online: true, link: "relay", rtt_ms: 30 },
      ],
      sessions: [
        {
          address: "chunlin@grok-cloud/ni-xiang",
          name: "ni-xiang",
          person: "chunlin",
          machine: "grok-cloud",
          agent: "project",
          status: "idle",
          doing: "逆向分析",
          sessions: 1,
          members: [{ name: "grok-1", agent: "grok", status: "idle" }],
        },
        {
          address: "chunlin@grok-cloud/diao-yan",
          name: "diao-yan",
          person: "chunlin",
          machine: "grok-cloud",
          agent: "project",
          status: "idle",
          doing: "技术调研",
          sessions: 1,
          members: [{ name: "grok-2", agent: "grok", status: "idle" }],
        },
        {
          address: "chunlin/wen-dang",
          name: "wen-dang",
          project_name: "文档",
          person: "chunlin",
          machine: "2014demacbook-pro",
          agent: "project",
          status: "idle",
          doing: "团队文档",
          sessions: 0,
          members: [],
        },
        {
          address: "alice@grok-cloud/reason",
          name: "reason",
          person: "alice",
          machine: "grok-cloud",
          agent: "project",
          status: "idle",
          doing: "云端助手",
          sessions: 1,
          members: [{ name: "grok-bot", agent: "grok", status: "idle" }],
        },
      ],
    },
    {
      localProjects: [
        { path: "/Users/chunlin/文档", name: "wen-dang" },
        { path: "/Users/chunlin/ni-xiang", name: "ni-xiang" },
      ],
      grokReceivers: [
        { project: "ni-xiang", project_name: "逆向" },
        { project: "diao-yan", project_name: "调研" },
      ],
      now,
    },
  );

  const me = model.members.find((m) => m.isMe);
  assert.equal(me.deviceInfo, "本机 · Grok 云端");
  const nixiang = me.projects.find((p) => p.name === "ni-xiang");
  const diaoyan = me.projects.find((p) => p.name === "diao-yan");
  const wendang = me.projects.find((p) => p.name === "wen-dang");
  assert.equal(nixiang.displayName, "逆向");
  assert.equal(nixiang.isCloud, true);
  assert.equal(nixiang.device, "Grok 云端");
  assert.equal(nixiang.localPath, null, "cloud project must not bind to a same-named local path");
  assert.equal(diaoyan.displayName, "调研");
  assert.equal(diaoyan.isCloud, true);
  assert.equal(wendang.displayName, "文档");
  assert.equal(wendang.isCloud, false);
  assert.equal(wendang.localPath, "/Users/chunlin/文档");
  assert.equal(mod.matchesRoomSearch(me, "调研"), true);
  assert.equal(mod.matchesRoomSearch(me, "diao-yan"), true);

  // Teammate whose physical machine is offline while Grok cloud stays online.
  const alice = model.members.find((m) => m.id === "alice");
  assert.equal(alice.online, true);
  assert.match(alice.deviceInfo, /^Grok 云端 · alice-mbp · 1 小时前离线$/);

  // Duplicate or default "Grok" labels fall back to project slug to avoid ambiguous pills.
  const dupModel = mod.buildRoomModel(
    {
      team: "研发一组",
      person: "chunlin",
      machine: "2014demacbook-pro",
      machines: [
        { person: "chunlin", machine: "2014demacbook-pro", is_me: true, online: true },
        { person: "chunlin", machine: "grok-cloud", is_me: false, online: true },
      ],
      sessions: [
        { address: "chunlin@grok-cloud/a", name: "a", person: "chunlin", machine: "grok-cloud", agent: "project", status: "idle", sessions: 1 },
        { address: "chunlin@grok-cloud/b", name: "b", person: "chunlin", machine: "grok-cloud", agent: "project", status: "idle", sessions: 1 },
      ],
    },
    {
      grokReceivers: [
        { project: "a", project_name: "共享助手" },
        { project: "b", project_name: "共享助手" },
      ],
    },
  );
  const dupMe = dupModel.members.find((m) => m.isMe);
  assert.deepEqual(
    Array.from(dupMe.projects.map((p) => p.displayName)),
    ["a", "b"],
  );

  // buildGrokDisplayNames prefers project_name over agent_name, falls back to agent_name, and filters default "grok".
  const mapped = mod.buildGrokDisplayNames([
    { project: "p1", project_name: "优先级名称", agent_name: "旧名" },
    { project: "p2", agent_name: "回退名称" },
    { project: "p3", project_name: "Grok", agent_name: "grok" },
    { project: "p4", agent_name: "grok" },
  ]);
  assert.equal(mapped.get("p1"), "优先级名称");
  assert.equal(mapped.get("p2"), "回退名称");
  assert.equal(mapped.has("p3"), false);
  assert.equal(mapped.has("p4"), false);
});

test("createRoomClient.sync updates cloud project displayName once Grok receivers arrive", async () => {
  const mod = loadRoomModule();
  let receivers = [];
  const snapshots = [];
  const client = mod.createRoomClient({
    call(op) {
      if (op === "who") {
        return Promise.resolve({
          team: "研发一组",
          person: "chunlin",
          machine: "mbp",
          machines: [
            { person: "chunlin", machine: "mbp", is_me: true, online: true },
            { person: "chunlin", machine: "grok-cloud", is_me: false, online: true },
          ],
          sessions: [
            {
              address: "chunlin@grok-cloud/diao-yan",
              name: "diao-yan",
              person: "chunlin",
              machine: "grok-cloud",
              agent: "project",
              status: "idle",
              sessions: 1,
              members: [{ name: "grok-1", agent: "grok", status: "idle" }],
            },
          ],
        });
      }
      if (op === "display_name") return Promise.resolve({ person: "chunlin", name: "春林" });
      return Promise.reject(Error(`unexpected ${op}`));
    },
    getGrokReceivers: () => receivers,
    onView: (view) => snapshots.push(view),
  });

  await client.refresh();
  assert.equal(snapshots.at(-1).members[0].projects[0].displayName, "diao-yan");
  receivers = [{ project: "diao-yan", project_name: "调研" }];
  client.sync();
  assert.equal(snapshots.at(-1).members[0].projects[0].displayName, "调研");
});

test("formatProjectStatusSummary merges duplicate sessions into concise Chinese status", () => {
  const mod = loadRoomModule();
  assert.deepEqual(
    JSON.parse(
      JSON.stringify(
        mod.formatProjectStatusSummary({
          status: "idle",
          sessions: [
            { agent: "Claude Code", status: "idle" },
            { agent: "Claude Code", status: "idle" },
          ],
        }),
      ),
    ),
    { text: "2 个 Claude Code 空闲", tone: "idle" },
  );
  assert.deepEqual(
    JSON.parse(
      JSON.stringify(
        mod.formatProjectStatusSummary({
          status: "busy",
          sessions: [
            { agent: "Claude Code", status: "idle" },
            { agent: "Codex", status: "busy" },
          ],
        }),
      ),
    ),
    { text: "Codex 忙碌中 · Claude Code 空闲", tone: "busy" },
  );
  assert.deepEqual(
    JSON.parse(
      JSON.stringify(
        mod.formatProjectStatusSummary({ status: "offline", sessions: [] }),
      ),
    ),
    { text: "设备离线", tone: "offline" },
  );
  assert.deepEqual(
    JSON.parse(
      JSON.stringify(
        mod.formatProjectStatusSummary({ status: "idle", sessions: [], sessionCount: 0 }),
      ),
    ),
    { text: "暂无运行中的会话", tone: "idle" },
  );
});

test("constellation graph folds offline peers past 8 members and connects online peers symmetrically", () => {
  const mod = loadRoomModule();
  const members = Array.from({ length: 12 }, (_, i) => ({
    id: `m${i + 1}`,
    person: `m${i + 1}`,
    nick: `成员${i + 1}`,
    online: i < 8,
    projects: [{ id: `p${i}`, name: `proj-${i}` }],
  }));

  const folded = mod.visibleCanvasMembers(members, null);
  assert.equal(folded.canvas.length, 8);
  assert.equal(folded.foldedOffline.length, 4);

  const focusingOffline = mod.visibleCanvasMembers(members, "m10");
  assert.equal(focusingOffline.canvas.length, 9);
  assert.ok(focusingOffline.canvas.some((m) => m.id === "m10"));

  const positions = mod.computeConstellationLayout(folded.canvas, 608, 556);
  for (const m of folded.canvas) {
    assert.ok(positions[m.id].x > 40 && positions[m.id].x < 568);
    assert.ok(positions[m.id].y > 80 && positions[m.id].y < 500);
  }

  const edges = mod.computeConstellationEdges(folded.canvas, positions);
  assert.ok(edges.length >= 8 && edges.length <= 16);
  const keys = new Set(
    edges.map(([a, b]) => (a.id < b.id ? `${a.id}|${b.id}` : `${b.id}|${a.id}`)),
  );
  assert.equal(keys.size, edges.length, "constellation edges must be deduplicated");
});

test("createRoomClient sends expected daemon RPC payloads for join, create, invite, and leave", async () => {
  const mod = loadRoomModule();
  const calls = [];
  const client = mod.createRoomClient({
    call(op, args) {
      calls.push({ op, args });
      if (op === "who") {
        return Promise.resolve({
          team: null,
          person: "fitz",
          machine: "mbp",
          machines: [],
          sessions: [],
        });
      }
      if (op === "display_name") {
        return Promise.resolve({ person: "fitz", name: args.name ?? "陈汉斌" });
      }
      if (op === "join" || op === "create_team") {
        return Promise.resolve({ team_name: "研发一组", person: "chen-han-bin" });
      }
      if (op === "link") {
        return Promise.resolve({ url: "https://relay.maxgent.cc/join/abc#def" });
      }
      if (op === "invite") {
        return Promise.resolve({ code: "https://relay.maxgent.cc/join/me#123", hours: 24 });
      }
      if (op === "leave") {
        return Promise.resolve("Left team");
      }
      return Promise.reject(Error(`unexpected op ${op}`));
    },
  });

  await client.refresh();
  assert.equal(client.view().loaded, true);
  assert.equal(client.view().hasTeam, false);
  assert.equal(client.view().nickname, "陈汉斌");

  await client.joinTeam({
    ticket: "邀请你加入：https://relay.maxgent.cc/join/abc#def！",
    person: "陈汉斌",
  });
  assert.deepEqual(JSON.parse(JSON.stringify(calls.at(-1))), {
    op: "join",
    args: {
      ticket: "https://relay.maxgent.cc/join/abc#def",
      person: "陈汉斌",
    },
  });

  await client.createTeam({
    name: "研发一组",
    person: "chen-han-bin",
    written: "陈汉斌",
    relay: "https://relay.example.com",
  });
  assert.deepEqual(JSON.parse(JSON.stringify(calls.at(-1))), {
    op: "create_team",
    args: {
      name: "研发一组",
      person: "chen-han-bin",
      written: "陈汉斌",
      relay: "https://relay.example.com",
    },
  });

  await client.getLink(true);
  assert.deepEqual(JSON.parse(JSON.stringify(calls.at(-1))), { op: "link", args: { new: true } });

  await client.createPersonalInvite(24);
  assert.deepEqual(JSON.parse(JSON.stringify(calls.at(-1))), { op: "invite", args: { me: true, hours: 24 } });

  await client.leaveTeam(true);
  assert.deepEqual(JSON.parse(JSON.stringify(calls.at(-1))), { op: "leave", args: { force: true } });
});

test("syncClampedToggle shows expand only when collapsed text actually overflows at full width", () => {
  const mod = loadRoomModule();
  // Text that fits in 2 lines at full width (button hidden), even if showing the button would narrow it.
  const button = { hidden: false };
  const text = {
    get clientHeight() {
      return 39;
    },
    get scrollHeight() {
      return button.hidden ? 39 : 58;
    },
  };
  assert.equal(mod.syncClampedToggle(text, button, false), false);
  assert.equal(button.hidden, true);

  // Truly clamped text (3+ lines even at full width) reveals the toggle.
  const clamped = { clientHeight: 39, scrollHeight: 58 };
  assert.equal(mod.syncClampedToggle(clamped, button, false), true);
  assert.equal(button.hidden, false);

  // Expanded state always keeps the collapse button visible.
  const expandedText = { clientHeight: 58, scrollHeight: 58 };
  assert.equal(mod.syncClampedToggle(expandedText, button, true), true);
  assert.equal(button.hidden, false);
});

test("room project dock hides expand when description fits in two lines and tracks resize overflow", async () => {
  const listeners = { document: {}, window: {}, nav: {}, pane: {} };
  let overlayHtml = "";
  let doingMetrics = { clientHeight: 39, scrollHeight: 39 };
  let toggleEl = null;
  let doingEl = null;

  function syncOverlayElements() {
    const hasToggle = overlayHtml.includes("room-desc-toggle");
    toggleEl = hasToggle
      ? {
          hidden: /class="[^"]*room-desc-toggle[^"]*"[^>]*\bhidden\b/.test(overlayHtml),
          expanded: /class="[^"]*room-desc-toggle[^"]*"[^>]*aria-expanded="true"/.test(overlayHtml),
        }
      : null;
    doingEl = overlayHtml.includes("room-dock-doing")
      ? {
          expanded: /class="room-dock-doing expanded"/.test(overlayHtml),
          get clientHeight() {
            return doingMetrics.clientHeight;
          },
          get scrollHeight() {
            return doingMetrics.scrollHeight;
          },
        }
      : null;
  }

  const noopEl = () => ({
    innerHTML: "",
    setAttribute() {},
    querySelector: () => null,
    classList: { toggle() {} },
  });
  const overlay = {
    get innerHTML() {
      return overlayHtml;
    },
    set innerHTML(value) {
      overlayHtml = value;
      syncOverlayElements();
    },
    querySelector: () => null,
  };
  let svgPresent = false;
  const pane = {
    hidden: true,
    className: "",
    set innerHTML(value) {
      svgPresent = value.includes("room-constellation-svg");
      if (!svgPresent) {
        overlayHtml = "";
        syncOverlayElements();
      }
    },
    addEventListener(type, fn) {
      listeners.pane[type] = fn;
    },
    querySelector(selector) {
      if (selector === "#room-constellation-svg") return svgPresent ? {} : null;
      if (selector === "#room-stage-overlay") return svgPresent ? overlay : null;
      if (selector === ".room-dock-doing") return doingEl;
      if (selector === ".room-desc-toggle") return toggleEl;
      if (selector.startsWith("#room-layer-")) return noopEl();
      return null;
    },
  };
  const nav = {
    disabled: false,
    innerHTML: "",
    setAttribute() {},
    removeAttribute() {},
    addEventListener(type, fn) {
      listeners.nav[type] = fn;
    },
  };

  const context = vm.createContext({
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
    setTimeout,
    clearTimeout,
    setInterval: () => 1,
    clearInterval() {},
    requestAnimationFrame: () => 1,
    cancelAnimationFrame() {},
    performance: { now: () => 0 },
    matchMedia: () => ({ matches: true }),
    document: {
      hidden: false,
      querySelector(selector) {
        if (selector === "#room-nav") return nav;
        if (selector === "#room-content") return pane;
        return null;
      },
      addEventListener(type, fn) {
        listeners.document[type] = fn;
      },
    },
    window: {
      addEventListener(type, fn) {
        listeners.window[type] = fn;
      },
    },
  });
  vm.runInContext(roomSource, context, { filename: roomJsPath });

  const longFittingDoing =
    "云端开发调度：接收针对 maxgent-ai/* 仓库的开发、调研、代码评审、问题排查任务，通过 maxgent-ai/reason 的 GitHub Actions 在云端执行，回传结论/PR";
  const shortNarrowDoing = "简短项目说明在窄窗口下溢出";

  const room = context.mountRoom({
    call(op) {
      if (op === "who") {
        return Promise.resolve({
          team: "研发一组",
          person: "alice",
          machine: "xidemacbook-air",
          machines: [{ person: "alice", machine: "xidemacbook-air", is_me: true, online: true }],
          sessions: [
            {
              address: "alice/a-online-claude",
              name: "a-online-claude",
              person: "alice",
              machine: "xidemacbook-air",
              agent: "project",
              status: "busy",
              doing: `${longFittingDoing} · 3 sessions online`,
              sessions: 3,
              members: [],
            },
            {
              address: "alice/b-narrow",
              name: "b-narrow",
              person: "alice",
              machine: "xidemacbook-air",
              agent: "project",
              status: "idle",
              doing: shortNarrowDoing,
              sessions: 0,
              members: [],
            },
          ],
        });
      }
      return Promise.resolve({ person: "alice", name: "Alice" });
    },
    esc: (v) => String(v ?? ""),
    toast() {},
    getLocalProjects: () => [],
  });

  room.enter();
  await new Promise((resolve) => setImmediate(resolve));

  // Focus member: selects a-online-claude (96 chars, fits in 2 lines -> no expand button).
  listeners.pane.click({
    target: {
      closest(sel) {
        if (sel === "[data-room-member]") return { dataset: { roomMember: "alice" } };
        return null;
      },
    },
  });
  assert.ok(toggleEl, "toggle element is rendered for layout measurement");
  assert.equal(toggleEl.hidden, true, "description fitting in 2 lines must not show 展开");

  // Switch to b-narrow (short string, but overflowing on a narrow viewport -> shows 展开).
  doingMetrics = { clientHeight: 39, scrollHeight: 58 };
  listeners.pane.click({
    target: {
      closest(sel) {
        if (sel === "[data-room-proj]") {
          return { dataset: { roomProj: "alice/xidemacbook-air/b-narrow" } };
        }
        return null;
      },
    },
  });
  assert.equal(toggleEl.hidden, false, "clamped description must show 展开 regardless of char length");
  assert.equal(toggleEl.expanded, false);

  // Clicking toggle expands the description and keeps 收起 visible.
  doingMetrics = { clientHeight: 58, scrollHeight: 58 };
  listeners.pane.click({
    target: {
      closest(sel) {
        if (sel === "[data-room-action]") return { dataset: { roomAction: "toggle-desc" } };
        return null;
      },
    },
  });
  assert.equal(doingEl.expanded, true);
  assert.equal(toggleEl.hidden, false);
  assert.equal(toggleEl.expanded, true);

  // Collapsing and widening viewport so it now fits hides 展开 on resize.
  doingMetrics = { clientHeight: 39, scrollHeight: 58 };
  listeners.pane.click({
    target: {
      closest(sel) {
        if (sel === "[data-room-action]") return { dataset: { roomAction: "toggle-desc" } };
        return null;
      },
    },
  });
  assert.equal(toggleEl.hidden, false);
  doingMetrics = { clientHeight: 39, scrollHeight: 39 };
  listeners.window.resize();
  assert.equal(toggleEl.hidden, true, "widening viewport hides 展开 once text fits");
});

test("room.js and projects.html stay compliant with strict style-src and script-src CSP", () => {
  assert.doesNotMatch(
    roomSource,
    /\bon(?:click|input|change|submit)\s*=/i,
    "room.js must not emit inline event handlers",
  );
  assert.doesNotMatch(
    roomSource,
    /\bstyle\s*=\s*["']/,
    "room.js must not emit inline style attributes under strict style-src 'self'",
  );
  assert.match(projectsHtml, /<script src="\/room\.js" defer><\/script>/);
  assert.match(projectsHtml, /id="room-nav"/);
  assert.match(projectsHtml, /id="room-content"/);
});
