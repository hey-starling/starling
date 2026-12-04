const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");
const path = require("node:path");

const jsPath = path.join(__dirname, "../src/daemon/gui/projects.js");
const htmlPath = path.join(__dirname, "../src/daemon/gui/projects.html");
const jsSource = fs.readFileSync(jsPath, "utf8");
const htmlSource = fs.readFileSync(htmlPath, "utf8");

function loadHelpers() {
  const start = jsSource.indexOf("function hostAgentPresentation(");
  const end = jsSource.indexOf("function renderProjectAgentHint(");
  assert.ok(start >= 0 && end > start, "hostAgentPresentation & projectAgentWarning slice");
  const ctx = vm.createContext({ hostAgentsReport: null });
  vm.runInContext(jsSource.slice(start, end), ctx, { filename: jsPath });
  return ctx;
}

test("hostAgentPresentation covers all host states and AGY CLI actions", () => {
  const ctx = loadHelpers();

  const ready = ctx.hostAgentPresentation({
    id: "codex",
    name: "Codex",
    primary: true,
    installed: true,
    wired: true,
    cli_installed: true,
    can_spawn: true,
    can_install_cli: false,
    issues: [],
  });
  assert.equal(ready.statusText, "已接入");
  assert.equal(ready.statusClass, "ready");
  assert.equal(ready.actionLabel, null);

  const missingCli = ctx.hostAgentPresentation({
    id: "agy",
    name: "Antigravity (AGY)",
    primary: true,
    installed: true,
    wired: true,
    cli_installed: false,
    can_spawn: false,
    can_install_cli: true,
    issues: [],
  });
  assert.equal(missingCli.statusText, "仅收发 · 缺 CLI");
  assert.equal(missingCli.actionLabel, "安装 agy CLI");
  assert.equal(missingCli.installCli, true);

  const unwiredAgy = ctx.hostAgentPresentation({
    id: "agy",
    name: "Antigravity (AGY)",
    primary: true,
    installed: true,
    wired: false,
    cli_installed: false,
    can_spawn: false,
    can_install_cli: true,
    issues: [],
  });
  assert.equal(unwiredAgy.statusText, "未接入");
  assert.equal(unwiredAgy.actionLabel, "一键安装并接入");
  assert.equal(unwiredAgy.installCli, true);

  const issueCodex = ctx.hostAgentPresentation({
    id: "codex",
    name: "Codex",
    primary: true,
    installed: true,
    wired: true,
    cli_installed: true,
    can_spawn: true,
    can_install_cli: false,
    issues: ["Codex 的 Hook 尚未信任"],
  });
  assert.equal(issueCodex.statusText, "需确认");
  assert.equal(issueCodex.actionLabel, "修复");
  assert.equal(issueCodex.installCli, false);
});

test("projectAgentWarning warns only when chosen default agent cannot spawn", () => {
  const ctx = loadHelpers();
  const report = {
    agents: [
      { id: "codex", name: "Codex", installed: true, wired: true, cli_installed: true, can_spawn: true },
      { id: "agy", name: "Antigravity (AGY)", installed: true, wired: true, cli_installed: false, can_spawn: false },
      { id: "claude", name: "Claude Code", installed: false, wired: false, cli_installed: false, can_spawn: false },
    ],
  };

  assert.equal(ctx.projectAgentWarning("auto", report), "");
  assert.equal(ctx.projectAgentWarning("codex", report), "");
  assert.match(ctx.projectAgentWarning("agy", report), /CLI/);
  assert.match(ctx.projectAgentWarning("claude", report), /尚未安装/);
});

test("projects.html exposes Local Agents inside the unified Settings panel without extra tools section", () => {
  assert.match(htmlSource, /id="open-settings"/);
  assert.match(htmlSource, /id="settings-nav-dot"/);
  assert.match(htmlSource, /id="settings-tab-agents"/);
  assert.match(htmlSource, /id="agents-nav-dot"/);
  assert.match(htmlSource, /id="agents-overview"/);
  assert.match(htmlSource, /id="agents-primary-list"/);
  assert.match(htmlSource, /id="agents-wire-all"/);
  assert.doesNotMatch(htmlSource, /id="open-agents"/);
  assert.doesNotMatch(htmlSource, /id="agents-extra-section"/);
  assert.doesNotMatch(htmlSource, /id="agents-extra-list"/);
});

test("renderHostAgents only renders primary hosts, syncs both Settings and Agents attention dots, and ignores non-primary attention", () => {
  const start = jsSource.indexOf("function hostAgentPresentation(");
  const end = jsSource.indexOf("async function refreshHostAgents(");
  assert.ok(start >= 0 && end > start, "renderHostAgents slice");
  const elements = {
    "#agents-wire-all": { hidden: true, disabled: false },
    "#agents-refresh": { disabled: false },
    "#agents-primary-list": { innerHTML: "" },
  };
  const agentsNavDot = { hidden: true };
  const settingsNavDot = { hidden: true };
  const ctx = vm.createContext({
    $: (sel) => elements[sel] || null,
    esc: (s) => String(s ?? ""),
    draftFor: () => null,
    agentsNavDot,
    settingsNavDot,
    hostAgentsBusy: false,
    hostAgentsReport: {
      agents: [
        {
          id: "codex",
          name: "Codex",
          primary: true,
          installed: true,
          wired: true,
          cli_installed: true,
          can_spawn: true,
          can_install_cli: false,
          issues: [],
          needs_attention: false,
        },
        {
          id: "cursor",
          name: "Cursor",
          primary: false,
          installed: true,
          wired: false,
          cli_installed: true,
          can_spawn: false,
          can_install_cli: false,
          issues: [],
          needs_attention: true,
        },
      ],
    },
  });
  vm.runInContext(jsSource.slice(start, end), ctx, { filename: jsPath });
  ctx.renderHostAgents();
  assert.equal(agentsNavDot.hidden, true);
  assert.equal(settingsNavDot.hidden, true);
  assert.equal(elements["#agents-wire-all"].hidden, true);
  assert.match(elements["#agents-primary-list"].innerHTML, /Codex/);
  assert.doesNotMatch(elements["#agents-primary-list"].innerHTML, /Cursor/);

  // Primary agent attention lights up both the Agents tab dot and the sidebar Settings dot.
  ctx.hostAgentsReport.agents[0].needs_attention = true;
  ctx.renderHostAgents();
  assert.equal(agentsNavDot.hidden, false);
  assert.equal(settingsNavDot.hidden, false);
});
