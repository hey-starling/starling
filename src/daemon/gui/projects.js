"use strict";

const $ = (selector) => document.querySelector(selector);
const shapes = {
  folder: "M3 7h6l2 2h10v11H3V7Zm0 0V4h6l2 3h10v2",
  plus: "M12 5v14M5 12h14",
  check: "m5 12 4 4L19 6",
  close: "m6 6 12 12M6 18 18 6",
  minus: "M5 12h14",
  more: "M5 11.5v1m7-1v1m7-1v1",
  edit: "m15 5 4 4M4 20l4-1L20 7a2.8 2.8 0 0 0-4-4L4 15z",
  browse:
    "M3 7a2 2 0 0 1 2-2h4l3 2h7a2 2 0 0 1 2 2v2M3 7v11a2 2 0 0 0 2 2h13a2 2 0 0 0 2-1.4l2-7.6H8a2 2 0 0 0-2 1.4L4 19",
  return: "M20 5v6a4 4 0 0 1-4 4H4m0 0 4-4m-4 4 4 4",
  chevron: "m6 9 6 6 6-6",
};
const icon = (name) =>
  `<svg class="icon" viewBox="0 0 24 24" aria-hidden="true"><path d="${shapes[name] || shapes.folder}"/></svg>`;
const esc = (value) =>
  String(value ?? "").replace(
    /[&<>"']/g,
    (c) =>
      ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[
        c
      ],
  );
const reducedMotion = matchMedia("(prefers-reduced-motion: reduce)");
const clone = (value) => JSON.parse(JSON.stringify(value));
const modalNode = $("#modal");
const nativeDialog =
  typeof modalNode.showModal === "function" &&
  typeof modalNode.close === "function";
const dialogOpen = () => modalNode.hasAttribute("open");
let modalLayer, backgroundAria;
if (!nativeDialog) {
  modalLayer = document.createElement("div");
  modalLayer.className = "dialog-layer";
  modalLayer.hidden = true;
  modalNode.before(modalLayer);
  modalLayer.append(modalNode);
  modalNode.classList.add("dialog-fallback");
  $("#modal-shade").classList.add("dialog-fallback-shade");
}
modalNode.setAttribute("role", "dialog");
modalNode.setAttribute("aria-modal", "true");
modalNode.setAttribute("aria-labelledby", "modal-title");
modalNode.tabIndex = -1;
const drafts = new Map();
const projectList = $("#project-list");
const projectGroups = $("#project-groups");
const projectItems = $("#project-items");
const projectFind = $("#project-find");
const projectFilter = $("#project-filter");
const projectQuery = $("#project-query");
const projectPane = $("#content");
const workflowsPane = $("#workflows-content");
const workflowsNav = $("#workflows-nav");
const settingsNav = $("#open-settings");
const settingsNavDot = $("#settings-nav-dot");
const settingsPane = $("#settings-pane");
const settingsGeneral = $("#settings-general");
const agentsNavDot = $("#agents-nav-dot");
const agentsOverview = $("#agents-overview");
const notificationOverview = $("#notifications-overview");
const notificationDetail = $("#notifications-detail");
const feishuEntry = $("#channel-feishu-open");
let activeSettingsTab = "general";
let notificationViewMode = "overview";
const editableFields = ["name", "description", "folders", "agent", "executionMode"];
const agents = { auto: "自动选择", codex: "Codex", claude: "Claude Code", agy: "AGY", cursor: "Cursor" };
const executionModes = { inherit: "跟随全局", auto: "自动执行", review: "执行前确认" };
let globalExecutionMode = "auto";
const t = (zh, en) => (globalThis.peerlyI18n?.isEn() ? en : zh);
const agentLabel = (value) => (value === "auto" ? t("自动选择", "Auto") : agents[value] || value);
// Inside Peerly the app picks folders in the system's panel and says where they are, which a page is never told.
const nativeBridge = window.webkit?.messageHandlers?.peerly;
document.documentElement.classList.toggle("native", Boolean(nativeBridge));
let projects = [],
  candidates = [],
  candidatesLoaded = false,
  imports = [],
  registerFolders = [],
  selectedPath;
let csrf,
  sequence = 1,
  loaded = false,
  busy = false,
  refreshVersion = 0;
let autoReconnectTried = false,
  autoReconnectTimer;
let grokProjects, room, boards, pendingPane = null;
let hostAgentsReport = null,
  hostAgentsBusy = false;
let modalVersion = 0,
  modalOpener,
  confirmAction,
  modalBusy = false;
let toastVersion = 0,
  toastTimer;

function stopMotion(node) {
  node
    ?.getAnimations()
    .filter((animation) => animation.id === "peerly")
    .forEach((animation) => animation.cancel());
}
function motion(node, frames, options = {}) {
  stopMotion(node);
  if (!node || reducedMotion.matches) return null;
  const animation = node.animate(frames, {
    duration: 240,
    easing: "cubic-bezier(.32,.72,0,1)",
    ...options,
  });
  animation.id = "peerly";
  return animation;
}
const finished = (animation) =>
  animation ? animation.finished.catch(() => {}) : Promise.resolve();

async function request(path, options = {}, timeoutMs = 20000) {
  const controller = new AbortController();
  const timeout = setTimeout(() => controller.abort(), timeoutMs);
  let response;
  try {
    response = await fetch(path, {
      ...options,
      signal: controller.signal,
    });
  } catch {
    throw Error(
      globalThis.peerlyI18n?.isEn()
        ? "Cannot connect to Starling. Close and reopen the window."
        : "无法连接 Starling，请关闭窗口后重新打开。",
    );
  } finally {
    clearTimeout(timeout);
  }
  if (response.status === 401) {
    csrf = undefined;
    const message = globalThis.peerlyI18n?.isEn()
      ? "This window session expired. Close and reopen the window."
      : "窗口已过期，请关闭窗口后重新打开。";
    if (
      typeof loaded !== "undefined" &&
      loaded &&
      typeof nativeBridge !== "undefined" &&
      nativeBridge &&
      !autoReconnectTried
    ) {
      autoReconnectTried = true;
      await requestNativeReconnect(message);
    }
    throw Error(message);
  }
  return response;
}
async function authenticate(token) {
  const response = await request(
    token ? "/auth" : "/api/session",
    token
      ? {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ token }),
        }
      : {},
  );
  if (!response.ok) throw Error(await response.text());
  csrf = (await response.json()).csrf;
}
async function postWithCsrf(path, headers, body, timeoutMs, recovered = false) {
  const response = await request(path, {
    method: "POST",
    headers: { ...headers, "X-CSRF-Token": csrf },
    body,
  }, timeoutMs);
  if (response.status === 403 && !recovered) {
    await response.body?.cancel().catch(() => {});
    await authenticate();
    return postWithCsrf(path, headers, body, timeoutMs, true);
  }
  if (!response.ok) throw Error(await response.text());
  return response.json();
}
function uploadBoardImage(file) {
  const name = btoa(String.fromCharCode(...new TextEncoder().encode(file.name)));
  return postWithCsrf("/api/board-uploads", { "X-File-Name": name }, file);
}
async function call(op, args = {}) {
  const timeoutMs =
    op === "setup_agents"
      ? 200000
      : op === "grok"
        ? 120000
        : ["join", "create_team", "link", "invite", "leave"].includes(op)
          ? 45000
          : 20000;
  const reply = await postWithCsrf(
    "/api",
    { "Content-Type": "application/json" },
    JSON.stringify({ id: sequence++, op, ...args }),
    timeoutMs,
  );
  if (!reply.ok) throw Error(reply.error || t("操作没有完成", "Action did not complete"));
  return reply.result;
}

function projectName(project) {
  return (
    project.name ||
    project.path.split(/[\\/]/).filter(Boolean).slice(-1)[0] ||
    project.path
  );
}
function editable(project) {
  return {
    name: projectName(project),
    description: project.description || "",
    folders: project.folders?.length ? [...project.folders] : [project.path],
    agent: Object.prototype.hasOwnProperty.call(
      agents,
      project.new_session_agent,
    )
      ? project.new_session_agent
      : "auto",
    executionMode:
      project.execution_mode === "auto" || project.execution_mode === "review"
        ? project.execution_mode
        : "inherit",
  };
}
function makeDraft(project) {
  return {
    ...editable(project),
    base: clone(project),
    error: "",
    conflict: false,
    allowHome: false,
  };
}
function draftFor(path = selectedPath) {
  return drafts.get(path);
}
function sameField(left, right) {
  return Array.isArray(left)
    ? left.length === right.length &&
        left.every((value, index) => value === right[index])
    : left === right;
}
function isDirty(draft) {
  if (!draft) return false;
  const base = editable(draft.base);
  return editableFields.some((field) => !sameField(draft[field], base[field]));
}
function readForm() {
  const form = $("#project-form"),
    draft = draftFor();
  if (!form || !draft) return;
  draft.description = form.elements.description.value;
  draft.agent = form.elements.agent.value;
  if (form.elements.execution_mode) {
    draft.executionMode = form.elements.execution_mode.value;
  }
  draft.allowHome = form.elements.allow_home.checked;
}
function foldersFrom(values) {
  const folders = [
    ...new Set(values.map((value) => value.trim()).filter(Boolean)),
  ];
  if (
    folders.some(
      (folder) =>
        !folder.startsWith("/") &&
        !/^~([\\/]|$)/.test(folder) &&
        !/^[A-Za-z]:[\\/]/.test(folder) &&
        !folder.startsWith("\\\\"),
    )
  )
    throw Error(t("请填写文件夹的绝对路径", "Enter an absolute folder path"));
  if (!folders.length) throw Error(t("请至少关联一个文件夹", "Link at least one folder"));
  return folders;
}
function checkDescription(description) {
  if (new TextEncoder().encode(description).length > 16384)
    throw Error(
      t(
        "项目说明不能超过 16 KiB，请缩短后再保存。",
        "Project description must be at most 16 KiB. Shorten it before saving.",
      ),
    );
}
function setDisclosure(button, panel, open) {
  button.setAttribute("aria-expanded", String(open));
  panel.hidden = !open;
}
function updateSearchAvailability() {
  projectFind.hidden =
    projectFilter.hidden &&
    projectGroups.scrollHeight <= projectGroups.clientHeight + 1 &&
    projectList.scrollHeight <= projectList.clientHeight + 1 &&
    projectList.scrollWidth <= projectList.clientWidth + 1;
}
function clearSearch() {
  projectQuery.value = "";
  setDisclosure(projectFind, projectFilter, false);
}
function showFilter() {
  if (projectFilter.hidden) {
    setDisclosure(projectFind, projectFilter, true);
    projectQuery.focus();
  } else {
    clearSearch();
    renderShell();
  }
}
function focusProjectRow(row) {
  if (!row) return;
  projectItems.querySelector('[tabindex="0"]')?.setAttribute("tabindex", "-1");
  row.tabIndex = 0;
  row.focus({ preventScroll: true });
  row.scrollIntoView({ block: "nearest", inline: "nearest" });
}
function renderShell() {
  const query = projectQuery.value.trim().toLowerCase();
  const visible = projects.filter((project) =>
    projectName(project).toLowerCase().includes(query),
  );
  const existing = new Map(
    [...projectItems.querySelectorAll(".project-row")].map((row) => [
      row.dataset.project,
      row,
    ]),
  );
  const focusPath = document.activeElement?.dataset.project;
  const focusable =
    visible.find((p) => p.path === focusPath) ||
    visible.find((p) => p.path === selectedPath) ||
    visible[0];
  projectItems
    .querySelectorAll(".loading-line,.sidebar-empty")
    .forEach((node) => node.remove());
  visible.forEach((project, index) => {
    let row = existing.get(project.path);
    if (!row) {
      row = document.createElement("button");
      row.type = "button";
      row.innerHTML = "<span></span>";
      row.dataset.project = project.path;
    }
    existing.delete(project.path);
    const active = !projectPane.hidden && project.path === selectedPath;
    const name = projectName(project);
    row.className = `project-row${active ? " active" : ""}`;
    row.title = name;
    row.querySelector("span").textContent = name;
    row.tabIndex = project === focusable ? 0 : -1;
    if (active) row.setAttribute("aria-current", "page");
    else row.removeAttribute("aria-current");
    if (projectItems.children[index] !== row)
      projectItems.insertBefore(row, projectItems.children[index] || null);
  });
  for (const row of existing.values()) row.remove();
  if (loaded && !visible.length)
    projectItems.innerHTML = `<div class="sidebar-empty" role="status">${query ? t("没有匹配的项目", "No matching projects") : t("暂无项目", "No projects yet")}</div>`;
  const pageTitle = $("#page-title");
  if (pageTitle) pageTitle.textContent = draftFor()?.name || t("项目", "Project");
  $("[data-action=register]").disabled = busy || !loaded;
  updateSearchAvailability();
}
projectQuery.addEventListener("input", () => {
  projectList.scrollTop = 0;
  projectList.scrollLeft = 0;
  renderShell();
});
if (typeof ResizeObserver === "function")
  new ResizeObserver(updateSearchAvailability).observe(projectGroups);

// The folders a list shows: the open project's draft on its page (at least one kept), or the dialog's new project's.
function folderOwner(node) {
  if (node?.closest("#modal-form"))
    return {
      folders: registerFolders,
      min: 0,
      list: $("#modal-form .folder-list"),
      changed: nameFromFolder,
    };
  const draft = draftFor();
  if (!draft) return null;
  return {
    folders: draft.folders,
    min: 1,
    list: $("#project-form .folder-list"),
    changed() {
      renderShell();
      renderStatus();
    },
  };
}
function iconButton(label, shape, attributes, classes = "") {
  return `<button class="icon-button icon-command ${classes}" type="button" aria-label="${esc(label)}" ${attributes}>${icon(shape)}</button>`;
}
function folderRow(folder, index, owner) {
  const locked = owner.folders.length <= owner.min;
  return `<div class="folder-row${index ? "" : " first"}" data-folder="${esc(folder)}">
    <div class="folder-details"><span class="mono folder-path">${esc(folder)}</span><span class="folder-badge"${index ? " hidden" : ""}>${t("新会话默认目录", "Default folder")}</span></div>
    <div class="folder-actions">${iconButton(t(`${folder} 的操作`, `Actions for ${folder}`), "more", 'data-action="toggle-menu" aria-expanded="false"')}
      <div class="action-menu" hidden>
        <button class="menu-item" type="button" data-copy-folder="${esc(folder)}">${t("复制路径", "Copy path")}</button>
        <button class="menu-item danger" type="button" data-remove-folder="${esc(folder)}" ${locked ? `disabled title="${t("至少保留一个文件夹", "Keep at least one folder")}"` : ""}>${t("移除关联", "Unlink")}</button>
      </div>
    </div>
  </div>`;
}
function folderField(owner, open = false) {
  const adderId = owner.min
    ? "project-folder-adder"
    : "registration-folder-adder";
  return `<div class="field folder-field">
    <div class="field-heading"><span>${t("关联文件夹", "Linked Folders")}</span>
      ${iconButton(
        open ? t("收起添加文件夹", "Hide folder picker") : t("添加文件夹", "Add folder"),
        open ? "minus" : "plus",
        `data-action="add-folder" aria-expanded="${open}" aria-controls="${adderId}"`,
        "add-folder",
      )}
    </div>
    <div class="folder-list${owner.folders.length ? "" : " empty"}">${owner.folders.map((folder, index) => folderRow(folder, index, owner)).join("")}</div>
    <div class="folder-adder" id="${adderId}"${open ? "" : " hidden"}>
      <div class="adder-path">
        ${nativeBridge ? iconButton(t("选择文件夹…", "Choose folder…"), "browse", 'data-action="pick-folders"', "secondary outlined pick-folders") : ""}
        <input name="folder_path" placeholder="${t("输入绝对路径", "Enter absolute path")}" autocomplete="off" spellcheck="false" aria-label="${t("文件夹路径", "Folder path")}">
        ${iconButton(t("添加输入的路径", "Add entered path"), "return", 'data-action="add-path"', "secondary outlined")}
      </div>
      <div class="adder-found" hidden></div><div class="adder-error" role="alert"></div>
    </div>
  </div>`;
}
function updateFolders(owner) {
  const list = owner?.list;
  if (!list) return;
  const folders = owner.folders,
    locked = folders.length <= owner.min;
  const listRect = list.getBoundingClientRect(),
    rows = [...list.querySelectorAll(".folder-row:not(.leaving)")];
  const rects = new Map(
    rows.map((row) => [row.dataset.folder, row.getBoundingClientRect()]),
  );
  stopMotion(list);
  for (const row of rows) {
    stopMotion(row);
    if (folders.includes(row.dataset.folder)) continue;
    const rect = rects.get(row.dataset.folder);
    row.classList.add("leaving");
    row.setAttribute("aria-hidden", "true");
    row
      .querySelectorAll("button")
      .forEach((button) => (button.disabled = true));
    Object.assign(row.style, {
      top: `${rect.top - listRect.top - 1}px`,
      left: "0",
      width: "100%",
      height: `${rect.height}px`,
    });
    finished(
      motion(
        row,
        [
          { opacity: 1, transform: "translateX(0)" },
          { opacity: 0, transform: "translateX(8px)" },
        ],
        { duration: 160 },
      ),
    ).then(() => row.remove());
  }
  folders.forEach((folder, index) => {
    let row = rows.find((node) => node.dataset.folder === folder);
    if (!row) {
      list.insertAdjacentHTML("beforeend", folderRow(folder, index, owner));
      row = list.lastElementChild;
    } else {
      row.classList.toggle("first", index === 0);
      row.querySelector(".folder-badge").hidden = index > 0;
      const remove = row.querySelector("[data-remove-folder]");
      remove.disabled = locked;
      remove.title = locked ? t("至少保留一个文件夹", "Keep at least one folder") : t("移除关联", "Unlink");
      list.append(row);
    }
  });
  list.classList.toggle("empty", !folders.length);
  for (const folder of folders) {
    const row = [...list.querySelectorAll(".folder-row:not(.leaving)")].find(
      (node) => node.dataset.folder === folder,
    );
    const previous = rects.get(folder),
      dy = previous ? previous.top - row.getBoundingClientRect().top : 0;
    if (!previous)
      motion(
        row,
        [
          {
            backgroundColor: "#edf0f4",
            opacity: 0.6,
            transform: "translateY(3px)",
          },
          {
            backgroundColor: "transparent",
            opacity: 1,
            transform: "translateY(0)",
          },
        ],
        { duration: 280 },
      );
    else if (Math.abs(dy) > 0.5)
      motion(row, [
        { transform: `translateY(${dy}px)` },
        { transform: "translateY(0)" },
      ]);
  }
  const height = list.getBoundingClientRect().height;
  if (Math.abs(listRect.height - height) > 0.5)
    motion(list, [
      { height: `${listRect.height}px` },
      { height: `${height}px` },
    ]);
  const adder = list.parentElement.querySelector(".folder-adder");
  if (adder && !adder.hidden) showFound(adder);
  owner.changed();
}
// What this Mac's agents worked in, offered while adding: those a list doesn't have yet.
function showFound(adder) {
  const owner = folderOwner(adder),
    target = adder.querySelector(".adder-found");
  if (!owner || !target) return;
  const found = candidates
    .filter((candidate) => !owner.folders.includes(candidate.path))
    .slice(0, 8);
  target.hidden = !found.length;
  target.innerHTML = found
    .map((candidate) => {
      const folder = candidate.path;
      const name = folder.split(/[\\/]/).filter(Boolean).pop() || folder;
      const agentNames = (candidate.agents || []).join(" · ");
      return `<button type="button" class="found-folder secondary" data-add-folder="${esc(folder)}" aria-label="${esc(t(`关联文件夹 ${folder}`, `Link folder ${folder}`))}" title="${esc(folder)}"><span>${esc(name)}</span>${agentNames ? `<span class="found-agents">· ${esc(agentNames)}</span>` : ""}</button>`;
    })
    .join("");
}
async function loadCandidates() {
  if (candidatesLoaded) return;
  const data = await call("projects", { refresh_candidates: true });
  candidates = data.candidates || [];
  imports = data.imports || [];
  candidatesLoaded = true;
}
function addFolder(button) {
  const field = button.closest(".field"),
    adder = field?.querySelector(".folder-adder");
  if (!adder) return;
  const open = adder.hidden;
  button.setAttribute("aria-expanded", String(open));
  button.setAttribute("aria-label", open ? t("收起添加文件夹", "Hide folder picker") : t("添加文件夹", "Add folder"));
  button.innerHTML = icon(open ? "minus" : "plus");
  stopMotion(adder);
  if (open) {
    adder.hidden = false;
    adder.querySelector(".adder-error").textContent = "";
    showFound(adder);
    motion(
      adder,
      [
        { opacity: 0, transform: "translateY(-4px)" },
        { opacity: 1, transform: "translateY(0)" },
      ],
      { duration: 200 },
    );
    adder.querySelector("input").focus();
    loadCandidates()
      .then(() => {
        if (!adder.hidden) showFound(adder);
      })
      .catch(() => {});
  } else
    finished(
      motion(adder, [{ opacity: 1 }, { opacity: 0 }], { duration: 120 }),
    ).then(() => {
      if (button.getAttribute("aria-expanded") === "false") adder.hidden = true;
    });
}
function addFolders(node, paths) {
  const owner = folderOwner(node),
    adder = node.closest(".folder-adder"),
    error = adder?.querySelector(".adder-error");
  if (!owner) return false;
  if (error) error.textContent = "";
  try {
    const folders = foldersFrom(paths);
    const fresh = folders.filter((folder) => !owner.folders.includes(folder));
    if (!fresh.length) throw Error(t("文件夹已关联", "Folder is already linked"));
    if (owner.min) readForm();
    owner.folders.push(...fresh);
    updateFolders(owner);
    return true;
  } catch (e) {
    if (error) error.textContent = e.message;
    return false;
  }
}
function addPath(button) {
  const input = button.closest(".adder-path").querySelector("input");
  if (addFolders(button, [input.value])) input.value = "";
}
async function pickFolders(button) {
  if (!nativeBridge) return;
  try {
    const paths = await nativeBridge.postMessage({ op: "pickFolders" });
    if (Array.isArray(paths) && paths.length && button.isConnected)
      addFolders(button, paths);
  } catch (e) {
    const error = button
      .closest(".folder-adder")
      ?.querySelector(".adder-error");
    if (error) error.textContent = t("无法打开文件夹选择窗口", "Could not open folder picker");
  }
}
// A new project named after its first folder, until its person names it.
function nameFromFolder() {
  const form = $("#modal-form"),
    first = registerFolders[0];
  if (!form?.elements.name || form.elements.name.value || !first) return;
  form.elements.name.value =
    first.split(/[\\/]/).filter(Boolean).slice(-1)[0] || "";
}
function inlineActions(section, field, label, status = "") {
  const tr = (zh, en) => (globalThis.peerlyI18n?.isEn() ? en : zh);
  const actionId = field === "folders" ? field : section;
  return `<div class="action-row" id="${section}-draft"${status ? " hidden" : ""}>
    ${status ? `<span class="draft-hint">${status}</span>` : ""}
    <button class="secondary draft-btn" type="button" id="cancel-${actionId}" data-cancel="${field}" aria-label="${esc(tr(`取消${label}修改`, `Cancel ${label} changes`))}">${tr("取消", "Cancel")}</button>
    <button class="primary draft-btn" type="button" id="save-${actionId}" data-save="${field}" aria-label="${esc(tr(`保存${label}`, `Save ${label}`))}">${tr("保存", "Save")}</button>
  </div>`;
}
function descriptionField(draft) {
  return `<section class="description" aria-label="${t("项目说明", "Project description")}">
    <div class="description-heading">
      <div id="description-summary" data-expanded="false"><p></p><button class="quiet" id="read-description" type="button" data-action="read-description" aria-expanded="false" hidden>${t("展开全文", "Show more")}</button></div>
      <div class="description-controls">
        <span class="status" id="description-status" role="status"></span>
        ${iconButton(t("编辑项目说明", "Edit project description"), "edit", 'id="edit-description" data-action="edit-description" aria-controls="description-editor" aria-expanded="false"')}
      </div>
    </div>
    <div class="description-editor" id="description-editor" hidden>
      <label class="editor-caption" for="description-text">${t("项目说明", "Project Description")}</label>
      <textarea class="markdown-input" id="description-text" name="description" rows="2" spellcheck="false">${esc(draft.description)}</textarea>
      ${inlineActions("description", "description", t("项目说明", "project description"))}
    </div>
  </section>`;
}
function updateDescriptionSummary() {
  if (projectPane.hidden) return;
  const summary = $("#description-summary"),
    button = $("#read-description");
  if (!summary || summary.hidden) return;
  syncClampedToggle(
    summary.querySelector("p"),
    button,
    summary.dataset.expanded === "true",
  );
}
function setDescriptionEditing(open) {
  const summary = $("#description-summary"),
    editor = $("#description-editor"),
    button = $("#edit-description");
  setDisclosure(button, editor, open);
  summary.hidden = button.hidden = open;
  if (open) return;
  summary.querySelector("p").textContent =
    draftFor().description || t("暂无项目说明", "No project description");
  summary.dataset.expanded = "false";
  const read = $("#read-description");
  read.setAttribute("aria-expanded", "false");
  read.textContent = t("展开全文", "Show more");
  updateDescriptionSummary();
}
function editDescription() {
  setDescriptionEditing(true);
  const panel = $("#description-editor"),
    height = panel.getBoundingClientRect().height;
  $("#description-text").focus();
  motion(
    panel,
    [
      { height: "0px", overflow: "hidden" },
      { height: `${height}px`, overflow: "hidden" },
    ],
    { duration: 200 },
  );
  for (const node of panel.children)
    motion(node, [{ opacity: 0 }, { opacity: 1 }], {
      duration: 150,
      delay: 45,
      fill: "backwards",
    });
}
function readDescription(button) {
  const expanded = button.getAttribute("aria-expanded") !== "true";
  $("#description-summary").dataset.expanded = String(expanded);
  button.setAttribute("aria-expanded", String(expanded));
  button.textContent = expanded ? t("收起", "Collapse") : t("展开全文", "Show more");
}
function receptionFields(draft, open) {
  const tr = (zh, en) => (globalThis.peerlyI18n?.isEn() ? en : zh);
  const labelOf = (value) => (value === "auto" ? tr("自动选择", "Auto") : agents[value] || value);
  return `<section class="reception" aria-label="${tr("设置", "Settings")}">
    <button id="toggle-reception" class="reception-trigger" type="button" data-action="toggle-reception" aria-controls="reception-panel" aria-expanded="${open}">
      <span>${tr("设置", "Settings")}</span><span id="agent-summary"></span>${icon("chevron")}
    </button>
    <div id="reception-panel" class="reception-panel"${open ? "" : " hidden"}>
      <div class="settings-row setting-agent">
        <div class="settings-text"><strong id="agent-label">${tr("默认 Agent", "Default Agent")}</strong><small id="agent-hint">${tr("为来信新开会话时使用（不影响其他通道收发）", "Used when opening a new session for incoming messages")}</small></div>
        <fieldset class="agent-choices" aria-labelledby="agent-label" aria-describedby="agent-hint">
          <div class="agent-segments" data-agent="${draft.agent}">
            ${Object.keys(agents)
              .map(
                (value) =>
                  `<label class="agent-option"><input type="radio" name="agent" value="${value}"${draft.agent === value ? " checked" : ""}><span>${labelOf(value)}</span></label>`,
              )
              .join("")}
          </div>
        </fieldset>
      </div>
      <div class="settings-row setting-execution-mode">
        <div class="settings-text"><strong id="exec-mode-label">${tr("执行权限", "Execution Permission")}</strong><small id="exec-mode-hint">${tr("该项目是否单独覆盖全局执行权限；高危操作始终需要本人批准", "Override the global execution mode for this project; high-risk actions always ask")}</small></div>
        <fieldset class="agent-choices" aria-labelledby="exec-mode-label" aria-describedby="exec-mode-hint">
          <div class="agent-segments" data-execution-mode="${draft.executionMode || "inherit"}">
            ${["inherit", "auto", "review"]
              .map((value) => {
                const label =
                  value === "inherit"
                    ? tr("跟随全局", "Follow global")
                    : value === "auto"
                      ? tr("自动执行", "Auto")
                      : tr("执行前确认", "Review");
                const current = draft.executionMode || "inherit";
                return `<label class="agent-option"><input type="radio" name="execution_mode" value="${value}"${current === value ? " checked" : ""}><span>${label}</span></label>`;
              })
              .join("")}
          </div>
        </fieldset>
      </div>
      <div class="agent-inline-hint" id="project-agent-hint" hidden>
        <span id="project-agent-hint-text"></span>
        <button type="button" data-action="open-agents">${tr("查看本机 Agent →", "View Local Agents →")}</button>
      </div>
      ${inlineActions("reception", "agent", tr("设置", "settings"), tr("设置尚未保存", "Unsaved settings"))}
      <span class="status" id="reception-status" role="status"></span>
    </div>
  </section>`;
}
let editingWorkflow = null;
let workflows = [];

function workflowStageSummary(wf) {
  return (wf.stages || [])
    .map((s) => s.name)
    .filter(Boolean)
    .join(" → ");
}

const WF_HOSTS = [
  { id: "inherit", zh: "跟随项目", en: "Project default", short: "默" },
  { id: "agy", zh: "AGY", en: "AGY", short: "AGY" },
  { id: "claude", zh: "Claude Code", en: "Claude Code", short: "CC" },
  { id: "codex", zh: "Codex", en: "Codex", short: "CDX" },
];
const WF_FALLBACK_MODELS = {
  inherit: [],
  agy: [],
  claude: [
    { id: "opus", label: "Claude Opus (最新)" },
    { id: "sonnet", label: "Claude Sonnet (最新)" },
    { id: "haiku", label: "Claude Haiku (最新)" },
  ],
  codex: [
    { id: "gpt-5.4", label: "GPT-5.4" },
    { id: "gpt-5.4-mini", label: "GPT-5.4 Mini" },
  ],
};

function wfModelOptions(agent) {
  const key = String(agent || "inherit").toLowerCase();
  const live = hostAgentsReport?.models?.[key];
  if (Array.isArray(live) && live.length) return live;
  return WF_FALLBACK_MODELS[key] || [];
}

function wfHostInfo(id) {
  return WF_HOSTS.find((h) => h.id === id) || WF_HOSTS[0];
}

function renderWorkflowEditorHtml(editing, tr) {
  const stages = editing.draft.stages || [];
  const sel = Math.min(Math.max(0, Number(editing.selectedStage || 0)), Math.max(0, stages.length - 1));
  editing.selectedStage = sel;
  const s = stages[sel] || { name: "", agent: "inherit", model: "", instructions: "", confirm_before_next: false };
  const modelOpts = wfModelOptions(s.agent || "inherit");
  const curModel = (s.model || "").trim();
  const isCustomModel = Boolean(editing.customModel) || (Boolean(curModel) && !modelOpts.some((m) => m.id === curModel));
  const selectVal = isCustomModel ? "__custom__" : curModel;

  const pipeHtml =
    stages
      .map((st, i) => {
        const active = i === sel;
        const h = wfHostInfo(st.agent);
        const sub = st.model ? st.model : tr(h.zh, h.en);
        const conn =
          i < stages.length - 1
            ? `<div class="wf-conn" aria-hidden="true">
                 <div class="wf-conn-line"><span></span><i>›</i></div>
                 ${st.confirm_before_next ? `<span class="wf-conn-tag">${tr("需确认", "Confirm")}</span>` : ""}
               </div>`
            : "";
        return `
          <button type="button" class="wf-node${active ? " is-active" : ""}" data-action="wf-select-stage" data-wf-stage-idx="${i}">
            <span class="wf-circle">
              <span>${esc(h.short)}</span>
              <span class="wf-circle-idx">${i + 1}</span>
            </span>
            <span class="wf-node-name" data-wf-node-name="${i}">${esc(st.name || tr("未命名", "Untitled"))}</span>
            <span class="wf-node-sub">${esc(sub)}</span>
          </button>
          ${conn}
        `;
      })
      .join("") +
    `<div class="wf-conn wf-conn-add" aria-hidden="true"><div class="wf-conn-line"><span></span></div></div>
     <button type="button" class="wf-node wf-node-add" data-action="wf-add-stage">
       <span class="wf-circle wf-circle-add">+</span>
       <span class="wf-node-name">${tr("添加", "Add")}</span>
     </button>`;

  return `
    <div class="wf-editor" id="wf-editor">
      <div class="wf-editor-head">
        <input type="text" class="wf-name-input" data-wf-field="name" value="${esc(editing.draft.name || "")}" placeholder="${tr("工作流名称，例如：方案 → 开发 → Review", "Workflow name, e.g. Plan → Build → Review")}">
      </div>
      <div class="wf-pipe">${pipeHtml}</div>
      <div class="wf-inspector">
        <div class="wf-inspector-head">
          <div class="wf-inspector-title">
            <span class="wf-inspector-idx">Agent ${sel + 1}</span>
            <input type="text" class="wf-role-input" data-wf-stage="name" data-wf-stage-idx="${sel}" value="${esc(s.name || "")}" placeholder="${tr("Agent 角色名", "Agent role")}">
          </div>
          ${
            stages.length > 1
              ? `<button type="button" class="wf-link-btn wf-danger-link" data-action="wf-remove-stage" data-wf-stage-idx="${sel}">${tr("移除", "Remove")}</button>`
              : ""
          }
        </div>
        <div class="wf-inspector-grid">
          <span class="wf-field-label">${tr("宿主", "Host")}</span>
          <div class="wf-seg">
            ${WF_HOSTS.map(
              (h) =>
                `<button type="button" class="wf-seg-btn${(s.agent || "inherit") === h.id ? " is-active" : ""}" data-action="wf-set-host" data-wf-val="${h.id}">${tr(h.zh, h.en)}</button>`,
            ).join("")}
          </div>

          <span class="wf-field-label">${tr("模型", "Model")}</span>
          <div class="wf-model-row">
            <span class="wf-select-wrap">
              <select class="wf-model-select" data-wf-model-select="${sel}" aria-label="${tr("模型", "Model")}">
                <option value=""${selectVal === "" ? " selected" : ""}>${tr("跟随宿主默认", "Host default")}</option>
                ${modelOpts
                  .map(
                    (m) =>
                      `<option value="${esc(m.id)}"${selectVal === m.id ? " selected" : ""}>${esc(m.label || m.id)}</option>`,
                  )
                  .join("")}
                <option value="__custom__"${selectVal === "__custom__" ? " selected" : ""}>${tr("自定义模型…", "Custom model…")}</option>
              </select>
              ${icon("chevron")}
            </span>
            ${
              isCustomModel
                ? `<input type="text" class="wf-model-input" data-wf-stage="model" data-wf-stage-idx="${sel}" value="${esc(s.model || "")}" placeholder="${tr("输入模型 ID…", "Enter model ID…")}">`
                : ""
            }
          </div>

          <span class="wf-field-label">${tr("交接", "Handoff")}</span>
          <div class="wf-seg">
            <button type="button" class="wf-seg-btn${!s.confirm_before_next ? " is-active" : ""}" data-action="wf-set-confirm" data-wf-val="0">${tr("自动下一步", "Auto next")}</button>
            <button type="button" class="wf-seg-btn${s.confirm_before_next ? " is-active" : ""}" data-action="wf-set-confirm" data-wf-val="1">${tr("等我确认", "Confirm first")}</button>
          </div>

          <span class="wf-field-label wf-field-label-top">${tr("职责", "Role")}</span>
          <textarea class="wf-desc-input" rows="2" data-wf-stage="instructions" data-wf-stage-idx="${sel}" placeholder="${tr("写清楚这个 Agent 负责什么、产出什么…", "Describe what this agent should do and deliver…")}">${esc(s.instructions || "")}</textarea>
        </div>
      </div>
      <div class="wf-editor-actions">
        <span></span>
        <div class="wf-editor-right">
          <button type="button" class="secondary" data-action="wf-cancel">${tr("取消", "Cancel")}</button>
          <button type="button" class="primary" data-action="wf-save">${tr("保存", "Save")}</button>
        </div>
      </div>
    </div>
  `;
}

async function loadWorkflows() {
  const result = await call("workflows");
  return result.workflows;
}

function newWorkflowId() {
  let id;
  do {
    id = globalThis.crypto?.randomUUID?.() || `wf-${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;
  } while (workflows.some(w => w.id === id));
  return id;
}

function renderWorkflows() {
  if (workflowsPane.hidden) return;
  const itemsHtml = workflows.length
    ? workflows
        .map(
          (wf) => `
          <div class="wf-item">
            <div class="wf-item-copy">
              <div class="wf-item-name">${esc(wf.name)}</div>
              <div class="wf-item-chain">${esc(workflowStageSummary(wf))}</div>
            </div>
            <div class="wf-item-actions">
              <button type="button" class="wf-link-btn" data-action="wf-edit" data-wf-id="${esc(wf.id)}">${t("编辑", "Edit")}</button>
              <button type="button" class="wf-link-btn" data-action="wf-delete" data-wf-id="${esc(wf.id)}">${t("删除", "Delete")}</button>
            </div>
          </div>
        `,
        )
        .join("")
    : `<div class="wf-empty">${t("配置多阶段工作流后，可在「看板 → 新建任务」中一键按阶段切换不同宿主与模型运行。", "Configure stages with different agents/models, then launch directly from Boards → New task.")}</div>`;

  const editorHtml = editingWorkflow
    ? globalThis.PeerlyWorkflowCanvas
      ? `<div id="wf-canvas-host" class="wf-canvas-host"></div>`
      : renderWorkflowEditorHtml(editingWorkflow, t)
    : "";

  workflowsPane.innerHTML = `<header class="board-list-header">
    <h1>${t("工作流", "Workflows")}</h1>
    ${editingWorkflow ? "" : `<button type="button" class="secondary" data-action="wf-new">${t("新建工作流", "New workflow")}</button>`}
  </header>${editingWorkflow ? editorHtml : `<div class="wf-list">${itemsHtml}</div>`}`;
  mountWorkflowCanvas();
}

async function openWorkflows() {
  if (!workflowsPane.hidden && editingWorkflow) return;
  readForm();
  showPane(workflowsPane);
  workflowsPane.innerHTML = `<p role="status">${t("正在读取…", "Loading…")}</p>`;
  const pending = workflowsPane.firstElementChild;
  try {
    const list = await loadWorkflows();
    if (workflowsPane.hidden || workflowsPane.firstElementChild !== pending) return;
    workflows = list;
    renderWorkflows();
    void refreshHostAgents();
  } catch (error) {
    if (workflowsPane.hidden || workflowsPane.firstElementChild !== pending) return;
    workflowsPane.innerHTML = `<p class="empty-error" role="alert">${esc(error.message || String(error))}</p>
      <button type="button" class="secondary" data-action="open-workflows">${t("重试", "Retry")}</button>`;
  }
}

async function persistWorkflow(op, args) {
  if (busy) return;
  const editor = editingWorkflow;
  setBusy(true);
  try {
    const result = await call(op, args);
    workflows = result.workflows;
    if (editor === editingWorkflow) {
      editingWorkflow = null;
      renderWorkflows();
    }
    toast(
      op === "workflow_delete"
        ? t("工作流已删除", "Workflow deleted")
        : t("工作流已保存", "Workflow saved"),
    );
  } finally {
    setBusy(false);
  }
}

function toggleReception(button) {
  const panel = $("#reception-panel"),
    open = panel.hidden;
  setDisclosure(button, panel, open);
  if (open)
    motion(
      panel,
      [
        { opacity: 0.65, transform: "translateY(-3px)" },
        { opacity: 1, transform: "translateY(0)" },
      ],
      { duration: 180 },
    );
}
const sectionStatus = {
  description: "#description-status",
  folders: "#folder-status",
  agent: "#reception-status",
  executionMode: "#reception-status",
};
function renderStatus() {
  const draft = draftFor(),
    form = $("#project-form");
  if (!draft || !form) return;
  const base = editable(draft.base);
  const status = $("#form-message");
  const message =
    draft.error ||
    (draft.conflict
      ? t("项目已在别处更新，当前草稿已保留。", "This project changed elsewhere. Your draft is preserved.")
      : busy
        ? t("正在保存…", "Saving…")
        : "");
  status.classList.toggle("error", Boolean(draft.error || draft.conflict));
  // Keep the reload button focused even if the window's focus triggers an asynchronous refresh.
  if (
    status.dataset.message !== message ||
    status.dataset.conflict !== String(draft.conflict)
  ) {
    status.dataset.message = message;
    status.dataset.conflict = String(draft.conflict);
    status.textContent = message;
    if (draft.conflict) {
      const reload = document.createElement("button");
      reload.type = "button";
      reload.dataset.action = "reload-project";
      reload.textContent = t("重新载入", "Reload");
      status.append(reload);
    }
  }
  $("#home-confirm").hidden = !draft.needsHome;
  form.elements.allow_home.checked = draft.allowHome;
  $("#folder-draft").hidden = sameField(draft.folders, base.folders);
  const agentChanged = draft.agent !== base.agent || draft.executionMode !== base.executionMode;
  $("#reception-draft").hidden = !agentChanged;
  $("#agent-summary").textContent =
    agentLabel(draft.agent) + (agentChanged ? t(" · 未保存", " · Unsaved") : "");
  $(".agent-segments").dataset.agent = draft.agent;
  const execSegments = $("[data-execution-mode]");
  if (execSegments) execSegments.dataset.executionMode = draft.executionMode;
  renderProjectAgentHint(draft.agent);
  for (const button of form.querySelectorAll("[data-save],[data-cancel]"))
    button.disabled =
      busy || (button.hasAttribute("data-save") && draft.conflict);
  for (const button of document.querySelectorAll(
    "[data-action=rename],[data-action=unregister]",
  ))
    button.disabled =
      busy || (button.dataset.action === "rename" && draft.conflict);
}
function unjoinedBannerHtml() {
  const show = Boolean(room && room.view().loaded && !room.hasTeam());
  return `<div class="room-unjoined-banner" id="room-unjoined-banner"${show ? "" : " hidden"}><span>${t("尚未加入房间，当前项目暂时不会对队友可见。", "Not in a room yet—this project is not visible to teammates.")}</span><button type="button" class="room-link-btn" data-action="open-room">${t("去加入或创建 →", "Join or create →")}</button></div>`;
}
function syncUnjoinedBanner() {
  const banner = $("#room-unjoined-banner");
  if (!banner) return;
  banner.hidden = !(room && room.view().loaded && !room.hasTeam());
}
function render(enter = false) {
  const draft = draftFor(),
    content = $("#content");
  if (!draft) {
    content.innerHTML =
      unjoinedBannerHtml() +
      `<div class="full-empty"><div><p>${t("添加第一个项目", "Add your first project")}</p><button type="button" class="secondary" data-action="register">${t("注册项目", "Register Project")}</button></div></div>`;
    renderShell();
    return;
  }
  const base = editable(draft.base);
  content.innerHTML = `${unjoinedBannerHtml()}<article class="project-detail" aria-labelledby="page-title">
    <header class="project-header">
      <h1 id="page-title">${esc(draft.name)}</h1>
      <div class="project-actions">
        ${iconButton(t("项目操作", "Project actions"), "more", 'id="project-actions-trigger" data-action="toggle-menu" aria-controls="project-actions" aria-expanded="false"')}
        <div class="action-menu" id="project-actions" hidden>
          <button class="menu-item" type="button" data-action="rename">${t("重命名…", "Rename…")}</button>
          <button class="menu-item danger" type="button" data-action="unregister">${t("取消注册…", "Unregister…")}</button>
        </div>
      </div>
    </header>
    <form id="project-form">
      ${descriptionField(draft)}
      <section class="folders-section" aria-label="${t("关联文件夹", "Linked folders")}">
        ${folderField(folderOwner())}
        <span class="status" id="folder-status" role="status"></span>
        ${inlineActions("folder", "folders", t("关联文件夹", "linked folders"), t("文件夹变更尚未保存", "Unsaved folder changes"))}
      </section>
      ${receptionFields(draft, draft.agent !== base.agent)}
      <div class="form-message" id="form-message" role="status"></div>
      <label class="home-confirm" id="home-confirm" hidden><input type="checkbox" name="allow_home">${t("确认关联包含家目录的文件夹", "Confirm linking a folder that includes your home directory")}</label>
    </form>
  </article>`;
  setDescriptionEditing(draft.description !== base.description);
  renderShell();
  renderStatus();
  if (enter && !content.hidden) $(".main").scrollTop = 0;
}
let mountedWorkflowCanvasHost = null;
function mountWorkflowCanvas() {
  const api = globalThis.PeerlyWorkflowCanvas;
  if (!api) return;
  const host = $("#wf-canvas-host");
  if (!host || !editingWorkflow) {
    if (mountedWorkflowCanvasHost) {
      api.unmount(mountedWorkflowCanvasHost);
      mountedWorkflowCanvasHost = null;
    }
    return;
  }
  if (mountedWorkflowCanvasHost && mountedWorkflowCanvasHost !== host) {
    api.unmount(mountedWorkflowCanvasHost);
  }
  mountedWorkflowCanvasHost = host;
  api.mount(host, {
    workflow: editingWorkflow.draft,
    allWorkflows: workflows,
    hostModels: hostAgentsReport?.models || {},
    localSkills: hostAgentsReport?.skills || [],
    lang: globalThis.peerlyI18n?.isEn() ? "en" : "zh",
    onCancel: () => {
      editingWorkflow = null;
      renderWorkflows();
    },
    onSave: (workflow) => persistWorkflow("workflow_save", { workflow }),
  });
}

function leaveWorkflows() {
  if (workflowsPane.hidden) return;
  workflowsPane.hidden = true;
  workflowsNav.removeAttribute("aria-current");
  workflowsPane.replaceChildren();
  editingWorkflow = null;
  mountWorkflowCanvas();
}

function setAutomationsPane(pane) {
  const section = $("#automations-content");
  if (!section) return;
  section.hidden = section !== pane;
  if (section.hidden) {
    $("#automations-nav").removeAttribute("aria-current");
    section.replaceChildren();
  } else {
    $("#automations-nav").setAttribute("aria-current", "page");
  }
}

function hideLocalPanes() {
  setAutomationsPane(null);
  leaveWorkflows();
  projectPane.hidden = true;
  settingsPane.hidden = true;
  settingsNav?.removeAttribute("aria-current");
}
function syncSettingsTabUI() {
  settingsGeneral.hidden = activeSettingsTab !== "general";
  agentsOverview.hidden = activeSettingsTab !== "agents";
  notificationOverview.hidden =
    activeSettingsTab !== "notifications" || notificationViewMode !== "overview";
  notificationDetail.hidden =
    activeSettingsTab !== "notifications" || notificationViewMode !== "detail";
  for (const tab of ["general", "agents", "notifications"]) {
    const button = $(`#settings-tab-${tab}`);
    if (button) button.setAttribute("aria-selected", String(activeSettingsTab === tab));
  }
}
function selectSettingsTab(tab, { focus = false, detail = false } = {}) {
  if (!["general", "agents", "notifications"].includes(tab)) tab = "general";
  activeSettingsTab = tab;
  notificationViewMode = tab === "notifications" && detail ? "detail" : "overview";
  syncSettingsTabUI();
  if (tab === "agents") {
    void refreshHostAgents();
  } else if (tab === "notifications") {
    refreshNotifications();
  }
  if (focus) {
    if (tab === "notifications" && detail) {
      $("#notifications-detail-title")?.focus({ preventScroll: true });
    } else {
      $(`#settings-tab-${tab}`)?.focus({ preventScroll: true });
    }
  }
}
function showPane(pane) {
  if (grokProjects?.active()) grokProjects.leave();
  if (room?.active()) room.leave();
  if (typeof boards !== "undefined" && boards?.active()) boards.leave();
  setAutomationsPane(pane);
  if (pane === workflowsPane) {
    workflowsPane.hidden = false;
    workflowsNav.setAttribute("aria-current", "page");
  } else {
    leaveWorkflows();
  }
  projectPane.hidden = pane !== projectPane;
  settingsPane.hidden = pane !== settingsPane;
  if (pane === settingsPane) {
    settingsNav?.setAttribute("aria-current", "page");
    syncSettingsTabUI();
  } else {
    settingsNav?.removeAttribute("aria-current");
  }
  renderShell();
  $(".main").scrollTop = 0;
}
function openSettings(tab = activeSettingsTab, options = {}) {
  readForm();
  activeSettingsTab = ["general", "agents", "notifications"].includes(tab)
    ? tab
    : "general";
  notificationViewMode =
    activeSettingsTab === "notifications" && options.detail ? "detail" : "overview";
  showPane(settingsPane);
  if (options.focusTitle) {
    $("#settings-title")?.focus({ preventScroll: true });
  }
  if (activeSettingsTab === "agents") {
    void refreshHostAgents();
  } else if (activeSettingsTab === "notifications") {
    refreshNotifications();
  }
}
function openProject(path) {
  const fromSearch = !projectFilter.hidden;
  if (selectedPath === path && !fromSearch && !projectPane.hidden) return;
  readForm();
  clearSearch();
  showPane(projectPane);
  if (selectedPath !== path) {
    selectedPath = path;
    render(true);
  } else {
    renderShell();
    updateDescriptionSummary();
  }
  focusProjectRow(projectItems.querySelector(".active"));
}

function toast(message, error = false) {
  if (error && initialLoadState?.kind === "reconnecting") return;
  const node = $("#toast"),
    version = ++toastVersion,
    style = node.hidden ? null : getComputedStyle(node);
  clearTimeout(toastTimer);
  const opacity = style?.opacity || "0",
    transform = style?.transform || "translate(-50%,8px)";
  node.innerHTML = icon(error ? "close" : "check") + esc(message);
  node.classList.toggle("error", error);
  node.hidden = false;
  motion(node, [
    { opacity, transform },
    { opacity: 1, transform: "translate(-50%,0)" },
  ]);
  toastTimer = setTimeout(
    async () => {
      await finished(
        motion(
          node,
          [
            { opacity: 1, transform: "translate(-50%,0)" },
            { opacity: 0, transform: "translate(-50%,6px)" },
          ],
          { duration: 160 },
        ),
      );
      if (version === toastVersion) node.hidden = true;
    },
    error ? 6000 : 2600,
  );
}
function modal(title, body, footer) {
  const node = $("#modal"),
    shade = $("#modal-shade");
  modalVersion++;
  stopMotion(node);
  stopMotion(shade);
  if (!dialogOpen()) modalOpener = document.activeElement;
  node.classList.remove("closing");
  node.innerHTML = `<form id="modal-form"><div class="modal-head"><h2 id="modal-title">${esc(title)}</h2><button type="button" data-action="close-modal" aria-label="${t("关闭弹窗", "Close dialog")}">${icon("close")}</button></div><div class="modal-body">${body}<div class="modal-error" id="modal-error" role="alert"></div></div><div class="modal-footer"><button class="secondary" type="button" data-action="close-modal">${t("取消", "Cancel")}</button>${footer}</div></form>`;
  shade.hidden = false;
  if (!dialogOpen()) {
    if (nativeDialog) node.showModal();
    else {
      const app = $(".app");
      backgroundAria = app.getAttribute("aria-hidden");
      app.classList.add("dialog-inert");
      modalLayer.hidden = false;
      node.setAttribute("open", "");
    }
  }
  if (!nativeDialog) {
    focusModal();
    $(".app").setAttribute("aria-hidden", "true");
  }
  motion(
    node,
    [
      { opacity: 0, transform: "translateY(6px) scale(.97)" },
      { opacity: 1, transform: "translateY(0) scale(1)" },
    ],
    { duration: 280 },
  );
  motion(shade, [{ opacity: 0 }, { opacity: 1 }], { duration: 200 });
}
async function closeModal() {
  const node = $("#modal"),
    shade = $("#modal-shade");
  if (!dialogOpen() || modalBusy || node.classList.contains("closing")) return;
  const version = ++modalVersion,
    opener = modalOpener,
    style = getComputedStyle(node);
  const opacity = style.opacity,
    transform = style.transform,
    shadeOpacity = getComputedStyle(shade).opacity;
  confirmAction = null;
  node.classList.add("closing");
  await Promise.all([
    finished(
      motion(
        node,
        [
          { opacity, transform },
          { opacity: 0, transform: "translateY(4px) scale(.98)" },
        ],
        { duration: 150, easing: "cubic-bezier(.4,0,1,1)" },
      ),
    ),
    finished(
      motion(shade, [{ opacity: shadeOpacity }, { opacity: 0 }], {
        duration: 160,
      }),
    ),
  ]);
  if (version !== modalVersion) return;
  if (nativeDialog) node.close();
  else {
    node.removeAttribute("open");
    modalLayer.hidden = true;
    const app = $(".app");
    app.classList.remove("dialog-inert");
    if (backgroundAria === null) app.removeAttribute("aria-hidden");
    else app.setAttribute("aria-hidden", backgroundAria);
  }
  node.classList.remove("closing");
  shade.hidden = true;
  (opener?.isConnected
    ? opener
    : $("#project-list .active") || $("[data-action=register]")
  )?.focus({ preventScroll: true });
}
function modalFocusables() {
  return [
    ...modalNode.querySelectorAll(
      'button,input,textarea,select,a[href],[tabindex]:not([tabindex="-1"])',
    ),
  ].filter((node) => !node.disabled && node.getClientRects().length);
}
function focusModal() {
  const inputs = modalNode.querySelector(
    "input:not(:disabled),textarea:not(:disabled),select:not(:disabled)",
  );
  (inputs || modalFocusables()[0] || modalNode).focus({ preventScroll: true });
}
function modalError(error) {
  $("#modal-error").textContent = error.message || String(error);
}
function setBusy(value) {
  busy = value;
  if (value) ++refreshVersion;
  $("[data-action=register]").disabled = value || !loaded;
  renderStatus();
}
function savedProject(result) {
  const project = { ...result.project };
  for (const key of [
    "new_session",
    "new_session_agent",
    "auto_answer",
    "revision",
  ])
    if (result[key] != null) project[key] = result[key];
  return project;
}
function saveArgs(draft, values, changes) {
  const base = draft.base;
  const args = {
    path: base.path,
    senders: base.senders ?? null,
    wake: base.wake !== false,
    pick: base.pick !== false,
    revision: base.revision || null,
  };
  if (changes.includes("name")) args.name = values.name.trim() || null;
  if (changes.includes("description")) {
    checkDescription(values.description);
    args.description = values.description;
  }
  if (changes.includes("folders")) {
    args.folders = foldersFrom(values.folders);
    args.allow_home = draft.allowHome;
  }
  if (changes.includes("agent")) args.new_session_agent = values.agent;
  if (changes.includes("executionMode")) args.execution_mode = values.executionMode;
  return args;
}
function showSaveProblem() {
  renderStatus();
  if (!dialogOpen()) {
    const home = $("#home-confirm");
    (home.hidden ? $("#form-message") : home).scrollIntoView({
      block: "nearest",
    });
  }
}
function flashSaved(field) {
  const status = sectionStatus[field] && $(sectionStatus[field]);
  if (!status) return;
  const note = document.createTextNode(globalThis.peerlyI18n?.isEn() ? "Saved" : "已保存");
  status.replaceChildren(note);
  setTimeout(() => note.remove(), 2200);
}
function discardChange(field) {
  const draft = draftFor(),
    form = $("#project-form");
  if (!draft || !form || busy) return;
  readForm();
  draft[field] = editable(draft.base)[field];
  if (!draft.conflict) draft.error = "";
  $(sectionStatus[field]).textContent = "";
  if (field === "description") {
    form.elements.description.value = draft.description;
    setDescriptionEditing(false);
    $("#edit-description").focus({ preventScroll: true });
  } else if (field === "folders") {
    draft.needsHome = draft.allowHome = false;
    updateFolders(folderOwner());
    form
      .querySelector("[data-action=add-folder]")
      .focus({ preventScroll: true });
  } else if (field === "agent") {
    draft.executionMode = editable(draft.base).executionMode;
    form.elements.agent.value = draft.agent;
    if (form.elements.execution_mode) form.elements.execution_mode.value = draft.executionMode;
    form.querySelector('[name="agent"]:checked').focus({ preventScroll: true });
  }
  renderStatus();
}
async function saveProject(
  fields = editableFields,
  overrides = {},
  path = selectedPath,
) {
  if (busy) return false;
  readForm();
  const draft = draftFor(path);
  if (!draft || draft.conflict) return false;
  const base = editable(draft.base);
  const before = Object.fromEntries(
    editableFields.map((field) => [field, clone(draft[field])]),
  );
  const values = { ...base };
  for (const field of fields) values[field] = overrides[field] ?? before[field];
  const changes = fields.filter(
    (field) => !sameField(values[field], base[field]),
  );
  if (!changes.length) {
    if (
      selectedPath === path &&
      fields.includes("description") &&
      !$("#description-editor").hidden
    ) {
      setDescriptionEditing(false);
      $("#edit-description").focus({ preventScroll: true });
    }
    return true;
  }

  const savingFolders = changes.includes("folders");
  const focused = document.activeElement;
  const sourceField = fields.length === 1 ? fields[0] : focused?.dataset.save;
  const focusDescription =
    sourceField === "description" ||
    $("#description-editor")?.contains(focused);
  let args;
  try {
    args = saveArgs(draft, values, changes);
  } catch (error) {
    draft.error = error.message;
    if (selectedPath === path) showSaveProblem();
    return false;
  }
  draft.error = "";
  setBusy(true);
  try {
    const result = await call("project_save", args);
    const project = savedProject(result);
    const index = projects.findIndex((p) => p.path === path);
    if (index >= 0) projects[index] = project;
    else projects.push(project);

    // Each action submits one snapshot. Rebase the other drafts and anything
    // typed during the save without treating either as already saved.
    readForm();
    const current = draftFor(path);
    const after = editable(project);
    const previousFolders = current.folders;
    for (const field of editableFields) {
      const previous = changes.includes(field) ? before[field] : base[field];
      if (sameField(current[field], previous)) current[field] = after[field];
    }
    current.base = clone(project);
    current.error = "";
    current.conflict = false;
    if (savingFolders && sameField(current.folders, after.folders))
      current.needsHome = current.allowHome = false;

    renderShell();
    if (selectedPath === path) {
      const form = $("#project-form");
      const restoreFocus =
        document.activeElement === focused ||
        document.activeElement === document.body;
      if (form.elements.description.value !== current.description)
        form.elements.description.value = current.description;
      form.elements.agent.value = current.agent;
      if (form.elements.execution_mode)
        form.elements.execution_mode.value = current.executionMode;
      if (!sameField(previousFolders, current.folders))
        updateFolders(folderOwner());
      if (
        changes.includes("description") &&
        current.description === after.description
      ) {
        setDescriptionEditing(false);
        if (restoreFocus && focusDescription)
          $("#edit-description").focus({ preventScroll: true });
      } else if ($("#description-editor").hidden) {
        const summary = $("#description-summary");
        summary.querySelector("p").textContent =
          current.description || (globalThis.peerlyI18n?.isEn() ? "No project description" : "暂无项目说明");
        updateDescriptionSummary();
      }
      renderStatus();
      if (
        restoreFocus &&
        sourceField === "folders" &&
        $("#folder-draft").hidden
      )
        form
          .querySelector("[data-action=add-folder]")
          .focus({ preventScroll: true });
      if (
        restoreFocus &&
        sourceField === "agent" &&
        $("#reception-draft").hidden
      )
        form
          .querySelector('[name="agent"]:checked')
          .focus({ preventScroll: true });
      for (const field of changes) flashSaved(field);
    }
    if (result.note || selectedPath !== path)
      toast(
        result.note
          ? (globalThis.peerlyI18n?.isEn() ? `Saved. ${result.note}` : `已保存。${result.note}`)
          : (globalThis.peerlyI18n?.isEn() ? "Saved" : "已保存"),
      );
    return true;
  } catch (error) {
    const isEn = Boolean(globalThis.peerlyI18n?.isEn());
    draft.error = error.message;
    if (error.message.includes("刚在别处") || error.message.includes("elsewhere")) {
      draft.conflict = true;
      draft.error = isEn
        ? "This project changed elsewhere, so your changes were not saved. Your draft is preserved."
        : "项目已在别处更新，本次没有保存。当前草稿已保留。";
      refreshProjects().catch(() => {});
    }
    if (error.message.includes("家目录") || error.message.toLowerCase().includes("home directory")) {
      draft.needsHome = true;
    }
    if (selectedPath === path) showSaveProblem();
    else toast(error.message, true);
    return false;
  } finally {
    setBusy(false);
  }
}
function rename() {
  const path = selectedPath,
    draft = draftFor(path);
  if (!draft || draft.conflict || busy) return;
  const revision = draft.base.revision;
  const isEn = Boolean(globalThis.peerlyI18n?.isEn());
  modal(
    isEn ? "Rename Project" : "重命名项目",
    `<label class="field"><span class="field-heading">${isEn ? "Project Name" : "项目名称"}</span><input name="name" value="${esc(draft.name)}" autofocus required pattern="[A-Za-z0-9_\\-]+" autocomplete="off" spellcheck="false"></label>`,
    `<button class="primary" type="submit">${isEn ? "Save" : "保存"}</button>`,
  );
  confirmAction = async () => {
    const en = Boolean(globalThis.peerlyI18n?.isEn());
    if (draftFor(path)?.base.revision !== revision)
      throw Error(
        en
          ? "This project changed elsewhere. Reopen the dialog and try again."
          : "项目已在别处更新，请重新打开后重试。",
      );
    const name = $("#modal-form").elements.name.value.trim();
    if (await saveProject(["name"], { name }, path)) return true;
    throw Error(
      draftFor(path)?.error ||
        (en ? "This project changed. Reload and try again." : "项目已更新，请重新载入后重试。"),
    );
  };
}
// Another project that has this folder too, as an imported project's card says.
function sharedWith(project, folder) {
  const others = (project.shared || [])
    .filter((s) => s.folder === folder)
    .map((s) => s.project);
  return others.length
    ? `<span class="import-held">${t(` · 也在 ${esc(others.join("、"))}`, ` · also in ${esc(others.join(", "))}`)}</span>`
    : "";
}
function showImports() {
  const target = $("#import-projects");
  if (!target) return;
  const chosen = target.querySelector("[aria-pressed=true]")?.dataset.import;
  target.closest(".field").hidden = !imports.length;
  target.innerHTML = imports
    .map(
      (project, index) =>
        `<button type="button" class="import-project" data-import="${index}" aria-pressed="${String(index) === chosen}" ${modalBusy ? "disabled" : ""}><span class="import-head"><strong>${esc(project.name)}</strong><span class="import-source">${esc(project.agents.join(" · "))}</span></span><span class="import-folders mono">${project.folders.map((folder) => esc(folder) + sharedWith(project, folder)).join("<br>")}</span></button>`,
    )
    .join("");
}
function chooseImport(index) {
  const project = imports[index],
    form = $("#modal-form");
  if (!project || !form) return;
  form
    .querySelectorAll("[data-import]")
    .forEach((node) =>
      node.setAttribute(
        "aria-pressed",
        String(node.dataset.import === String(index)),
      ),
    );
  form.elements.name.value = project.name;
  registerFolders.splice(0, registerFolders.length, ...project.folders);
  updateFolders(folderOwner(form));
}
function register() {
  if (busy || !loaded) return;
  registerFolders.splice(0);
  modal(
    t("注册项目", "Register Project"),
    `<div class="field import-choices" hidden><span class="field-heading">${t("从 Codex / Claude Code 导入", "Import from Codex / Claude Code")}<span class="field-hint">${t("选择后可再修改", "Editable after selection")}</span></span><div class="import-list" id="import-projects"></div></div><label class="field"><span class="field-heading">${t("项目名称", "Project Name")}</span><input name="name" placeholder="${t("项目名称", "Project name")}" required pattern="[A-Za-z0-9_\\-]+" autocomplete="off" spellcheck="false"></label><label class="field"><span class="field-heading">${t("项目说明", "Project Description")}</span><textarea class="markdown-input" name="description" rows="3" spellcheck="false"></textarea></label>` +
      folderField({ folders: registerFolders, min: 0 }, true),
    `<button class="primary" type="submit">${t("注册", "Register")}</button>`,
  );
  const version = modalVersion;
  candidatesLoaded = false;
  loadCandidates()
    .then(() => {
      if (version !== modalVersion) return;
      showImports();
      const adder = $("#modal-form .folder-adder");
      if (adder && !adder.hidden) showFound(adder);
    })
    .catch((error) => {
      if (version === modalVersion) modalError(error);
    });
  confirmAction = async () => {
    const form = $("#modal-form"),
      name = form.elements.name.value.trim(),
      description = form.elements.description.value;
    checkDescription(description);
    if (projects.some((project) => projectName(project) === name))
      throw Error(t("项目名称已存在", "A project with this name already exists"));
    const folders = foldersFrom(registerFolders);
    setBusy(true);
    try {
      const result = await call("project_save", {
        path: folders[0],
        folders,
        name,
        description,
        create_only: true,
        senders: null,
        wake: true,
        pick: true,
        allow_home: Boolean(form.elements.allow_home?.checked),
      });
      readForm();
      const project = savedProject(result),
        index = projects.findIndex((p) => p.path === project.path);
      if (index < 0) projects.push(project);
      else projects[index] = project;
      drafts.set(project.path, makeDraft(project));
      selectedPath = project.path;
      showPane(projectPane);
      render(true);
      void room?.refresh();
      toast(result.note ? t(`已注册。${result.note}`, `Registered. ${result.note}`) : t("已注册项目", "Project registered"));
      return true;
    } catch (error) {
      if (
        (error.message.includes("家目录") || error.message.toLowerCase().includes("home directory")) &&
        !form.elements.allow_home
      ) {
        const label = document.createElement("label");
        label.className = "home-confirm";
        label.innerHTML =
          `<input type="checkbox" name="allow_home"><span>${t("确认关联包含家目录的文件夹", "Confirm linking a folder that includes your home directory")}</span>`;
        form.querySelector(".modal-body").append(label);
      }
      throw error;
    } finally {
      setBusy(false);
    }
  };
}
function unregister() {
  if (busy) return;
  const path = selectedPath,
    draft = draftFor(path);
  const name = draft.name || projectName(draft.base);
  modal(
    t(`取消注册 ${name}？`, `Unregister ${name}?`),
    `<p>${t("关联文件夹中的会话将退出网络。本地文件不会删除。", "Sessions in linked folders will leave the network. Local files are not deleted.")}</p>`,
    `<button class="primary" type="submit">${t("取消注册", "Unregister")}</button>`,
  );
  confirmAction = async () => {
    setBusy(true);
    try {
      await call("remove_project", { project: path });
      projects = projects.filter((project) => project.path !== path);
      drafts.delete(path);
      if (selectedPath === path) {
        selectedPath = projects[0]?.path;
      }
      render(true);
      void room?.refresh();
      toast(t("已取消注册", "Project unregistered"));
      return true;
    } finally {
      setBusy(false);
    }
  };
}
function reloadProject() {
  const path = selectedPath;
  modal(
    t("重新载入项目？", "Reload project?"),
    `<p>${t("这会载入最新设置，并丢弃当前项目尚未保存的修改。", "This loads the latest settings and discards unsaved changes for this project.")}</p>`,
    `<button class="primary" type="submit">${t("重新载入", "Reload")}</button>`,
  );
  confirmAction = async () => {
    const data = await call("projects", { refresh_candidates: false });
    const latest = data.projects.find((project) => project.path === path);
    if (latest) {
      const index = projects.findIndex((project) => project.path === path);
      if (index >= 0) projects[index] = latest;
      else projects.push(latest);
      drafts.set(path, makeDraft(latest));
    } else {
      projects = projects.filter((project) => project.path !== path);
      drafts.delete(path);
      if (selectedPath === path) selectedPath = projects[0]?.path;
    }
    render(true);
    return true;
  };
}
async function refreshProjects() {
  const version = ++refreshVersion;
  const data = await call("projects", { refresh_candidates: false });
  if (version !== refreshVersion || busy) return;
  readForm();
  candidates = data.candidates || [];
  let rerender = !loaded;
  for (const project of data.projects) {
    const draft = drafts.get(project.path);
    if (!draft) drafts.set(project.path, makeDraft(project));
    else if (project.revision !== draft.base.revision) {
      if (isDirty(draft)) draft.conflict = true;
      else {
        drafts.set(project.path, makeDraft(project));
        if (project.path === selectedPath) rerender = true;
      }
    }
  }
  const next = [...data.projects];
  // An externally removed project with a local draft stays visible until the person explicitly reloads it.
  for (const project of projects)
    if (!next.some((p) => p.path === project.path)) {
      const draft = drafts.get(project.path);
      if (isDirty(draft)) {
        draft.conflict = true;
        next.push(project);
      } else drafts.delete(project.path);
    }
  projects = next;
  loaded = true;
  initialLoadState = null;
  if (!projects.some((project) => project.path === selectedPath)) {
    selectedPath = projects[0]?.path;
    rerender = true;
  }
  if (rerender) render();
  else {
    renderShell();
    renderStatus();
  }
}

function openActionMenu() {
  return $(".action-menu:not([hidden])");
}
function closeActionMenu(restoreFocus = false) {
  const menu = openActionMenu();
  if (!menu) return;
  const button = menu.previousElementSibling;
  setDisclosure(button, menu, false);
  if (restoreFocus) button.focus({ preventScroll: true });
}
function toggleMenu(button) {
  const menu = button.nextElementSibling,
    open = menu.hidden;
  closeActionMenu();
  if (!open) return;
  menu.classList.remove("above");
  setDisclosure(button, menu, true);
  const viewport = button.closest("#modal, .main")?.getBoundingClientRect();
  if (viewport && menu.getBoundingClientRect().bottom > viewport.bottom) {
    const trigger = button.getBoundingClientRect();
    menu.classList.toggle(
      "above",
      trigger.top - viewport.top > viewport.bottom - trigger.bottom,
    );
  }
  menu.querySelector("button:not(:disabled)")?.focus({ preventScroll: true });
}
async function copyFolder(folder) {
  try {
    await navigator.clipboard.writeText(folder);
    toast(t("已复制路径", "Path copied"));
  } catch {
    toast(t("无法访问剪贴板。可选中路径并复制。", "Could not access clipboard. Select and copy the path manually."), true);
  }
}
const actions = {
  register,
  rename,
  unregister,
  "toggle-menu": toggleMenu,
  "show-filter": showFilter,
  "edit-description": editDescription,
  "read-description": readDescription,
  "toggle-reception": toggleReception,
  "open-automations": () => {
    pendingPane = null;
    if (!$("#automations-content").hidden && $("#automations-content form")) return;
    readForm();
    showPane($("#automations-content"));
    return automations.open();
  },
  "open-workflows": () => {
    pendingPane = null;
    return openWorkflows();
  },
  "wf-new": () => {
    editingWorkflow = {
      selectedStage: 0,
      draft: {
        id: newWorkflowId(),
        name: "",
        stages: [{ name: t("执行", "Execute"), agent: "inherit", model: "", instructions: "", confirm_before_next: false }],
      },
    };
    renderWorkflows();
  },
  "wf-edit": (btn) => {
    const wf = workflows.find(w => w.id === btn.dataset.wfId);
    if (!wf) return;
    editingWorkflow = { selectedStage: 0, draft: clone(wf) };
    renderWorkflows();
  },
  "wf-select-stage": (btn) => {
    if (!editingWorkflow) return;
    editingWorkflow.selectedStage = Number(btn.dataset.wfStageIdx || 0);
    editingWorkflow.customModel = false;
    renderWorkflows();
  },
  "wf-set-host": (btn) => {
    if (!editingWorkflow) return;
    const stage = editingWorkflow.draft.stages?.[editingWorkflow.selectedStage || 0];
    if (!stage) return;
    stage.agent = btn.dataset.wfVal || "inherit";
    stage.model = "";
    editingWorkflow.customModel = false;
    renderWorkflows();
  },
  "wf-set-model": (btn) => {
    if (!editingWorkflow) return;
    const stage = editingWorkflow.draft.stages?.[editingWorkflow.selectedStage || 0];
    if (!stage) return;
    stage.model = btn.dataset.wfVal || "";
    renderWorkflows();
  },
  "wf-set-confirm": (btn) => {
    if (!editingWorkflow) return;
    const stage = editingWorkflow.draft.stages?.[editingWorkflow.selectedStage || 0];
    if (!stage) return;
    stage.confirm_before_next = btn.dataset.wfVal === "1";
    renderWorkflows();
  },
  "wf-delete": async (btn) => {
    await persistWorkflow("workflow_delete", { id: btn.dataset.wfId }).catch(e => toast(e.message || String(e), true));
  },
  "wf-add-stage": () => {
    if (!editingWorkflow) return;
    editingWorkflow.draft.stages.push({
      name: t("新 Agent", "New agent"),
      agent: "inherit",
      model: "",
      instructions: "",
      confirm_before_next: false,
    });
    editingWorkflow.selectedStage = editingWorkflow.draft.stages.length - 1;
    renderWorkflows();
  },
  "wf-remove-stage": (btn) => {
    if (!editingWorkflow || editingWorkflow.draft.stages.length <= 1) return;
    const idx = Number(btn.dataset.wfStageIdx);
    editingWorkflow.draft.stages.splice(idx, 1);
    editingWorkflow.selectedStage = Math.max(0, Math.min(editingWorkflow.selectedStage || 0, editingWorkflow.draft.stages.length - 1));
    renderWorkflows();
  },
  "wf-cancel": () => {
    editingWorkflow = null;
    renderWorkflows();
  },
  "wf-save": async () => {
    if (!editingWorkflow) return;
    const wf = clone(editingWorkflow.draft);
    wf.name = (wf.name || "").trim();
    if (!wf.name) {
      toast(t("请填写工作流名称", "Please enter a workflow name"), true);
      return;
    }
    wf.stages = (wf.stages || []).map((s) => ({
      name: (s.name || "").trim(),
      agent: s.agent || "inherit",
      model: (s.model || "").trim() || null,
      instructions: (s.instructions || "").trim(),
      skills: Array.isArray(s.skills) ? s.skills : [],
      confirm_before_next: Boolean(s.confirm_before_next),
    }));
    if (wf.stages.some((s) => !s.name)) {
      toast(t("每个阶段都需要填写名称", "Every stage needs a name"), true);
      return;
    }
    await persistWorkflow("workflow_save", { workflow: wf }).catch(e => toast(e.message || String(e), true));
  },
  "add-folder": addFolder,
  "add-path": addPath,
  "pick-folders": pickFolders,
  "close-modal": closeModal,
  "reload-project": reloadProject,
  "open-room": () => room?.enter(),
  "open-agents": () => openAgents(),
  "retry-load": retryLoad,
};
document.addEventListener("click", (event) => {
  const button = event.target.closest("button");
  const menu = openActionMenu();
  if (menu && !menu.parentElement.contains(event.target)) closeActionMenu();
  if (!button || button.disabled) return;
  if (button.closest(".action-menu")) closeActionMenu(true);
  if (button.dataset.project) {
    openProject(button.dataset.project);
    return;
  }
  if (button.dataset.save) {
    const fields = button.dataset.save === "agent" ? ["agent", "executionMode"] : [button.dataset.save];
    void saveProject(fields);
    return;
  }
  if (button.dataset.cancel) {
    discardChange(button.dataset.cancel);
    return;
  }
  if (button.dataset.import !== undefined) {
    chooseImport(Number(button.dataset.import));
    return;
  }
  if (button.dataset.addFolder !== undefined) {
    addFolders(button, [button.dataset.addFolder]);
    return;
  }
  if (button.dataset.copyFolder !== undefined) {
    void copyFolder(button.dataset.copyFolder);
    return;
  }
  if (button.dataset.removeFolder !== undefined) {
    const owner = folderOwner(button);
    if (owner?.min) readForm();
    const index = owner?.folders.indexOf(button.dataset.removeFolder) ?? -1;
    if (index >= 0 && owner.folders.length > owner.min) {
      const add = button
        .closest(".folder-field")
        .querySelector("[data-action=add-folder]");
      owner.folders.splice(index, 1);
      updateFolders(owner);
      add.focus({ preventScroll: true });
    }
    return;
  }
  actions[button.dataset.action]?.(button);
});
function updateProjectInput(event) {
  if (!event.target.closest("#project-form")) return;
  readForm();
  const draft = draftFor();
  if (!draft.conflict) draft.error = "";
  renderStatus();
}
function updateWorkflowEditorInput(event) {
  if (!editingWorkflow) return false;
  if (event.target.dataset?.wfModelSelect != null) {
    const idx = Number(event.target.dataset.wfModelSelect);
    const stage = editingWorkflow.draft.stages?.[idx];
    if (!stage) return true;
    const val = event.target.value;
    if (val === "__custom__") {
      editingWorkflow.customModel = true;
    } else {
      editingWorkflow.customModel = false;
      stage.model = val;
    }
    renderWorkflows();
    return true;
  }
  const wfField = event.target.dataset?.wfField;
  if (wfField === "name") {
    editingWorkflow.draft.name = event.target.value;
    return true;
  }
  const stField = event.target.dataset?.wfStage;
  if (stField) {
    const idx = Number(event.target.dataset.wfStageIdx);
    const stage = editingWorkflow.draft.stages?.[idx];
    if (!stage) return true;
    if (stField === "confirm_before_next") {
      stage.confirm_before_next = Boolean(event.target.checked);
    } else {
      stage[stField] = event.target.value;
      if (stField === "name") {
        const nodeLabel = document.querySelector(`[data-wf-node-name="${idx}"]`);
        if (nodeLabel) nodeLabel.textContent = event.target.value || t("未命名", "Untitled");
      }
    }
    return true;
  }
  return false;
}
document.addEventListener("input", (event) => {
  if (updateWorkflowEditorInput(event)) return;
  if (event.target.name !== "agent" && event.target.name !== "execution_mode") updateProjectInput(event);
});
document.addEventListener("change", (event) => {
  if (updateWorkflowEditorInput(event)) return;
  if (event.target.name === "agent" || event.target.name === "execution_mode") updateProjectInput(event);
});
document.addEventListener("submit", async (event) => {
  if (event.target.id === "project-form") {
    event.preventDefault();
    await saveProject();
    return;
  }
  if (event.target.id !== "modal-form") return;
  event.preventDefault();
  if (!confirmAction || modalBusy) return;
  const action = confirmAction,
    version = modalVersion,
    controls = new Map(
      [...event.target.querySelectorAll("button,input,textarea,select")].map(
        (control) => [control, control.disabled],
      ),
    );
  modalBusy = true;
  controls.forEach((_, control) => (control.disabled = true));
  $("#modal-error").textContent = "";
  let close = false;
  try {
    close = await action();
  } catch (error) {
    if (version === modalVersion) modalError(error);
  } finally {
    modalBusy = false;
    if (version === modalVersion)
      event.target
        .querySelectorAll("button,input,textarea,select")
        .forEach(
          (control) => (control.disabled = controls.get(control) ?? false),
        );
  }
  if (close !== false && version === modalVersion) closeModal();
});
document.addEventListener("keydown", (event) => {
  if (event.isComposing) return;
  if (event.key === "Enter" && event.target.name === "folder_path") {
    event.preventDefault();
    addPath(event.target);
    return;
  }
  const menu = openActionMenu();
  if (menu && event.key === "Escape") {
    event.preventDefault();
    closeActionMenu(true);
    return;
  }
  if (
    menu?.contains(event.target) &&
    ["ArrowDown", "ArrowUp"].includes(event.key)
  ) {
    const buttons = [...menu.querySelectorAll("button:not(:disabled)")];
    const index = buttons.indexOf(event.target),
      offset = event.key === "ArrowUp" ? -1 : 1;
    event.preventDefault();
    buttons[(index + offset + buttons.length) % buttons.length]?.focus({
      preventScroll: true,
    });
    return;
  }
  if (!nativeDialog && dialogOpen()) {
    if (event.key === "Escape") {
      event.preventDefault();
      closeModal();
      return;
    }
    if (event.key === "Tab") {
      const controls = modalFocusables();
      const first = controls[0],
        last = controls[controls.length - 1];
      if (!controls.length) {
        event.preventDefault();
        modalNode.focus();
      } else if (
        event.shiftKey &&
        (document.activeElement === first ||
          document.activeElement === modalNode)
      ) {
        event.preventDefault();
        last.focus();
      } else if (
        !event.shiftKey &&
        (document.activeElement === last ||
          document.activeElement === modalNode)
      ) {
        event.preventDefault();
        first.focus();
      }
      return;
    }
  }
  if (
    !projectFilter.hidden &&
    event.target.closest(".sidebar") &&
    event.key === "Escape"
  ) {
    event.preventDefault();
    clearSearch();
    renderShell();
    if (projectFind.hidden)
      focusProjectRow(projectItems.querySelector(".active"));
    else projectFind.focus();
    return;
  }
  if (
    event.target === projectQuery &&
    ["Enter", "ArrowDown"].includes(event.key)
  ) {
    event.preventDefault();
    const first = projectItems.querySelector(".project-row");
    if (event.key === "Enter") first?.click();
    else focusProjectRow(first);
    return;
  }
  if (event.target.matches(".project-row")) {
    const offsets = { ArrowDown: 1, ArrowRight: 1, ArrowUp: -1, ArrowLeft: -1 };
    if (event.key in offsets || event.key === "Home" || event.key === "End") {
      const rows = [...projectItems.querySelectorAll(".project-row")];
      const index = rows.indexOf(event.target),
        last = rows.length - 1;
      const next =
        event.key === "Home"
          ? 0
          : event.key === "End"
            ? last
            : Math.max(0, Math.min(last, index + offsets[event.key]));
      event.preventDefault();
      focusProjectRow(rows[next]);
      return;
    }
  }
  if (
    (event.metaKey || event.ctrlKey) &&
    event.key === "s" &&
    !dialogOpen() &&
    !projectPane.hidden
  ) {
    event.preventDefault();
    void saveProject();
  }
});
document.addEventListener("focusin", (event) => {
  const menu = openActionMenu();
  if (menu && !menu.parentElement.contains(event.target)) closeActionMenu();
  if (!nativeDialog && dialogOpen() && !modalNode.contains(event.target))
    focusModal();
});
$("#modal").addEventListener("cancel", (event) => {
  event.preventDefault();
  closeModal();
});
function hasUnsavedProjectChanges() {
  readForm();
  return [...drafts.values()].some(isDirty) || Boolean(grokProjects?.isDirty());
}
window.addEventListener("beforeunload", (event) => {
  if (hasUnsavedProjectChanges()) {
    event.preventDefault();
    event.returnValue = "";
  }
});
window.addEventListener("resize", () => {
  updateSearchAvailability();
  updateDescriptionSummary();
});
window.addEventListener("focus", () => {
  if (loaded && !busy)
    refreshProjects().catch((error) => toast(error.message, true));
  refreshNotifications();
  void grokProjects?.refresh();
  void room?.refresh();
  if (typeof boards !== "undefined") void boards?.refresh();
});
window.addEventListener("peerly-open-pane", ({ detail }) => {
  if (detail === "room") {
    pendingPane = "room";
    if (loaded && room) {
      pendingPane = null;
      room.enter();
    }
  } else if (detail === "boards") {
    pendingPane = "boards";
    if (loaded && typeof boards !== "undefined" && boards) {
      pendingPane = null;
      boards.enter();
    }
  }
});
function renderInitialError(message) {
  initialLoadState = { kind: "error", message };
  const tr = (zh, en) => (globalThis.peerlyI18n?.isEn() ? en : zh);
  $("#project-items").innerHTML = `<div class="sidebar-empty">${tr("未连接", "Disconnected")}</div>`;
  $("#content").innerHTML =
    `<div class="full-empty"><div><p class="empty-error">${esc(message)}</p><button type="button" class="secondary" data-action="retry-load">${tr("重试", "Retry")}</button></div></div>`;
}
let initialLoadState = null;
function renderInitialReconnecting() {
  initialLoadState = { kind: "reconnecting" };
  const tr = (zh, en) => (globalThis.peerlyI18n?.isEn() ? en : zh);
  $("#project-items").innerHTML = `<div class="sidebar-empty">${tr("正在重连…", "Reconnecting…")}</div>`;
  $("#content").innerHTML =
    `<div class="full-empty"><div><p>${tr("正在重新连接 Starling…", "Reconnecting to Starling…")}</p></div></div>`;
}
async function requestNativeReconnect(fallbackMessage) {
  if (!nativeBridge) return false;
  const pane =
    pendingPane ||
    (room?.active?.()
      ? "room"
      : typeof boards !== "undefined" && boards?.active?.()
        ? "boards"
        : null);
  pendingPane = pane;
  if (loaded) {
    loaded = false;
    if (grokProjects?.active?.()) grokProjects.leave?.();
    if (room?.active?.()) room.leave?.();
    if (typeof boards !== "undefined" && boards?.active?.()) boards.leave?.();
  }
  clearTimeout(autoReconnectTimer);
  renderInitialReconnecting();
  try {
    if ((await nativeBridge.postMessage({ op: "reconnect", pane })) === true) {
      autoReconnectTimer = setTimeout(() => {
        if (!loaded) renderInitialError(fallbackMessage);
      }, 12000);
      return true;
    }
  } catch {
    // Fall back to showing the error and manual retry.
  }
  return false;
}
async function retryLoad() {
  const tr = (zh, en) => (globalThis.peerlyI18n?.isEn() ? en : zh);
  if (
    await requestNativeReconnect(
      tr("无法连接 Starling，请关闭窗口后重新打开。", "Cannot connect to Starling. Close and reopen the window."),
    )
  ) {
    return;
  }
  return initialize();
}
async function initialize() {
  const params = new URLSearchParams(location.hash.slice(1)),
    token = params.get("token");
  history.replaceState(null, "", location.pathname);
  try {
    await authenticate(token);
    clearTimeout(autoReconnectTimer);
    $("#workflows-nav").disabled = false;
    if ($("#automations-nav")) {
      $("#automations-nav").disabled = false;
      void automations.refreshCount();
    }
    try {
      const langInfo = await call("language", {});
      if (langInfo?.effective && globalThis.peerlyI18n) {
        globalThis.peerlyI18n.setLang(langInfo.effective);
        syncLanguageControls();
        void nativeBridge?.postMessage({ op: "setLanguage", language: langInfo.effective }).catch(() => {});
      }
    } catch {
      // Older daemons omit `language`; keep detected browser/OS locale.
    }
    try {
      const modeInfo = await call("execution_mode", {});
      if (modeInfo?.mode === "auto" || modeInfo?.mode === "review") {
        globalExecutionMode = modeInfo.mode;
        syncExecutionModeControls();
      }
    } catch {
      // Older daemons omit `execution_mode`; keep default `auto`.
    }
    void refreshHostAgents();
    await Promise.all([
      refreshProjects(),
      room.refresh(),
      typeof boards !== "undefined" ? boards?.refresh?.().catch(() => {}) : Promise.resolve(),
    ]);
    $("#grok-connection-open").disabled = false;
    void grokProjects.refresh();
    if (pendingPane === "room") {
      pendingPane = null;
      room.enter();
    } else if (pendingPane === "boards" && typeof boards !== "undefined" && boards) {
      pendingPane = null;
      boards.enter();
    } else if (
      $("#automations-content")?.hidden !== false &&
      (typeof workflowsPane === "undefined" || workflowsPane.hidden) &&
      ((room.view().loaded && !room.hasTeam()) || (room.hasTeam() && !projects.length))
    ) {
      room.enter();
    }
  } catch (error) {
    if (loaded) {
      toast(error.message, true);
      return;
    }
    if (nativeBridge && !autoReconnectTried) {
      autoReconnectTried = true;
      if (await requestNativeReconnect(error.message)) return;
    }
    renderInitialError(error.message);
  }
}

let feishuView;
let feishuLoadError = "";
const feishu = createFeishuClient({
  request,
  authenticate,
  getCsrf: () => csrf,
  onView: renderNotifications,
  onBusy(value) {
    feishuEntry.disabled = value;
    for (const button of notificationDetail.querySelectorAll(
      "[data-feishu-action]",
    ))
      button.disabled = value;
  },
});
function setNotificationText(selector, text) {
  const node = $(selector);
  if (node && node.textContent !== text) node.textContent = text;
}
function syncNotificationPlaceholder() {
  if (feishuView) return;
  const isEn = Boolean(globalThis.peerlyI18n?.isEn());
  setNotificationText(
    "#channel-feishu-status",
    feishuLoadError ? (isEn ? "Load failed" : "读取失败") : (isEn ? "Loading…" : "正在读取…"),
  );
  if (!feishuLoadError) {
    setNotificationText(
      "#notification-state",
      isEn ? "Loading connection status…" : "正在读取连接状态…",
    );
  }
  if (feishuEntry) {
    feishuEntry.textContent = isEn ? "Connect" : "连接";
    feishuEntry.setAttribute("aria-label", isEn ? "Connect Feishu" : "连接飞书");
  }
}
function renderNotifications(view) {
  feishuLoadError = "";
  const isEn = Boolean(globalThis.peerlyI18n?.isEn());
  const { status, busy: inProgress, canEnableClick, needsConfirmation } =
    feishuViewState(view);
  const binding = view.ready
    ? (isEn ? "Enabled" : "已启用")
    : view.bound
      ? (isEn ? "Pending" : "待启用")
      : (isEn ? "Not connected" : "未连接");
  const channelStatus =
    inProgress && !view.bound
      ? (view.qr_svg ? (isEn ? "Waiting for scan" : "等待扫码") : (isEn ? "Connecting" : "连接中"))
      : binding;
  setNotificationText("#channel-feishu-status", channelStatus);
  $("#channel-feishu-status").classList.toggle("ready", view.ready);
  $("#notification-binding-status").textContent = binding;
  $("#notification-binding-status").classList.toggle("ready", view.ready);
  const action = view.ready
    ? (isEn ? "Manage" : "管理")
    : view.bound || inProgress
      ? (isEn ? "Continue" : "继续")
      : (isEn ? "Connect" : "连接");
  feishuEntry.textContent = action;
  feishuEntry.setAttribute("aria-label", isEn ? `${action} Feishu` : action + "飞书");
  feishuEntry.classList.toggle("primary", !view.ready);
  feishuEntry.classList.toggle("secondary", view.ready);
  if (!feishuView) feishuEntry.disabled = false;
  feishuView = view;

  setNotificationText("#notification-error", "");
  setNotificationText(
    "#notification-state",
    view.state === "ready" || view.state === "disconnected" ? "" : status,
  );
  $("#notification-scan").hidden = !view.qr_svg;
  const qr = $("#notification-qr");
  qr.hidden = !view.qr_svg;
  if (view.qr_svg) {
    const source = "data:image/svg+xml;base64," + btoa(view.qr_svg);
    if (qr.src !== source) qr.src = source;
    $("#notification-expiry").textContent = isEn
      ? `QR code expires in ~${view.expires_in || 0}s`
      : "二维码约 " + (view.expires_in || 0) + " 秒后过期";
  } else qr.removeAttribute("src");

  const begin = $("#notification-begin");
  begin.hidden = inProgress;
  begin.textContent = view.bound
    ? (isEn ? "Reconnect via QR" : "重新扫码连接")
    : view.state === "disconnected"
      ? (isEn ? "Connect Feishu" : "连接飞书")
      : (isEn ? "Scan again" : "重新扫码");
  begin.classList.toggle("primary", !view.bound);
  begin.classList.toggle("secondary", view.bound);
  $("#notification-cancel").hidden = !inProgress;
  const test = $("#notification-test");
  test.hidden = !view.bound || inProgress;
  test.textContent = ["test_sent", "failed"].includes(view.state)
    ? (isEn ? "Resend test card" : "重新发送测试卡")
    : (isEn ? "Send test card" : "发送测试卡");
  test.classList.toggle("primary", !view.ready && !needsConfirmation);
  test.classList.toggle("secondary", view.ready || needsConfirmation);
  $("#notification-confirm").hidden = !needsConfirmation;
  $("#notification-callback").hidden = !view.ready || !view.callback_supported;
  const callbackStatus = $("#notification-callback-status");
  callbackStatus.textContent = view.callback_ready
    ? (isEn ? "Enabled" : "已启用")
    : (isEn ? "Disabled" : "未启用");
  callbackStatus.classList.toggle("ready", view.callback_ready);
  $("#notification-callback_upgrade").hidden = !canEnableClick;
  $("#notification-callback_test").hidden = !canEnableClick;
  $("#notification-disconnect").hidden = !view.bound || inProgress;
  $("#notification-approval").hidden = !(
    view.bound &&
    (view.state === "failed" || (!view.ready && !inProgress && !needsConfirmation))
  );
  $("#notification-console").hidden = !view.bound;
}
function refreshNotifications() {
  if (
    settingsPane.hidden ||
    activeSettingsTab !== "notifications" ||
    document.hidden ||
    grokProjects?.active() ||
    room?.active()
  )
    return;
  return feishu.refresh().catch((error) => {
    feishuLoadError = error.message;
    if (!feishuView) {
      syncNotificationPlaceholder();
    }
    setNotificationText("#notification-error", error.message);
    setNotificationText("#notification-state", error.message);
  });
}
async function notificationAction(action) {
  const errorBox = $("#notification-detail-error");
  errorBox.textContent = "";
  try {
    await feishu.act(action);
  } catch (error) {
    errorBox.textContent = error.message;
  }
}
settingsNav.addEventListener("click", () => {
  openSettings(activeSettingsTab, { focusTitle: true });
});
settingsPane.addEventListener("click", (event) => {
  const tabBtn = event.target.closest("[data-settings-tab]");
  if (tabBtn) {
    selectSettingsTab(tabBtn.dataset.settingsTab);
    return;
  }
  const langBtn = event.target.closest("[data-set-lang]");
  if (langBtn) {
    void setInterfaceLanguage(langBtn.dataset.setLang);
    return;
  }
  const execBtn = event.target.closest("[data-set-execution-mode]");
  if (execBtn) {
    void setGlobalExecutionMode(execBtn.dataset.setExecutionMode);
  }
});
document.addEventListener("keydown", (event) => {
  if ((event.metaKey || event.ctrlKey) && !event.altKey && !event.shiftKey && event.key === ",") {
    if (dialogOpen()) return;
    event.preventDefault();
    openSettings(activeSettingsTab, { focusTitle: true });
  }
});
$("#notifications-back").addEventListener("click", () => {
  selectSettingsTab("notifications", { detail: false });
  const focus = feishuEntry.disabled ? $("#settings-tab-notifications") : feishuEntry;
  focus?.focus({ preventScroll: true });
});
feishuEntry.addEventListener("click", () => {
  selectSettingsTab("notifications", { detail: true, focus: true });
  if (!feishuView.bound && !feishuViewState(feishuView).busy)
    void notificationAction("begin");
});
notificationDetail.addEventListener("click", (event) => {
  const action = event.target.closest("[data-feishu-action]")?.dataset.feishuAction;
  if (!action) return;
  if (action !== "disconnect") {
    void notificationAction(action);
    return;
  }
  modal(
    t("断开本机飞书通知？", "Disconnect Feishu notifications on this Mac?"),
    `<p>${t("断开后由 Starling 在这台电脑上提醒。已创建的机器人可在飞书开发者后台管理。", "Starling will alert you locally on this Mac after disconnecting. Existing bots can be managed in the Feishu Developer Console.")}</p>`,
    `<button class="primary danger" type="submit">${t("断开连接", "Disconnect")}</button>`,
  );
  confirmAction = async () => {
    await feishu.act("disconnect");
    selectSettingsTab("notifications", { detail: false });
    modalOpener = feishuEntry;
    return true;
  };
});
$("#notification-console").addEventListener("click", async (event) => {
  if (!nativeBridge) return;
  event.preventDefault();
  try {
    if ((await nativeBridge.postMessage({ op: "openFeishuConsole" })) === true)
      return;
  } catch {
    // The native browser launch can be retried from the link.
  }
  $("#notification-detail-error").textContent = t(
    "无法打开飞书开发者后台，请重试。",
    "Could not open the Feishu Developer Console. Please try again.",
  );
});
document.addEventListener("visibilitychange", refreshNotifications);
setInterval(refreshNotifications, 4000);

function hostAgentPresentation(agent) {
  const isEn = Boolean(globalThis.peerlyI18n?.isEn());
  const issues = Array.isArray(agent.issues) ? agent.issues : [];
  if (agent.installed && agent.wired && issues.length === 0 && (!agent.primary || agent.cli_installed)) {
    const desc =
      agent.id === "agy"
        ? (isEn
            ? "Desktop app and agy CLI are ready for @ mentions, messaging, and auto-starting sessions"
            : "桌面端与 agy CLI 均已就绪，支持 @、收发与自动新开会话")
        : agent.primary
          ? (isEn
              ? "Ready for live messaging, @ mentions, and auto-starting sessions"
              : "支持即时收发、@ 补全与自动新开会话")
          : (isEn ? "Connected to Starling" : "已接入 Starling");
    return { statusText: isEn ? "Connected" : "已接入", statusClass: "ready", description: desc, actionLabel: null, actionPrimary: false, installCli: false };
  }
  if (agent.installed && agent.wired && issues.length > 0) {
    return {
      statusText: isEn ? "Needs Check" : "需确认",
      statusClass: "warn",
      description: issues.join(isEn ? "; " : "；"),
      actionLabel: isEn ? "Repair" : "修复",
      actionPrimary: false,
      installCli: false,
    };
  }
  if (agent.installed && agent.wired && agent.primary && !agent.cli_installed) {
    const desc =
      agent.id === "agy"
        ? (isEn
            ? "Desktop app connected (@ mentions & messaging work); agy CLI not detected, so auto-starting AGY sessions is unavailable"
            : "桌面端已接入（支持 @ 与收发）；未检测到 agy CLI，暂无法自动或从收件箱新开 AGY 会话")
        : (isEn
            ? "Configuration wired; CLI not detected, so auto-starting sessions is unavailable"
            : "已接入配置；未检测到 CLI，暂无法自动新开会话");
    return {
      statusText: isEn ? "No CLI" : "仅收发 · 缺 CLI",
      statusClass: "warn",
      description: desc,
      actionLabel: agent.can_install_cli ? (isEn ? "Install agy CLI" : "安装 agy CLI") : null,
      actionPrimary: Boolean(agent.can_install_cli),
      installCli: Boolean(agent.can_install_cli),
    };
  }
  if (agent.installed && !agent.wired) {
    const desc =
      agent.id === "agy" && !agent.cli_installed
        ? (isEn
            ? "Antigravity desktop app detected, but MCP/hooks are not configured and agy CLI is not installed"
            : "已检测到 Antigravity 桌面端，尚未写入 MCP 与 Hook，且未安装 agy CLI")
        : (isEn
            ? "Installed locally, but not yet configured for Starling"
            : "已检测到本机安装，尚未写入 Starling 接入配置");
    return {
      statusText: isEn ? "Not Connected" : "未接入",
      statusClass: "warn",
      description: desc,
      actionLabel: agent.can_install_cli
        ? (isEn ? "Install CLI & Connect" : "一键安装并接入")
        : (isEn ? "Connect" : "一键接入"),
      actionPrimary: true,
      installCli: Boolean(agent.can_install_cli),
    };
  }
  const notInstalledDesc =
    agent.id === "agy"
      ? (isEn ? "Antigravity desktop app or agy CLI not detected" : "未检测到 Antigravity 桌面端或 agy CLI")
      : agent.id === "codex"
        ? (isEn ? "Codex desktop app or CLI not detected" : "未检测到 Codex 桌面端或 CLI")
        : (isEn ? "Claude Code CLI not detected" : "未检测到 Claude Code CLI");
  return {
    statusText: isEn ? "Not Installed" : "未安装",
    statusClass: "",
    description: notInstalledDesc,
    actionLabel: agent.can_install_cli ? (isEn ? "Install CLI & Connect" : "安装 CLI 并接入") : null,
    actionPrimary: false,
    installCli: Boolean(agent.can_install_cli),
  };
}

function projectAgentWarning(agentValue, report = hostAgentsReport) {
  if (!agentValue || agentValue === "auto" || !report?.agents?.length) return "";
  const st = report.agents.find((a) => a.id === agentValue);
  if (!st || st.can_spawn) return "";
  const isEn = Boolean(globalThis.peerlyI18n?.isEn());
  if (!st.installed)
    return isEn
      ? `${st.name} is not installed on this Mac, so incoming messages cannot auto-start a session.`
      : `本机尚未安装 ${st.name}，来信将无法自动新开会话。`;
  if (!st.wired && !st.cli_installed)
    return isEn
      ? `${st.name} is not connected and its CLI was not detected, so incoming messages cannot auto-start a session.`
      : `本机尚未接入 ${st.name} 且未检测到 CLI，来信将无法自动新开会话。`;
  if (!st.cli_installed)
    return isEn
      ? `${st.name} CLI was not detected; existing windows can still message, but incoming messages cannot auto-start a session.`
      : `本机未检测到 ${st.name} CLI，仅支持在已打开窗口收发，来信将无法自动新开会话。`;
  if (!st.wired)
    return isEn
      ? `${st.name} is not connected to Starling yet, so incoming messages cannot auto-start a session.`
      : `${st.name} 尚未接入 Starling，来信将无法自动新开会话。`;
  return "";
}

function renderProjectAgentHint(agentValue) {
  const box = $("#project-agent-hint"),
    text = $("#project-agent-hint-text");
  if (!box || !text) return;
  const warning = projectAgentWarning(agentValue);
  box.hidden = !warning;
  if (warning) text.textContent = warning;
}

function renderHostAgentRow(agent) {
  const view = hostAgentPresentation(agent);
  const statusCls = view.statusClass
    ? `notification-status ${view.statusClass}`
    : "notification-status";
  const button = view.actionLabel
    ? `<button class="${view.actionPrimary ? "primary" : "secondary"}" type="button" data-agent-setup="${esc(agent.id)}" data-install-cli="${view.installCli ? "1" : "0"}"${hostAgentsBusy ? " disabled" : ""}>${esc(view.actionLabel)}</button>`
    : "";
  const tr = typeof t === "function" ? t : (zh) => zh;
  const codexNetRow =
    agent.id === "codex" && agent.installed
      ? `<div class="agent-sub-row" data-codex-sandbox-row="1">
          <div class="notification-row-copy">
            <div class="agent-sub-title">${esc(tr("允许沙箱联网", "Allow sandbox network"))}</div>
            <p class="muted">${esc(tr("写入 ~/.codex/config.toml，允许后台 Codex 在沙箱内执行 git push、gh 等联网命令。", "Writes ~/.codex/config.toml so background Codex can run git push, gh, and other networked commands."))}</p>
          </div>
          <div class="wf-seg">
            <button type="button" class="wf-seg-btn${!hostAgentsReport?.codex_sandbox_network ? " is-active" : ""}" data-codex-sandbox-net="0"${hostAgentsBusy ? " disabled" : ""}>${esc(tr("关闭", "Off"))}</button>
            <button type="button" class="wf-seg-btn${hostAgentsReport?.codex_sandbox_network ? " is-active" : ""}" data-codex-sandbox-net="1"${hostAgentsBusy ? " disabled" : ""}>${esc(tr("开启", "On"))}</button>
          </div>
        </div>`
      : "";
  return `<div class="notification-row">
    <div class="notification-row-copy">
      <h3>${esc(agent.name)}</h3>
      <p class="muted">${esc(view.description)}</p>
    </div>
    <div class="notification-row-actions">
      <span class="${statusCls}" role="status">${esc(view.statusText)}</span>
      ${button}
    </div>
  </div>${codexNetRow}`;
}

function renderHostAgents() {
  const list = hostAgentsReport?.agents || [];
  const primary = list.filter((a) => a.primary);
  const attention = primary.some((a) => a.needs_attention);
  if (agentsNavDot) agentsNavDot.hidden = !attention;
  if (settingsNavDot) settingsNavDot.hidden = !attention;
  const canWireAny = primary.some((a) => a.installed && !a.wired);
  const wireAllBtn = $("#agents-wire-all"),
    refreshBtn = $("#agents-refresh");
  if (wireAllBtn) {
    wireAllBtn.hidden = !canWireAny;
    wireAllBtn.disabled = hostAgentsBusy;
  }
  if (refreshBtn) refreshBtn.disabled = hostAgentsBusy;
  const primaryList = $("#agents-primary-list");
  if (primaryList && primary.length) {
    primaryList.innerHTML = primary.map(renderHostAgentRow).join("");
  }
  const draft = draftFor();
  if (draft) renderProjectAgentHint(draft.agent);
}

async function refreshHostAgents() {
  if (!csrf) return;
  try {
    hostAgentsReport = await call("host_agents");
    $("#agents-error").textContent = "";
    renderHostAgents();
    if (editingWorkflow) {
      if (globalThis.PeerlyWorkflowCanvas) mountWorkflowCanvas();
      else renderWorkflows();
    }
  } catch (error) {
    if (!settingsPane.hidden && !agentsOverview.hidden) {
      $("#agents-error").textContent = error.message;
    }
  }
}

async function runHostAgentSetup(agentId = null, installCli = false) {
  if (hostAgentsBusy) return;
  hostAgentsBusy = true;
  const errorBox = $("#agents-error"),
    resultBox = $("#agents-result");
  errorBox.textContent = "";
  resultBox.hidden = false;
  resultBox.textContent = installCli
    ? t(
        "正在下载安装 agy CLI 并写入接入配置，可能需要 1–2 分钟…",
        "Downloading and installing agy CLI and writing configuration (this may take 1–2 minutes)…",
      )
    : t("正在写入接入配置…", "Writing integration configuration…");
  renderHostAgents();
  try {
    const args = { install_cli: Boolean(installCli) };
    if (agentId) args.agent = agentId;
    const report = await call("setup_agents", args);
    hostAgentsReport = report;
    const isEn = Boolean(globalThis.peerlyI18n?.isEn());
    const parts = [];
    if (report.cli_installed_now) parts.push(isEn ? "Installed agy CLI" : "已安装 agy CLI");
    if (report.path_updated)
      parts.push(isEn ? "Added ~/.local/bin to shell PATH" : "已将 ~/.local/bin 写入 shell PATH");
    if (report.wired_now?.length)
      parts.push(
        isEn ? `Connected ${report.wired_now.join(", ")}` : `已接入 ${report.wired_now.join("、")}`,
      );
    if (!parts.length) parts.push(isEn ? "Configuration is already up to date" : "接入配置已是最新");
    const tips = [];
    if (report.needs_restart)
      tips.push(
        isEn
          ? "Restart the desktop app for MCP and hooks to take effect"
          : "请重启对应桌面端使 MCP 与 Hook 生效",
      );
    if (report.needs_login)
      tips.push(
        isEn
          ? "Run `agy` in a terminal to complete Google sign-in before first use"
          : "首次使用 agy CLI 请在终端运行 agy 完成 Google 账号登录",
      );
    const summary = isEn
      ? parts.join(", ") + (tips.length ? `. ${tips.join("; ")}.` : ".")
      : parts.join("，") + (tips.length ? `。${tips.join("；")}。` : "。");
    resultBox.textContent = summary;
    resultBox.hidden = false;
    toast(parts.join(isEn ? ", " : "，"));
  } catch (error) {
    resultBox.hidden = true;
    errorBox.textContent = error.message;
    toast(error.message, true);
  } finally {
    hostAgentsBusy = false;
    renderHostAgents();
  }
}

function openAgents() {
  openSettings("agents", { focusTitle: true });
}

$("#agents-refresh").addEventListener("click", () => void refreshHostAgents());
$("#agents-wire-all").addEventListener("click", () => {
  const needsAgyCli = Boolean(
    hostAgentsReport?.agents?.some(
      (a) => a.id === "agy" && a.installed && !a.cli_installed,
    ),
  );
  void runHostAgentSetup(null, needsAgyCli);
});
agentsOverview.addEventListener("click", (event) => {
  const netBtn = event.target.closest("[data-codex-sandbox-net]");
  if (netBtn) {
    if (hostAgentsBusy) return;
    const enabled = netBtn.dataset.codexSandboxNet === "1";
    if (Boolean(hostAgentsReport?.codex_sandbox_network) === enabled) return;
    hostAgentsBusy = true;
    renderHostAgents();
    void call("codex_sandbox_network", { enabled })
      .then((report) => {
        hostAgentsReport = report;
        toast(
          enabled
            ? t("已开启 Codex 允许沙箱联网", "Enabled Codex sandbox network access")
            : t("已关闭 Codex 允许沙箱联网", "Disabled Codex sandbox network access"),
        );
      })
      .catch((error) => {
        toast(error.message, true);
      })
      .finally(() => {
        hostAgentsBusy = false;
        renderHostAgents();
      });
    return;
  }
  const button = event.target.closest("[data-agent-setup]");
  if (!button) return;
  const id = button.dataset.agentSetup;
  const installCli = button.dataset.installCli === "1";
  void runHostAgentSetup(id, installCli);
});
document.addEventListener("visibilitychange", () => {
  if (!document.hidden && !settingsPane.hidden && activeSettingsTab === "agents")
    void refreshHostAgents();
});

function initializeUpdates() {
  if (!nativeBridge) return;
  const tr = (zh, en) => (globalThis.peerlyI18n?.isEn() ? en : zh);
  const footer = $("#update-footer");
  const button = $("#check-update");
  const label = $("#check-update-label");
  const status = $("#update-status");
  const stateCopy = $("#update-state-copy");
  const versionLabel = $("#update-version");
  const navVersion = $("#settings-nav-version");
  const progressTrack = $("#update-progress");
  const updateLabels = () => ({
    idle: tr("检查更新", "Check updates"),
    checking: tr("检查中…", "Checking…"),
    downloading: tr("下载中…", "Downloading…"),
    installing: tr("安装中…", "Installing…"),
    current: tr("检查更新", "Check updates"),
    installed: tr("即将重启", "Restarting…"),
    failed: tr("重试更新", "Retry update"),
  });
  let revision = 0;
  let currentTimer;
  let manual = false;
  let currentVersion = "";
  let lastDetail = null;

  function show(detailObj) {
    lastDetail = detailObj;
    const { version, state, detail, progress } = detailObj;
    const labels = updateLabels();
    const hint = tr("检查并安装 Starling 更新", "Check and install Starling updates");
    const messages = {
      idle: "",
      checking: tr("正在检查更新…", "Checking for updates…"),
      downloading: tr("发现新版本，正在下载。", "Update found, downloading…"),
      installing: tr("下载完成，正在安装。", "Download complete, installing…"),
      current: tr("当前已是最新版本。", "You are on the latest version."),
      installed: detail
        ? tr(`已安装 v${detail}，即将重启。`, `Installed v${detail}, restarting…`)
        : tr("已安装更新，即将重启。", "Update installed, restarting…"),
      failed: tr(
        `检查更新失败。${detail || "请重试。"}`,
        `Update check failed. ${detail || "Please try again."}`,
      ),
    };
    if (!Object.hasOwn(labels, state)) return;
    if (version) currentVersion = version;
    const pct =
      typeof progress === "number" && Number.isFinite(progress)
        ? Math.max(0, Math.min(100, Math.round(progress)))
        : null;
    if (state === "downloading" && pct !== null) {
      versionLabel.textContent = `${pct}%`;
      if (navVersion) {
        navVersion.textContent = `${pct}%`;
        navVersion.hidden = false;
        navVersion.classList.add("is-progress");
      }
    } else if (currentVersion) {
      versionLabel.textContent = `v${currentVersion}`;
      if (navVersion) {
        navVersion.textContent = `v${currentVersion}`;
        navVersion.hidden = false;
        navVersion.classList.remove("is-progress");
      }
    } else if (navVersion) {
      navVersion.hidden = true;
      navVersion.classList.remove("is-progress");
    }
    const changed = footer.dataset.state !== state;
    footer.dataset.state = state;
    label.textContent = labels[state];
    if (stateCopy) stateCopy.textContent = messages[state] || hint;
    const showProgress = state === "downloading" || state === "installing";
    progressTrack.hidden = !showProgress;
    if (state === "downloading") {
      if (pct !== null) {
        progressTrack.classList.remove("indeterminate");
        progressTrack.value = pct;
        progressTrack.setAttribute("value", String(pct));
      } else {
        progressTrack.classList.add("indeterminate");
        progressTrack.removeAttribute("value");
      }
    } else if (state === "installing") {
      progressTrack.classList.remove("indeterminate");
      progressTrack.value = 100;
      progressTrack.setAttribute("value", "100");
    } else {
      progressTrack.classList.remove("indeterminate");
      progressTrack.value = 0;
      progressTrack.setAttribute("value", "0");
    }
    const busy = ["checking", "downloading", "installing"].includes(state);
    const manualFailure = manual && state === "failed";
    button.setAttribute("aria-disabled", String(busy || state === "installed"));
    button.title = state === "failed" ? messages[state] : hint;
    if (status.textContent !== messages[state]) {
      status.setAttribute("aria-live", manualFailure ? "off" : "polite");
      status.textContent = messages[state];
    }
    if (changed) {
      clearTimeout(currentTimer);
      footer.classList.toggle("update-current", state === "current");
      if (state === "current") {
        currentTimer = setTimeout(() => footer.classList.remove("update-current"), 2600);
      }
    }
    if (!busy) {
      if (manualFailure) toast(messages[state], true);
      manual = false;
    }
  }

  globalThis.peerlyRerenderUpdates = () => {
    if (lastDetail) {
      show(lastDetail);
      return;
    }
    const hint = tr("检查并安装 Starling 更新", "Check and install Starling updates");
    label.textContent = updateLabels().idle;
    if (stateCopy) stateCopy.textContent = hint;
    button.title = hint;
  };

  async function send(op) {
    const requested = ++revision;
    try {
      if ((await nativeBridge.postMessage({ op })) === true) return;
    } catch {
      // A failed bridge request can be retried from the same entry.
    }
    if (requested === revision) show({ state: "failed" });
  }

  window.addEventListener("peerly-update-status", ({ detail }) => {
    if (!detail) return;
    revision++;
    show(detail);
  });
  button.addEventListener("click", () => {
    if (button.getAttribute("aria-disabled") === "true") return;
    manual = true;
    show({ state: "checking" });
    send("checkForUpdates");
  });
  globalThis.peerlyRerenderUpdates();
  footer.hidden = false;
  send("updateStatus");
}

initializeUpdates();

const WINDOW_DRAG_THRESHOLD = 3;
const WINDOW_NO_DRAG_SELECTOR = [
  "#wf-canvas-host",
  ".pwf-modal-backdrop",
  ".board-detail-title",
  ".board-detail-sub",
  ".board-event-content",
  "[data-no-drag]",
  "button",
  "a",
  "input",
  "textarea",
  "select",
  "option",
  "label",
  "summary",
  "code",
  "pre",
  "[contenteditable]",
  '[role="button"]',
  '[role="link"]',
  '[role="menuitem"]',
  '[role="tab"]',
  '[role="switch"]',
  '[role="checkbox"]',
  '[role="radio"]',
  '[role="alert"]',
  "[data-action]",
  "[data-grok-action]",
  "[data-grok-select]",
  "[data-feishu-action]",
  "[data-room-action]",
  "[data-room-member]",
  "[data-room-proj]",
  "[data-room-focus-member]",
  "[data-room-open-project]",
  "[data-room-tab]",
  "[data-room-owner]",
  "[data-board-action]",
  "[data-board-id]",
  "[data-board-seq]",
  "[data-board-session]",
  "[data-settings-tab]",
  "[data-set-lang]",
  "[data-no-drag]",
  ".mono",
  ".folder-path",
  ".room-invite-url",
  ".room-error-box",
  ".board-event-body",
  ".notification-error",
  ".grok-page-error",
  ".empty-error",
  ".room-popover",
  ".action-menu",
].join(",");

function isOnScrollbar(target, clientX, clientY) {
  for (let el = target; el && el.nodeType === 1; el = el.parentElement) {
    if (
      typeof el.getBoundingClientRect !== "function" ||
      typeof el.offsetWidth !== "number" ||
      typeof el.clientWidth !== "number"
    ) {
      continue;
    }
    const style = typeof getComputedStyle === "function" ? getComputedStyle(el) : null;
    const borderLeft = parseFloat(style?.borderLeftWidth) || 0;
    const borderRight = parseFloat(style?.borderRightWidth) || 0;
    const borderTop = parseFloat(style?.borderTopWidth) || 0;
    const borderBottom = parseFloat(style?.borderBottomWidth) || 0;
    const rect = el.getBoundingClientRect();
    const vBar = el.offsetWidth - el.clientWidth - borderLeft - borderRight;
    if (vBar > 0 && el.scrollHeight > el.clientHeight && clientX >= rect.left + borderLeft + el.clientWidth) {
      return true;
    }
    const hBar = el.offsetHeight - el.clientHeight - borderTop - borderBottom;
    if (hBar > 0 && el.scrollWidth > el.clientWidth && clientY >= rect.top + borderTop + el.clientHeight) {
      return true;
    }
  }
  return false;
}

function isWindowDragTarget(event) {
  if (
    !event ||
    event.defaultPrevented ||
    event.button !== 0 ||
    (event.detail && event.detail > 1) ||
    event.ctrlKey ||
    event.metaKey ||
    event.altKey ||
    event.shiftKey
  ) {
    return false;
  }
  const target = event.target?.nodeType === 1 ? event.target : event.target?.parentElement;
  if (!target || typeof target.closest !== "function") return false;
  if (target.closest(WINDOW_NO_DRAG_SELECTOR)) return false;
  if (isOnScrollbar(target, event.clientX, event.clientY)) return false;
  return true;
}

function initializeWindowDrag() {
  if (!nativeBridge) return;
  let pending = null;
  const cancel = () => {
    pending = null;
  };
  document.addEventListener("mousedown", (event) => {
    if (!isWindowDragTarget(event)) {
      cancel();
      return;
    }
    pending = { x: event.clientX, y: event.clientY };
    event.preventDefault();
    const active = document.activeElement;
    if (active && active !== document.body && typeof active.blur === "function") {
      active.blur();
    }
  });
  window.addEventListener("mousemove", (event) => {
    if (!pending) return;
    if ((event.buttons & 1) === 0) {
      cancel();
      return;
    }
    if (Math.hypot(event.clientX - pending.x, event.clientY - pending.y) < WINDOW_DRAG_THRESHOLD) {
      return;
    }
    cancel();
    void nativeBridge.postMessage({ op: "startDrag" }).catch(() => {});
  });
  window.addEventListener("mouseup", cancel);
  window.addEventListener("blur", cancel);
  window.addEventListener("dragstart", cancel);
  document.addEventListener("visibilitychange", cancel);
}

initializeWindowDrag();
grokProjects = mountGrokProjects({
  call,
  esc,
  toast,
  getLocalProjects: () => projects,
  confirm(title, description, label, action) {
    modal(
      title,
      `<p>${esc(description)}</p>`,
      `<button class="primary" type="submit">${esc(label)}</button>`,
    );
    confirmAction = async () => (await action()) !== false;
  },
  onEnter() {
    readForm();
    closeActionMenu();
    if (room?.active()) room.leave();
    if (typeof boards !== "undefined" && boards?.active()) boards.leave();
    hideLocalPanes();
    renderShell();
  },
  onLeave() {
    showPane(projectPane);
  },
  onReceiversChange() {
    room?.sync?.();
  },
});
const automations = mountAutomations({
  pane: $("#automations-content"),
  count: $("#automations-nav-sub"),
  openBoard: id => boards.enter(id),
  call, loadWorkflows, esc, t, toast,
});
let lastRoomHasTeam = false;
room = mountRoom({
  call,
  esc,
  toast,
  nativeBridge,
  getLocalProjects: () => projects,
  getGrokReceivers: () => grokProjects?.getReceivers?.() || [],
  confirm(title, description, label, action, danger = false) {
    modal(
      title,
      `<p>${esc(description)}</p>`,
      `<button class="primary${danger ? " danger" : ""}" type="submit">${esc(label)}</button>`,
    );
    confirmAction = async () => (await action()) !== false;
  },
  openModal(title, body, footer, onSubmit) {
    modal(title, body, footer);
    confirmAction = async () => {
      const form = $("#modal-form");
      return (await onSubmit(form)) !== false;
    };
  },
  closeModal,
  onEnter() {
    readForm();
    closeActionMenu();
    if (grokProjects?.active()) grokProjects.leave();
    if (typeof boards !== "undefined" && boards?.active()) boards.leave();
    hideLocalPanes();
    renderShell();
    $(".main").scrollTop = 0;
  },
  onOpenProject(path) {
    openProject(path);
  },
  onRegisterProject() {
    register();
  },
  onStateChange() {
    syncUnjoinedBanner();
    const hasTeam = Boolean(room?.hasTeam?.());
    if (hasTeam !== lastRoomHasTeam) {
      lastRoomHasTeam = hasTeam;
      void refreshHostAgents();
    }
  },
});
boards =
  typeof mountBoard === "function"
    ? mountBoard({
        call,
        uploadBoardImage,
        esc,
        toast,
        nativeBridge,
        getProjects: () => projects,
        loadWorkflows,
        getHostModels: () => hostAgentsReport?.models || {},
        getHostAgentsReport: () => hostAgentsReport,
        onHostAgentsUpdate(report) {
          hostAgentsReport = report;
          renderHostAgents();
        },
        onEnter() {
          readForm();
          closeActionMenu();
          if (grokProjects?.active()) grokProjects.leave();
          if (room?.active()) room.leave();
          hideLocalPanes();
          renderShell();
          $(".main").scrollTop = 0;
        },
        onLeave() {
          renderShell();
        },
      })
    : null;
function syncLanguageControls() {
  const isEn = Boolean(globalThis.peerlyI18n?.isEn());
  const zhBtn = $("#lang-zh");
  const enBtn = $("#lang-en");
  if (zhBtn) zhBtn.setAttribute("aria-pressed", String(!isEn));
  if (enBtn) enBtn.setAttribute("aria-pressed", String(isEn));
}

function rerenderForLanguage() {
  syncLanguageControls();
  if (loaded) {
    readForm();
    const editingDescription = Boolean(
      $("#description-editor") && !$("#description-editor").hidden,
    );
    const receptionOpen = Boolean(
      $("#reception-panel") && !$("#reception-panel").hidden,
    );
    render(false);
    if (editingDescription && $("#description-editor")?.hidden) {
      setDescriptionEditing(true);
    }
    if (receptionOpen && $("#reception-panel")?.hidden) {
      const toggle = $("#toggle-reception");
      const panel = $("#reception-panel");
      if (toggle && panel) setDisclosure(toggle, panel, true);
    }
    renderHostAgents();
    if (feishuView) renderNotifications(feishuView);
    else syncNotificationPlaceholder();
  } else {
    if (initialLoadState?.kind === "error") {
      renderInitialError(initialLoadState.message);
    } else if (initialLoadState?.kind === "reconnecting") {
      renderInitialReconnecting();
    }
    if (feishuView) renderNotifications(feishuView);
    else syncNotificationPlaceholder();
  }
  globalThis.peerlyRerenderUpdates?.();
}

globalThis.peerlyI18n?.onChange?.(rerenderForLanguage);
globalThis.peerlyI18n?.onChange?.(() => {
  if (workflowsPane.hidden) return;
  if (editingWorkflow && globalThis.PeerlyWorkflowCanvas) mountWorkflowCanvas();
  else if (editingWorkflow) renderWorkflows();
  else void openWorkflows();
});
syncLanguageControls();
syncNotificationPlaceholder();

async function setInterfaceLanguage(next) {
  if (!globalThis.peerlyI18n) return;
  const normalized = next === "en" ? "en" : "zh";
  if (globalThis.peerlyI18n.lang() === normalized) return;
  globalThis.peerlyI18n.setLang(normalized);
  void nativeBridge?.postMessage({ op: "setLanguage", language: normalized }).catch(() => {});
  if (!csrf) return;
  try {
    const res = await call("language", { language: normalized });
    if (res?.effective) {
      globalThis.peerlyI18n.setLang(res.effective);
      void nativeBridge?.postMessage({ op: "setLanguage", language: res.effective }).catch(() => {});
    }
    await Promise.all([
      refreshProjects().catch(() => {}),
      room?.refresh?.().catch(() => {}),
      typeof boards !== "undefined" ? boards?.refresh?.().catch(() => {}) : Promise.resolve(),
      refreshHostAgents().catch(() => {}),
      grokProjects?.refresh?.().catch(() => {}),
    ]);
  } catch (error) {
    toast(error.message, true);
  }
}

function syncExecutionModeControls() {
  for (const btn of document.querySelectorAll("[data-set-execution-mode]")) {
    const active = btn.dataset.setExecutionMode === globalExecutionMode;
    btn.setAttribute("aria-pressed", String(active));
    btn.classList.toggle("active", active);
  }
}

async function setGlobalExecutionMode(next) {
  const normalized = next === "review" ? "review" : "auto";
  if (globalExecutionMode === normalized) return;
  globalExecutionMode = normalized;
  syncExecutionModeControls();
  if (!csrf) return;
  try {
    const res = await call("execution_mode", { mode: normalized });
    if (res?.mode === "auto" || res?.mode === "review") {
      globalExecutionMode = res.mode;
      syncExecutionModeControls();
    }
  } catch (error) {
    toast(error.message, true);
  }
}

syncExecutionModeControls();
initialize();
