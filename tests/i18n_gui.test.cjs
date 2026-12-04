const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const guiDir = path.join(__dirname, "../src/daemon/gui");
const i18nSrc = fs.readFileSync(path.join(guiDir, "i18n.js"), "utf8");
const feishuSrc = fs.readFileSync(path.join(guiDir, "feishu.js"), "utf8");
const grokSrc = fs.readFileSync(path.join(guiDir, "grok.js"), "utf8");
const roomSrc = fs.readFileSync(path.join(guiDir, "room.js"), "utf8");
const projectsSrc = fs.readFileSync(path.join(guiDir, "projects.js"), "utf8");
const htmlSrc = fs.readFileSync(path.join(guiDir, "projects.html"), "utf8");
const cssSrc = fs.readFileSync(path.join(guiDir, "projects.css"), "utf8");

function between(source, start, end) {
  const from = source.indexOf(start);
  const to = source.indexOf(end, from);
  assert.notEqual(from, -1, `missing ${start}`);
  assert.notEqual(to, -1, `missing ${end}`);
  return source.slice(from, to);
}

test("i18n.js toggles static DOM text, attributes, and html lang/data-lang cleanly", () => {
  const attrs = (initial = {}) => {
    const map = new Map(Object.entries(initial));
    return {
      textContent: "",
      dataset: {},
      getAttribute(k) {
        return map.has(k) ? map.get(k) : null;
      },
      setAttribute(k, v) {
        map.set(k, String(v));
      },
    };
  };
  const labelEl = Object.assign(attrs(), {
    textContent: "本机项目",
    dataset: { i18nEn: "Local Projects" },
  });
  const inputEl = Object.assign(attrs({ placeholder: "按名称查找", "aria-label": "按名称查找项目" }), {
    dataset: { i18nPlaceholderEn: "Filter by name", i18nAriaEn: "Filter projects by name" },
  });
  const docEl = { lang: "zh-CN", dataset: {} };
  const ctx = vm.createContext({
    navigator: { language: "zh-CN" },
    document: {
      documentElement: docEl,
      querySelectorAll(sel) {
        if (sel === "[data-i18n-en]") return [labelEl];
        if (sel === "[data-i18n-placeholder-en]") return [inputEl];
        if (sel === "[data-i18n-aria-en]") return [inputEl];
        return [];
      },
    },
  });
  vm.runInContext(i18nSrc, ctx, { filename: "i18n.js" });

  assert.equal(ctx.peerlyI18n.lang(), "zh");
  assert.equal(labelEl.textContent, "本机项目");
  assert.equal(docEl.dataset.lang, "zh");

  let notified = "";
  ctx.peerlyI18n.onChange((lang) => {
    notified = lang;
  });
  ctx.peerlyI18n.setLang("en");
  assert.equal(notified, "en");
  assert.equal(docEl.lang, "en");
  assert.equal(docEl.dataset.lang, "en");
  assert.equal(labelEl.textContent, "Local Projects");
  assert.equal(inputEl.getAttribute("placeholder"), "Filter by name");
  assert.equal(inputEl.getAttribute("aria-label"), "Filter projects by name");

  ctx.peerlyI18n.setLang("zh");
  assert.equal(labelEl.textContent, "本机项目");
  assert.equal(inputEl.getAttribute("placeholder"), "按名称查找");
});

test("projects.html loads i18n.js first, exposes language controls in Settings, and pairs static copy", () => {
  const i18nIdx = htmlSrc.indexOf('<script src="/i18n.js" defer></script>');
  const feishuIdx = htmlSrc.indexOf('<script src="/feishu.js" defer></script>');
  assert.ok(i18nIdx > 0 && i18nIdx < feishuIdx, "i18n.js must load before other GUI scripts");
  assert.match(htmlSrc, /id="lang-zh"[^>]*data-set-lang="zh"/);
  assert.match(htmlSrc, /id="lang-en"[^>]*data-set-lang="en"/);
  assert.doesNotMatch(htmlSrc, /id="toggle-language"/);
  assert.match(cssSrc, /html\[data-lang="en"\]\s+\.folder-list\.empty::before/);

  // Verify syncLanguageControls toggles aria-pressed on the segmented buttons.
  const attrs = () => {
    const map = new Map();
    return {
      setAttribute(k, v) {
        map.set(k, String(v));
      },
      getAttribute(k) {
        return map.get(k) ?? null;
      },
    };
  };
  const zhBtn = attrs();
  const enBtn = attrs();
  const ctx = vm.createContext({
    navigator: { language: "zh-CN" },
    $: (sel) => (sel === "#lang-zh" ? zhBtn : sel === "#lang-en" ? enBtn : null),
  });
  vm.runInContext(i18nSrc, ctx, { filename: "i18n.js" });
  vm.runInContext(
    between(projectsSrc, "function syncLanguageControls()", "function rerenderForLanguage()"),
    ctx,
    { filename: "projects.js" },
  );
  ctx.syncLanguageControls();
  assert.equal(zhBtn.getAttribute("aria-pressed"), "true");
  assert.equal(enBtn.getAttribute("aria-pressed"), "false");
  ctx.peerlyI18n.setLang("en");
  ctx.syncLanguageControls();
  assert.equal(zhBtn.getAttribute("aria-pressed"), "false");
  assert.equal(enBtn.getAttribute("aria-pressed"), "true");
});

test("feishu.js, grok.js, room.js, and projects.js helpers render English when peerlyI18n is en", async () => {
  const ctx = vm.createContext({
    navigator: { language: "en-US" },
    TextEncoder,
    Date,
    Math,
    CSS: { escape: (v) => String(v) },
    esc: (v) => String(v ?? ""),
    icon: () => "<svg></svg>",
    agents: { auto: "自动选择", codex: "Codex", claude: "Claude Code", agy: "AGY" },
  });
  vm.runInContext(i18nSrc, ctx, { filename: "i18n.js" });
  ctx.peerlyI18n.setLang("en");
  vm.runInContext(feishuSrc, ctx, { filename: "feishu.js" });
  vm.runInContext(grokSrc, ctx, { filename: "grok.js" });
  vm.runInContext(roomSrc, ctx, { filename: "room.js" });
  vm.runInContext(
    between(projectsSrc, "function inlineActions(", "function descriptionField(") +
      between(projectsSrc, "function receptionFields(", "function toggleReception(") +
      between(projectsSrc, "function hostAgentPresentation(", "function renderProjectAgentHint("),
    ctx,
    { filename: "projects.js" },
  );

  // Feishu
  const fView = ctx.feishuViewState({ state: "ready", ready: true, callback_ready: true, callback_supported: true });
  assert.equal(fView.status, "Notifications and click-to-open ready");

  // Grok validation
  const grok = ctx.createGrokProjects({
    call: async () => ({ account: { person: "alex", active: true, revision: 1 }, receivers: [], mcp_url: "" }),
  });
  await grok.refresh();
  grok.create();
  grok.edit({ project_name: "", webhook_url: "http://insecure.example" });
  const saved = await grok.save();
  assert.equal(saved, false);
  assert.match(grok.view().draft.error, /Enter a project name/);

  // Room
  assert.equal(ctx.shortAvatarLabel("Alice", "alice", true), "Me");
  assert.equal(ctx.formatAgo(0), "Offline");
  assert.equal(ctx.formatMachineMeta({ machine: "mac", is_me: true }), "mac · This Mac");
  assert.equal(ctx.cleanDoingSummary("", "offline"), "This device is offline and can receive messages once online.");
  assert.equal(ctx.formatProjectStatusSummary({ status: "offline" }).text, "Device offline");
  assert.match(ctx.parseRoomError("that's not an invite").text, /not a valid room invite/);

  // Projects helpers
  const actionsHtml = ctx.inlineActions("folder", "folders", "linked folders", "Unsaved folder changes");
  assert.match(actionsHtml, />Cancel<\/button>/);
  assert.match(actionsHtml, />Save<\/button>/);
  const settingsHtml = ctx.receptionFields({ agent: "auto" }, true);
  assert.match(settingsHtml, /Default Agent/);
  assert.match(settingsHtml, />Auto<\/span>/);

  const agyView = ctx.hostAgentPresentation({
    id: "agy",
    name: "AGY",
    primary: true,
    installed: true,
    wired: true,
    cli_installed: false,
    can_install_cli: true,
    issues: [],
  });
  assert.equal(agyView.statusText, "No CLI");
  assert.equal(agyView.actionLabel, "Install agy CLI");

  const warn = ctx.projectAgentWarning("codex", {
    agents: [{ id: "codex", name: "Codex", installed: false, wired: false, cli_installed: false, can_spawn: false }],
  });
  assert.match(warn, /Codex is not installed/);
});

test("dynamic status nodes omit static data-i18n-en and same-language setLang does not clobber DOM", () => {
  for (const id of [
    "channel-feishu-status",
    "channel-feishu-open",
    "notification-state",
    "notification-begin",
    "notification-test",
    "update-state-copy",
    "check-update-label",
  ]) {
    const tagMatch = htmlSrc.match(new RegExp(`<[^>]*id="${id}"[^>]*>`));
    assert.ok(tagMatch, `missing #${id} in projects.html`);
    assert.doesNotMatch(
      tagMatch[0],
      /\bdata-i18n(?:-aria|-title)?-en=/,
      `#${id} is dynamically rendered and must not carry static data-i18n-*-en`,
    );
  }

  let applyCount = 0;
  const labelEl = {
    textContent: "本机项目",
    dataset: { i18nEn: "Local Projects" },
  };
  const docEl = { lang: "zh-CN", dataset: {} };
  const ctx = vm.createContext({
    navigator: { language: "zh-CN" },
    document: {
      documentElement: docEl,
      querySelectorAll(sel) {
        if (sel === "[data-i18n-en]") {
          applyCount += 1;
          return [labelEl];
        }
        return [];
      },
    },
  });
  vm.runInContext(i18nSrc, ctx, { filename: "i18n.js" });
  assert.equal(applyCount, 1);

  ctx.peerlyI18n.setLang("en");
  assert.equal(applyCount, 2);
  // Repeating setLang with the already-active language must not re-run applyStaticDom without notifying listeners.
  ctx.peerlyI18n.setLang("en");
  assert.equal(applyCount, 2);
});

test("rerenderForLanguage preserves unsaved form edits, open editors, and re-renders !loaded error page", () => {
  const makeEl = (extra = {}) => {
    const attrs = new Map();
    return {
      hidden: false,
      innerHTML: "",
      textContent: "",
      setAttribute(k, v) {
        attrs.set(k, String(v));
      },
      getAttribute(k) {
        return attrs.get(k) ?? null;
      },
      ...extra,
    };
  };

  // Case 1: loaded === true with unsaved form input and open editors.
  const order = [];
  const form = {
    elements: {
      description: { value: "unsaved user description" },
      agent: { value: "codex" },
      allow_home: { checked: true },
    },
  };
  const draft = { description: "old", agent: "auto", allowHome: false };
  const descEditor = makeEl({ hidden: false });
  const receptionPanel = makeEl({ hidden: false });
  const receptionToggle = makeEl();
  const zhBtn = makeEl();
  const enBtn = makeEl();
  const elements = {
    "#lang-zh": zhBtn,
    "#lang-en": enBtn,
    "#project-form": form,
    "#description-editor": descEditor,
    "#reception-panel": receptionPanel,
    "#toggle-reception": receptionToggle,
  };
  let renderedDraftDescription = "";
  let reopenedDescription = false;
  let reopenedReception = false;
  const ctxLoaded = vm.createContext({
    navigator: { language: "zh-CN" },
    loaded: true,
    feishuView: { state: "ready", ready: true, bound: true },
    initialLoadState: null,
    $: (sel) => elements[sel] || null,
    draftFor: () => draft,
    render() {
      order.push("render");
      renderedDraftDescription = draft.description;
      descEditor.hidden = true;
      receptionPanel.hidden = true;
    },
    setDescriptionEditing(open) {
      reopenedDescription = open;
      descEditor.hidden = !open;
    },
    setDisclosure(button, panel, open) {
      reopenedReception = open;
      panel.hidden = !open;
      button.setAttribute("aria-expanded", String(open));
    },
    renderHostAgents() {
      order.push("agents");
    },
    renderNotifications() {
      order.push("notifications");
    },
    syncNotificationPlaceholder() {},
  });
  vm.runInContext(i18nSrc, ctxLoaded, { filename: "i18n.js" });
  vm.runInContext(
    between(projectsSrc, "function readForm()", "function foldersFrom(") +
      between(projectsSrc, "function syncLanguageControls()", "globalThis.peerlyI18n?.onChange?.("),
    ctxLoaded,
    { filename: "projects.js" },
  );

  ctxLoaded.peerlyI18n.setLang("en");
  ctxLoaded.rerenderForLanguage();
  assert.equal(renderedDraftDescription, "unsaved user description", "readForm must run before render(false)");
  assert.equal(draft.agent, "codex");
  assert.equal(draft.allowHome, true);
  assert.equal(reopenedDescription, true, "open description editor stays open after language switch");
  assert.equal(reopenedReception, true, "open reception panel stays open after language switch");
  assert.deepEqual(Array.from(order), ["render", "agents", "notifications"]);

  // Case 2: !loaded error page re-renders in the new language and preserves feishu load-failed state.
  const errElements = {
    "#lang-zh": makeEl(),
    "#lang-en": makeEl(),
    "#project-items": makeEl(),
    "#content": makeEl(),
    "#channel-feishu-status": makeEl({ textContent: "读取失败" }),
    "#notification-state": makeEl({ textContent: "HTTP 500" }),
  };
  const feishuEntry = makeEl();
  const ctxErr = vm.createContext({
    navigator: { language: "zh-CN" },
    loaded: false,
    feishuView: undefined,
    feishuLoadError: "HTTP 500",
    feishuEntry,
    esc: (v) => String(v ?? ""),
    $: (sel) => errElements[sel] || null,
    readForm() {},
    render() {
      throw Error("render() must not run when !loaded");
    },
    renderHostAgents() {},
    renderNotifications() {},
  });
  vm.runInContext(i18nSrc, ctxErr, { filename: "i18n.js" });
  vm.runInContext(
    between(projectsSrc, "function renderInitialError(", "async function requestNativeReconnect(") +
      between(projectsSrc, "function setNotificationText(", "function renderNotifications(") +
      between(projectsSrc, "function syncLanguageControls()", "globalThis.peerlyI18n?.onChange?.("),
    ctxErr,
    { filename: "projects.js" },
  );

  ctxErr.renderInitialError("Connection failed");
  assert.match(errElements["#project-items"].innerHTML, /未连接/);
  assert.match(errElements["#content"].innerHTML, /重试/);

  ctxErr.peerlyI18n.setLang("en");
  ctxErr.rerenderForLanguage();
  assert.match(errElements["#project-items"].innerHTML, /Disconnected/);
  assert.match(errElements["#content"].innerHTML, /Retry/);
  assert.equal(errElements["#channel-feishu-status"].textContent, "Load failed");
  assert.equal(errElements["#notification-state"].textContent, "HTTP 500");
});
