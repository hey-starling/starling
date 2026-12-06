"use strict";

const boardT = (zh, en) => (globalThis.peerlyI18n?.isEn() ? en : zh);
const BOARD_INACTIVE_MS = 24 * 60 * 60 * 1000;

function boardDefaultEsc(value) {
  return String(value ?? "")
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

function formatBoardRelativeTime(ms, now = Date.now()) {
  if (!ms || ms <= 0) return boardT("未知时间", "Unknown");
  const diffSec = Math.max(0, Math.floor((now - ms) / 1000));
  if (diffSec < 60) return boardT("刚刚", "Just now");
  const mins = Math.floor(diffSec / 60);
  if (mins < 60) return boardT(`${mins} 分钟前`, `${mins}m ago`);
  const hours = Math.floor(mins / 60);
  if (hours < 24) return boardT(`${hours} 小时前`, `${hours}h ago`);
  const days = Math.floor(hours / 24);
  if (days === 1) return boardT("昨天", "Yesterday");
  return boardT(`${days} 天前`, `${days}d ago`);
}

function formatBoardTimestamp(ms, now = Date.now()) {
  if (!ms || ms <= 0) return "";
  try {
    const d = new Date(ms);
    const hh = String(d.getHours()).padStart(2, "0");
    const mm = String(d.getMinutes()).padStart(2, "0");
    const mo = d.getMonth() + 1;
    const da = d.getDate();
    if (globalThis.peerlyI18n?.isEn()) {
      const months = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
      return `${months[d.getMonth()]} ${da}, ${hh}:${mm}`;
    }
    return `${mo}月${da}日 ${hh}:${mm}`;
  } catch {
    return formatBoardRelativeTime(ms, now);
  }
}

function boardAuthorInitial(author) {
  const raw = String(author || "").trim();
  if (!raw) return "·";
  const head = raw.includes("/") ? raw.slice(0, raw.indexOf("/")) : raw;
  const person = head.split("@")[0].replace(/^@+/, "").trim() || raw;
  return person.slice(0, 1).toUpperCase();
}

function formatBoardAuthor(authorAddr, tasks = []) {
  const raw = String(authorAddr || "").trim();
  if (!raw) return "";
  const slashIdx = raw.indexOf("/");
  const person = (slashIdx >= 0 ? raw.slice(0, slashIdx) : raw).split("@")[0].trim();
  const tail = slashIdx >= 0 ? raw.slice(slashIdx + 1).toLowerCase() : "";
  let host = "";
  const matchedTask = Array.isArray(tasks)
    ? tasks.find((t) => t && t.assignee === raw && t.agent)
    : null;
  const agentKey = String(matchedTask?.agent || "").toLowerCase();
  if (agentKey === "codex" || /(?:^|[-_])codex(?:[-_]|$)/.test(tail)) {
    host = "Codex";
  } else if (
    agentKey === "claude" ||
    agentKey === "claude-code" ||
    /(?:^|[-_])claude(?:[-_]|$)/.test(tail)
  ) {
    host = "Claude Code";
  } else if (agentKey === "agy" || /(?:^|[-_])agy(?:[-_]|$)/.test(tail)) {
    host = "AGY";
  } else if (agentKey === "cursor" || /(?:^|[-_])cursor(?:[-_]|$)/.test(tail)) {
    host = "Cursor";
  } else if (tail === "terminal") {
    host = boardT("终端", "Terminal");
  }
  if (person && host) return `${person} · ${host}`;
  return person || host || raw;
}

function renderTaskStateIcon(state) {
  switch (String(state || "queued").toLowerCase()) {
    case "done":
      return '<svg class="board-status-icon" viewBox="0 0 16 16" aria-hidden="true"><circle cx="8" cy="8" r="6.25" fill="none" stroke="currentColor" stroke-width="1.4"/><path d="m5.3 8.1 1.8 1.8 3.6-3.7" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/></svg>';
    case "active":
      return '<svg class="board-status-icon" viewBox="0 0 16 16" aria-hidden="true"><circle cx="8" cy="8" r="6.25" fill="none" stroke="currentColor" stroke-width="1.4" opacity="0.3"/><path d="M8 1.75A6.25 6.25 0 0 1 14.25 8" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"/><circle cx="8" cy="8" r="2.2" fill="currentColor"/></svg>';
    case "review":
      return '<svg class="board-status-icon" viewBox="0 0 16 16" aria-hidden="true"><circle cx="8" cy="8" r="6.25" fill="none" stroke="currentColor" stroke-width="1.4" stroke-dasharray="2.4 2.1"/><circle cx="8" cy="8" r="2" fill="currentColor"/></svg>';
    case "blocked":
      return '<svg class="board-status-icon" viewBox="0 0 16 16" aria-hidden="true"><circle cx="8" cy="8" r="6.25" fill="none" stroke="currentColor" stroke-width="1.4"/><path d="M8 4.8v3.7" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/><circle cx="8" cy="11.1" r="0.85" fill="currentColor"/></svg>';
    default:
      return '<svg class="board-status-icon" viewBox="0 0 16 16" aria-hidden="true"><circle cx="8" cy="8" r="6.25" fill="none" stroke="currentColor" stroke-width="1.4" stroke-dasharray="2.4 2.2"/></svg>';
  }
}

function formatTaskStateLabel(state) {
  switch (String(state || "").toLowerCase()) {
    case "queued":
      return boardT("待处理", "Queued");
    case "active":
      return boardT("进行中", "Active");
    case "review":
      return boardT("待验收", "Review");
    case "blocked":
      return boardT("阻塞", "Blocked");
    case "done":
      return boardT("已完成", "Done");
    default:
      return String(state || "");
  }
}

function formatEventStageOrKindLabel(ev, tasks = []) {
  const kind = String(ev?.kind || "").toLowerCase();
  if (kind === "board_meta") return boardT("看板信息", "Board info");
  if (kind === "archive") return boardT("归档变更", "Archive");
  const ctrl = ev?.control;
  const taskId = ctrl && typeof ctrl === "object" ? String(ctrl.task_id || "").trim() : "";
  if (taskId) {
    const matched = Array.isArray(tasks) ? tasks.find((t) => t && t.task_id === taskId) : null;
    const title = (matched?.title || ctrl.title || "").trim();
    if (title) return title;
  }
  return "";
}

function formatPendingStatusLabel(status) {
  switch (String(status || "").toLowerCase()) {
    case "inbox":
      return boardT("收件箱待处理", "Inbox pending");
    case "held":
      return boardT("待批准消息", "Held message");
    case "held_by_host":
      return boardT("宿主暂扣消息", "Host-held message");
    case "ask":
    case "ask_user":
      return boardT("等待你的决定", "Needs your decision");
    default:
      return boardT("待处理事项", "Pending item");
  }
}

function groupBoards(items, now = Date.now()) {
  const list = Array.isArray(items) ? items : [];
  const active = [];
  const inactive = [];
  const archived = [];
  for (const board of list) {
    if (!board) continue;
    if (board.state === "archived") {
      archived.push(board);
      continue;
    }
    const updatedAt = Number(board.updated_at || board.created_at || 0);
    const isInactive =
      typeof board.inactive === "boolean"
        ? board.inactive
        : updatedAt > 0 && now - updatedAt >= BOARD_INACTIVE_MS;
    if (isInactive) {
      inactive.push(board);
    } else {
      active.push(board);
    }
  }
  const byUpdatedDesc = (a, b) =>
    Number(b.updated_at || b.created_at || 0) -
    Number(a.updated_at || a.created_at || 0);
  active.sort(byUpdatedDesc);
  inactive.sort(byUpdatedDesc);
  archived.sort(byUpdatedDesc);
  return { active, inactive, archived };
}

function computeBoardProgress(board, tasks) {
  if (Array.isArray(tasks)) {
    const total = tasks.length;
    const done = tasks.filter((t) => t && t.state === "done").length;
    return {
      done,
      total,
      pct: total > 0 ? Math.round((done / total) * 100) : 0,
    };
  }
  const done = Number(board?.done_tasks ?? 0);
  const total = Number(board?.total_tasks ?? 0);
  return {
    done,
    total,
    pct: total > 0 ? Math.round((done / total) * 100) : 0,
  };
}

function taskOpenUrl(task) {
  if (!task?.can_open) return null;
  if (task.open_message_id) {
    return `starling://messages/${encodeURIComponent(task.open_message_id)}`;
  }
  if (task.agent === "codex" && task.host_session_id) {
    return `codex://threads/${encodeURIComponent(task.host_session_id)}`;
  }
  return null;
}

function pendingItemOpenUrl(item) {
  const messageId = item?.action?.message_id;
  if (!messageId) return null;
  return `starling://messages/${encodeURIComponent(messageId)}`;
}

function renderSeqBody(text, esc = boardDefaultEsc) {
  const codeTokens = [];
  const raw = String(text ?? "").replace(/`([^`\n]+)`/g, (_, code) => {
    const idx = codeTokens.length;
    codeTokens.push(`<code class="board-inline-code">${esc(code)}</code>`);
    return `\u0000CODE${idx}\u0000`;
  });
  let html = esc(raw);
  html = html.replace(/\*\*([^*\n]+)\*\*/g, "<strong>$1</strong>");
  html = html.replace(/(^|[\s(（[【,，。:：;；])\*([^*\n]+)\*(?=[\s)）\]】,，。:：;；!?！？]|$)/g, "$1<em>$2</em>");
  html = html.replace(
    /(^|[\s(（[【,，。:：;；>])#(\d+)\b/g,
    '$1<button type="button" class="board-seq-ref" data-board-seq="$2">#$2</button>',
  );
  return html.replace(/\u0000CODE(\d+)\u0000/g, (_, i) => codeTokens[Number(i)] || "");
}

function renderBoardMarkdown(text, esc = boardDefaultEsc) {
  const lines = String(text ?? "").replace(/\r\n?/g, "\n").split("\n");
  const blocks = [];
  let i = 0;

  while (i < lines.length) {
    const line = lines[i];
    if (!line.trim()) {
      i++;
      continue;
    }
    if (/^\s*```/.test(line)) {
      const codeLines = [];
      i++;
      while (i < lines.length && !/^\s*```/.test(lines[i])) {
        codeLines.push(lines[i]);
        i++;
      }
      if (i < lines.length) i++;
      blocks.push(`<pre class="board-md-pre"><code>${esc(codeLines.join("\n"))}</code></pre>`);
      continue;
    }
    const headingMatch = line.match(/^\s{0,3}#{1,3}\s+(.+)$/);
    if (headingMatch) {
      blocks.push(`<div class="board-md-heading">${renderSeqBody(headingMatch[1].trim(), esc)}</div>`);
      i++;
      continue;
    }
    if (/^\s*(?:---+|\*\*\*+)\s*$/.test(line)) {
      blocks.push(`<hr class="board-md-hr">`);
      i++;
      continue;
    }
    if (/^\s*>\s?/.test(line)) {
      const quoteLines = [];
      while (i < lines.length && /^\s*>\s?/.test(lines[i])) {
        quoteLines.push(lines[i].replace(/^\s*>\s?/, ""));
        i++;
      }
      blocks.push(
        `<blockquote class="board-md-quote">${quoteLines.map((l) => renderSeqBody(l, esc)).join("<br>")}</blockquote>`,
      );
      continue;
    }
    if (/^\s*[-*]\s+/.test(line)) {
      const items = [];
      while (i < lines.length && /^\s*[-*]\s+/.test(lines[i])) {
        items.push(`<li>${renderSeqBody(lines[i].replace(/^\s*[-*]\s+/, ""), esc)}</li>`);
        i++;
      }
      blocks.push(`<ul class="board-md-list">${items.join("")}</ul>`);
      continue;
    }
    if (/^\s*\d+\.\s+/.test(line)) {
      const items = [];
      while (i < lines.length && /^\s*\d+\.\s+/.test(lines[i])) {
        items.push(`<li>${renderSeqBody(lines[i].replace(/^\s*\d+\.\s+/, ""), esc)}</li>`);
        i++;
      }
      blocks.push(`<ol class="board-md-list">${items.join("")}</ol>`);
      continue;
    }
    const paraLines = [];
    while (
      i < lines.length &&
      lines[i].trim() &&
      !/^\s*```/.test(lines[i]) &&
      !/^\s{0,3}#{1,3}\s+/.test(lines[i]) &&
      !/^\s*(?:---+|\*\*\*+)\s*$/.test(lines[i]) &&
      !/^\s*>\s?/.test(lines[i]) &&
      !/^\s*[-*]\s+/.test(lines[i]) &&
      !/^\s*\d+\.\s+/.test(lines[i])
    ) {
      paraLines.push(renderSeqBody(lines[i], esc));
      i++;
    }
    blocks.push(`<p class="board-md-p">${paraLines.join("<br>")}</p>`);
  }

  return blocks.join("");
}

function renderBoardSummaryRow(board, esc, now) {
  const { done, total } = computeBoardProgress(board);
  const updatedText = formatBoardRelativeTime(
    Number(board.updated_at || board.created_at || 0),
    now,
  );
  const progressText =
    total > 0 ? `${done}/${total}` : boardT("无任务", "No tasks");
  const pendingCount = Number(board.pending_count || 0);
  const flags = [];
  if (board.auth_error) {
    flags.push(
      `<span class="board-row-flag is-warn" data-board-flag="auth-error">${esc(boardT("认证异常", "Auth error"))}</span>`,
    );
  }
  if (board.stalled) {
    flags.push(
      `<span class="board-row-flag is-warn">${esc(boardT("可能停滞", "Stalled"))}</span>`,
    );
  }
  if (pendingCount > 0) {
    flags.push(
      `<span class="board-row-flag">${esc(boardT(`${pendingCount} 项待处理`, `${pendingCount} pending`))}</span>`,
    );
  }
  const flagHtml = flags.length
    ? `<span class="board-row-flags">${flags.join('<span class="board-dot-sep">·</span>')}</span>`
    : "";
  return `
    <button type="button" class="board-row" data-board-id="${esc(board.board_id)}">
      <span class="board-row-main">
        <span class="board-row-title-line">
          <span class="board-row-title">${esc(board.title || board.board_id)}</span>
          ${flagHtml}
        </span>
        ${board.goal ? `<span class="board-row-goal">${esc(board.goal)}</span>` : ""}
      </span>
      <span class="board-row-meta">
        <span class="board-row-progress">${esc(progressText)}</span>
        <span>${esc(updatedText)}</span>
      </span>
    </button>
  `;
}

function boardAgentLabel(agent) {
  switch (String(agent || "inherit").toLowerCase()) {
    case "codex":
      return "Codex";
    case "claude":
    case "claude-code":
      return "Claude Code";
    case "agy":
      return "AGY";
    case "cursor":
      return "Cursor";
    case "auto":
      return boardT("自动", "Auto");
    default:
      return boardT("跟随项目", "Project default");
  }
}

const BOARD_HOSTS = [
  { id: "inherit", zh: "跟随项目", en: "Project default", short: "默" },
  { id: "agy", zh: "AGY", en: "AGY", short: "AGY" },
  { id: "claude", zh: "Claude Code", en: "Claude Code", short: "CC" },
  { id: "codex", zh: "Codex", en: "Codex", short: "CDX" },
  { id: "cursor", zh: "Cursor", en: "Cursor", short: "CSR" },
];
const BOARD_FALLBACK_MODELS = {
  inherit: [],
  agy: [],
  claude: [
    { id: "claude-opus-5-5", label: "Claude Opus 5.5" },
    { id: "claude-sonnet-5-5", label: "Claude Sonnet 5.5" },
  ],
  codex: [
    { id: "gpt-5.4", label: "GPT-5.4" },
    { id: "gpt-5.4-mini", label: "GPT-5.4 Mini" },
  ],
  cursor: [
    { id: "auto", label: "Auto" },
    { id: "claude-4-sonnet", label: "Claude 4 Sonnet" },
    { id: "claude-4-opus", label: "Claude 4 Opus" },
    { id: "gpt-5", label: "GPT-5" },
  ],
};

function boardModelOptions(agent, hostModels) {
  const key = String(agent || "inherit").toLowerCase();
  const norm = key === "claude-code" ? "claude" : key;
  const live = hostModels?.[norm];
  if (Array.isArray(live) && live.length) return live;
  return BOARD_FALLBACK_MODELS[norm] || [];
}

function boardHostInfo(agent) {
  const key = String(agent || "inherit").toLowerCase();
  const norm = key === "claude-code" ? "claude" : key;
  return BOARD_HOSTS.find((h) => h.id === norm) || BOARD_HOSTS[0];
}

function parseWorkflowBlocks(rawLayout) {
  if (!rawLayout) return null;
  let parsed = rawLayout;
  if (typeof rawLayout === "string") {
    try {
      parsed = JSON.parse(rawLayout);
    } catch {
      return null;
    }
  }
  return Array.isArray(parsed?.blocks) && parsed.blocks.length ? parsed.blocks : null;
}

function renderBoardDropdown({ id, value, options, openId, pickAction, extraAttrs = "", esc }) {
  const isOpen = openId === id;
  const active = options.find((o) => o.value === value) || options[0] || { value: "", label: "" };
  const menuHtml = isOpen
    ? `<div class="board-dd-menu" role="listbox">
        ${options
          .map((o) => {
            const selected = o.value === active.value;
            return `<button type="button" class="board-dd-opt${selected ? " is-selected" : ""}" role="option" aria-selected="${selected ? "true" : "false"}" data-board-action="${pickAction}" data-val="${esc(o.value)}"${extraAttrs}>
              <span>${esc(o.label)}</span>
              ${selected ? `<span class="board-dd-check" aria-hidden="true">✓</span>` : ""}
            </button>`;
          })
          .join("")}
      </div>`
    : "";
  return `
    <div class="board-dd${isOpen ? " is-open" : ""}" data-board-dd="${esc(id)}">
      <button type="button" class="board-dd-trigger" data-board-action="toggle-dd" data-dd-id="${esc(id)}" aria-expanded="${isOpen ? "true" : "false"}">
        <span class="board-dd-val">${esc(active.label)}</span>
        <span class="board-dd-caret" aria-hidden="true">▾</span>
      </button>
      ${menuHtml}
    </div>
  `;
}

function renderBoardCreatePanelHtml(createForm, projects, esc, hostModels = {}) {
  const list = Array.isArray(projects) ? projects.filter((p) => p && p.name !== "-no-project") : [];
  if (!list.length) {
    return `
      <div class="board-create-card" data-board-create="1">
        <div class="board-empty-sub">${esc(boardT("请先在左侧「本机项目」注册至少一个项目，再从工作流新建任务。", "Register at least one local project first to start a workflow task."))}</div>
      </div>
    `;
  }
  const chosenProject =
    list.find((p) => (p.name || p.path) === createForm.project) || list[0];
  const projectKey = chosenProject.name || chosenProject.path;
  const workflows = Array.isArray(chosenProject.workflows) ? chosenProject.workflows : [];
  const stages = Array.isArray(createForm.stages) && createForm.stages.length
    ? createForm.stages
    : [
        {
          name: boardT("执行", "Execute"),
          agent: "inherit",
          model: "",
          instructions: "",
          confirm_before_next: false,
        },
      ];
  const sel =
    typeof createForm.selectedStage === "number" && createForm.selectedStage >= 0 && createForm.selectedStage < stages.length
      ? createForm.selectedStage
      : null;

  const openDd = createForm.openDd || null;

  const projectOpts = list.map((p) => {
    const val = p.name || p.path;
    return { value: val, label: val };
  });

  const wfOpts = workflows.length
    ? workflows.map((w) => ({ value: w.id, label: w.name }))
    : [{ value: "", label: boardT("默认单阶段（未配置工作流）", "Default single stage (no workflow configured)") }];

  const chosenWorkflow = workflows.find((w) => w.id === createForm.workflowId) || null;
  const blocks = parseWorkflowBlocks(createForm.layout ?? chosenWorkflow?.layout);
  const blockStageCount = blocks
    ? blocks.reduce(
        (acc, b) =>
          acc + (b?.type === "loop" ? (Array.isArray(b.stages) ? b.stages.length : 0) : 1),
        0,
      )
    : 0;
  const hasStructuredBlocks =
    Boolean(blocks) &&
    blockStageCount === stages.length &&
    blocks.some((b) => b?.type === "loop" || b?.type === "branch");

  const renderStageNode = (s, i, extraBadgeHtml = "") => {
    const active = sel === i;
    const h = boardHostInfo(s.agent);
    const sub = s.model ? s.model : boardT(h.zh, h.en);
    return `
      <button type="button" class="wf-node${active ? " is-active" : ""}" data-board-action="create-select-stage" data-stage-index="${i}">
        <span class="wf-circle">
          <span>${esc(h.short)}</span>
          <span class="wf-circle-idx">${i + 1}</span>
        </span>
        <span class="wf-node-name">${esc(s.name || boardT(`阶段 ${i + 1}`, `Stage ${i + 1}`))}</span>
        <span class="wf-node-sub">${esc(sub)}</span>
        ${extraBadgeHtml}
      </button>
    `;
  };

  const renderConn = (confirmNext) => `
    <div class="wf-conn" aria-hidden="true">
      <div class="wf-conn-line"><span></span><i>›</i></div>
      ${confirmNext ? `<span class="wf-conn-tag">${esc(boardT("需确认", "Confirm"))}</span>` : ""}
    </div>
  `;

  let pipeHtml = "";
  if (hasStructuredBlocks) {
    let stageIdx = 0;
    pipeHtml = blocks
      .map((block, bIdx) => {
        let blockHtml = "";
        let lastConfirm = false;
        if (block.type === "loop") {
          const innerCount = Array.isArray(block.stages) ? block.stages.length : 0;
          const innerParts = [];
          for (let k = 0; k < innerCount; k += 1) {
            const i = stageIdx;
            stageIdx += 1;
            const st = stages[i];
            innerParts.push(renderStageNode(st, i));
            if (k < innerCount - 1) {
              innerParts.push(renderConn(st?.confirm_before_next));
            }
            lastConfirm = Boolean(st?.confirm_before_next);
          }
          const maxR = Math.max(1, Number(block.maxRounds || 3));
          const loopName = (block.name || boardT("循环", "Loop")).trim();
          blockHtml = `
            <div class="wf-loop-box" data-wf-loop="1">
              <div class="wf-loop-head">
                <span class="wf-loop-title">↻ ${esc(loopName)}</span>
                <span class="wf-loop-meta">${esc(boardT(`最多 ${maxR} 轮`, `max ${maxR}x`))}</span>
              </div>
              <div class="wf-loop-body">${innerParts.join("")}</div>
            </div>
          `;
        } else if (block.type === "branch") {
          const i = stageIdx;
          stageIdx += 1;
          const st = stages[i];
          const branchCount = (Array.isArray(block.branches) ? block.branches.length : 0) + 1;
          const pill = `<span class="wf-branch-pill" data-wf-branch="1">⑂ ${esc(boardT(`${branchCount} 路分叉`, `${branchCount} branches`))}</span>`;
          blockHtml = renderStageNode(st, i, pill);
          lastConfirm = Boolean(st?.confirm_before_next);
        } else {
          const i = stageIdx;
          stageIdx += 1;
          const st = stages[i];
          blockHtml = renderStageNode(st, i);
          lastConfirm = Boolean(st?.confirm_before_next);
        }
        const conn = bIdx < blocks.length - 1 ? renderConn(lastConfirm) : "";
        return `${blockHtml}${conn}`;
      })
      .join("");
  } else {
    pipeHtml = stages
      .map((s, i) => {
        const conn = i < stages.length - 1 ? renderConn(s.confirm_before_next) : "";
        return `${renderStageNode(s, i)}${conn}`;
      })
      .join("");
  }

  let inspectorHtml = "";
  if (sel != null) {
    const s = stages[sel];
    const modelOpts = boardModelOptions(s.agent || "inherit", hostModels);
    const curModel = (s.model || "").trim();
    const isCustomModel =
      Boolean(createForm.customModel) || (Boolean(curModel) && !modelOpts.some((m) => m.id === curModel));
    const selectVal = isCustomModel ? "__custom__" : curModel;
    inspectorHtml = `
      <div class="wf-inspector">
        <div class="wf-inspector-head">
          <span class="wf-inspector-idx">Agent ${sel + 1} · ${esc(s.name || "")}</span>
          <button type="button" class="wf-link-btn" data-board-action="create-close-stage">${esc(boardT("收起", "Done"))}</button>
        </div>
        <div class="wf-inspector-grid">
          <span class="wf-field-label">${esc(boardT("宿主", "Host"))}</span>
          <div class="wf-seg">
            ${BOARD_HOSTS.map(
              (h) =>
                `<button type="button" class="wf-seg-btn${(s.agent || "inherit") === h.id ? " is-active" : ""}" data-board-action="create-set-host" data-stage-index="${sel}" data-val="${h.id}">${esc(boardT(h.zh, h.en))}</button>`,
            ).join("")}
          </div>
          <span class="wf-field-label">${esc(boardT("模型", "Model"))}</span>
          <div class="wf-model-row">
            ${renderBoardDropdown({
              id: `stage-model-${sel}`,
              value: selectVal,
              openId: openDd,
              pickAction: "create-pick-model",
              extraAttrs: ` data-stage-index="${sel}"`,
              esc,
              options: [
                { value: "", label: boardT("跟随宿主默认", "Host default") },
                ...modelOpts.map((m) => ({ value: m.id, label: m.label || m.id })),
                { value: "__custom__", label: boardT("自定义模型…", "Custom model…") },
              ],
            })}
            ${
              isCustomModel
                ? `<input type="text" class="wf-model-input" data-stage-field="model" data-stage-index="${sel}" value="${esc(s.model || "")}" placeholder="${esc(boardT("输入模型 ID…", "Enter model ID…"))}">`
                : ""
            }
          </div>
          <span class="wf-field-label">${esc(boardT("交接", "Handoff"))}</span>
          <div class="wf-seg">
            <button type="button" class="wf-seg-btn${!s.confirm_before_next ? " is-active" : ""}" data-board-action="create-set-confirm" data-stage-index="${sel}" data-val="0">${esc(boardT("自动下一步", "Auto next"))}</button>
            <button type="button" class="wf-seg-btn${s.confirm_before_next ? " is-active" : ""}" data-board-action="create-set-confirm" data-stage-index="${sel}" data-val="1">${esc(boardT("等我确认", "Confirm first"))}</button>
          </div>
        </div>
      </div>
    `;
  }

  return `
    <div class="board-create-card" data-board-create="1">
      <div class="board-create-row">
        <div class="board-create-field">
          <span>${esc(boardT("项目", "Project"))}</span>
          ${renderBoardDropdown({
            id: "create-project",
            value: projectKey,
            options: projectOpts,
            openId: openDd,
            pickAction: "create-pick-project",
            esc,
          })}
        </div>
        <div class="board-create-field">
          <span>${esc(boardT("工作流", "Workflow"))}</span>
          ${renderBoardDropdown({
            id: "create-workflow",
            value: createForm.workflowId || "",
            options: wfOpts,
            openId: openDd,
            pickAction: "create-pick-workflow",
            esc,
          })}
        </div>
      </div>
      <div class="wf-pipe${hasStructuredBlocks ? " is-structured" : ""}">${pipeHtml}</div>
      ${inspectorHtml}
      <div class="board-create-row">
        <label class="board-create-field">
          <span>${esc(boardT("任务标题", "Task title"))}</span>
          <input type="text" data-create-field="title" value="${esc(createForm.title || "")}" placeholder="${esc(boardT("例如：给飞书卡片加上超时提示", "e.g. Add timeout hint to Feishu card"))}">
        </label>
      </div>
      <div class="board-create-row">
        <label class="board-create-field">
          <span>${esc(boardT("需求说明（可选）", "Goal / notes (optional)"))}</span>
          <input type="text" data-create-field="goal" value="${esc(createForm.goal || "")}" placeholder="${esc(boardT("补充背景、范围或验收点", "Context, scope, or acceptance notes"))}">
        </label>
      </div>
      <div class="board-create-actions">
        <button type="button" class="secondary" data-board-action="toggle-create">${esc(boardT("取消", "Cancel"))}</button>
        <button type="button" class="primary" data-board-action="submit-create"${createForm.busy ? " disabled" : ""}>${esc(createForm.busy ? boardT("正在启动…", "Starting…") : boardT("开始运行", "Start"))}</button>
      </div>
    </div>
  `;
}

function renderBoardListHtml(
  items,
  { showArchived = false, loading = false, error = "", creating = false, createForm = null, projects = [], hostModels = {} } = {},
  esc = boardDefaultEsc,
  now = Date.now(),
) {
  const groups = groupBoards(items, now);
  const hasVisible = groups.active.length > 0 || groups.inactive.length > 0;
  const archivedCount = groups.archived.length;

  let body = "";
  if (error) {
    body += `<div class="board-banners"><div class="board-banner board-banner-stall"><div class="board-banner-copy"><span class="board-banner-title">${esc(error)}</span></div></div></div>`;
  }
  if (loading && !items.length) {
    body += `<div class="board-empty">${esc(boardT("正在读取看板…", "Loading boards…"))}</div>`;
  } else if (!hasVisible && (!showArchived || !archivedCount)) {
    body += `
      <div class="board-empty">
        <div>${esc(boardT("当前还没有协作黑板", "No boards yet"))}</div>
        <div class="board-empty-sub">${esc(boardT("Agent 通过 board 工具创建协作黑板后，会在这里实时展示进度与讨论记录。", "When agents create a board via the board tool, tasks and #seq posts appear here."))}</div>
      </div>
    `;
  } else {
    if (groups.active.length > 0) {
      body += `
        <section class="board-group" data-board-group="active">
          <div class="board-group-head">
            <h2 class="board-group-title">${esc(boardT("活跃", "Active"))}</h2>
            <span class="board-group-count">${groups.active.length}</span>
          </div>
          <div class="board-rows">
            ${groups.active.map((b) => renderBoardSummaryRow(b, esc, now)).join("")}
          </div>
        </section>
      `;
    }
    if (groups.inactive.length > 0) {
      body += `
        <section class="board-group" data-board-group="inactive">
          <div class="board-group-head">
            <h2 class="board-group-title">${esc(boardT("沉寂（超过 24 小时无更新）", "Inactive (24h+ quiet)"))}</h2>
            <span class="board-group-count">${groups.inactive.length}</span>
          </div>
          <div class="board-rows">
            ${groups.inactive.map((b) => renderBoardSummaryRow(b, esc, now)).join("")}
          </div>
        </section>
      `;
    }
  }

  const archivedToggleLabel = showArchived
    ? boardT(
        archivedCount ? `隐藏已归档（${archivedCount}）` : "隐藏已归档",
        archivedCount ? `Hide archived (${archivedCount})` : "Hide archived",
      )
    : boardT(
        archivedCount ? `查看已归档（${archivedCount}）` : "查看已归档",
        archivedCount ? `Show archived (${archivedCount})` : "Show archived",
      );

  body += `
    <div class="board-archived-toggle">
      <button type="button" class="board-archived-toggle-btn" data-board-action="toggle-archived" aria-expanded="${showArchived ? "true" : "false"}">
        ${esc(archivedToggleLabel)}
      </button>
    </div>
  `;

  if (showArchived) {
    if (archivedCount > 0) {
      body += `
        <section class="board-group" data-board-group="archived">
          <div class="board-group-head">
            <h2 class="board-group-title">${esc(boardT("已归档", "Archived"))}</h2>
            <span class="board-group-count">${archivedCount}</span>
          </div>
          <div class="board-rows">
            ${groups.archived.map((b) => renderBoardSummaryRow(b, esc, now)).join("")}
          </div>
        </section>
      `;
    } else {
      body += `<div class="board-empty-sub">${esc(boardT("暂无已归档的看板", "No archived boards"))}</div>`;
    }
  }

  const createPanelHtml =
    creating && createForm ? renderBoardCreatePanelHtml(createForm, projects, esc, hostModels) : "";

  return `
    <header class="board-list-header">
      <div>
        <h1>${esc(boardT("看板", "Boards"))}</h1>
        <p class="board-list-sub">${esc(boardT("查看与发起多 Agent 协作任务与黑板记录", "Start and track multi-agent workflow boards and #seq timelines"))}</p>
      </div>
      <div class="board-header-actions">
        <button type="button" class="primary" data-board-action="toggle-create">${esc(creating ? boardT("收起", "Close") : boardT("新建任务", "New task"))}</button>
        <button type="button" class="secondary" data-board-action="refresh">${esc(boardT("刷新", "Refresh"))}</button>
      </div>
    </header>
    ${createPanelHtml}
    ${body}
  `;
}

function renderTaskRowHtml(task, esc, inlineActionsHtml = "") {
  const state = String(task.state || "queued").toLowerCase();
  const safeState = ["queued", "active", "review", "blocked", "done"].includes(state)
    ? state
    : "queued";
  const assignee = task.assignee || task.note || boardT("未指派", "Unassigned");
  const doing = task.doing || task.session_title || "";
  const liveError = task.error || "";
  const conflicts = Array.isArray(task.conflict_with)
    ? task.conflict_with.filter(Boolean)
    : [];
  const conflictText = conflicts.length
    ? boardT(
        `同目录冲突：${conflicts.join("、")}`,
        `Same-cwd conflict: ${conflicts.join(", ")}`,
      )
    : "";

  const openUrl = taskOpenUrl(task);
  const canOpen = Boolean(openUrl);
  const agent = String(task.agent || "").toLowerCase();
  const openLabel =
    agent === "codex"
      ? boardT("打开 Codex", "Open Codex")
      : agent === "claude" || agent === "claude-code"
        ? boardT("打开 CC", "Open CC")
        : agent === "agy"
          ? boardT("打开 AGY", "Open AGY")
          : agent === "cursor"
            ? boardT("打开 Cursor", "Open Cursor")
            : boardT("打开会话", "Open session");
  const unavailableReason = task.open_unavailable_reason || "";

  const isCompactState = safeState === "done" || safeState === "queued";
  const rowClasses = [
    "board-task-row",
    canOpen ? "is-clickable" : "",
    safeState === "done" ? "is-done" : "",
  ]
    .filter(Boolean)
    .join(" ");
  const rowAttrs = canOpen
    ? ` class="${rowClasses}" data-board-session="${esc(task.task_id)}"`
    : ` class="${rowClasses}"`;

  // Done / queued tasks stay on 1 line; active / blocked / review show at most 1 concise truncated line.
  // Never stack note on top of live doing or error (the full note lives in the #seq timeline below).
  const detailParts = [];
  if (!isCompactState) {
    if (liveError) {
      detailParts.push(`<span class="board-inline-error">${esc(liveError)}</span>`);
    }
    if (safeState === "active" && doing) {
      detailParts.push(`<span class="board-task-doing">${esc(doing)}</span>`);
    }
    if (conflictText) {
      detailParts.push(
        `<span class="board-inline-warn" data-board-conflict="1">${esc(conflictText)}</span>`,
      );
    }
    if (!detailParts.length && task.note && task.note !== assignee) {
      detailParts.push(`<span class="board-task-note">${renderSeqBody(task.note, esc)}</span>`);
    }
  } else if (conflictText) {
    detailParts.push(
      `<span class="board-inline-warn" data-board-conflict="1">${esc(conflictText)}</span>`,
    );
  }

  const stateLabel = formatTaskStateLabel(state);

  return `
    <div${rowAttrs} data-task-id="${esc(task.task_id)}">
      <div class="board-task-left">
        <span class="board-status board-status-${safeState}" title="${esc(stateLabel)}" aria-label="${esc(stateLabel)}">
          ${renderTaskStateIcon(safeState)}
        </span>
        <div class="board-task-line">
          <span class="board-task-title">${esc(task.title || task.task_id)}</span>
          <span class="board-task-assignee">${esc(assignee)}</span>
          ${detailParts.length ? `<span class="board-task-detail">${detailParts.join('<span class="board-dot-sep">·</span>')}</span>` : ""}
        </div>
      </div>
      <div class="board-task-right">
        ${inlineActionsHtml}
        ${
          canOpen
            ? `<button type="button" class="board-open-btn" data-board-action="open-session" data-task-id="${esc(task.task_id)}">${esc(openLabel)}</button>`
            : !isCompactState && unavailableReason
              ? `<span class="board-open-reason">${esc(unavailableReason)}</span>`
              : ""
        }
      </div>
    </div>
  `;
}

function detectCodexSandboxNetworkBlock(detail, hostAgentsReport = null) {
  if (!detail || hostAgentsReport?.codex_sandbox_network === true) return null;
  const board = detail.board || detail;
  if (board?.state === "archived") return null;
  const tasks = Array.isArray(detail.tasks) ? detail.tasks : [];
  const events = Array.isArray(detail.events) ? detail.events : [];
  const netRe =
    /(无法解析|无法连接|访问限制|沙箱.*(?:网络|联网|github|dns|推送|push)|could not resolve host|temporary failure in name resolution|failed to connect|network is unreachable|github\.com|api\.github\.com)/i;

  for (let i = tasks.length - 1; i >= 0; i -= 1) {
    const t = tasks[i];
    if (!t || String(t.state || "").toLowerCase() !== "blocked") continue;
    const isCodex =
      String(t.agent || "").toLowerCase() === "codex" ||
      /\bcodex\b/i.test(String(t.note || "")) ||
      /\bcodex\b/i.test(String(t.assignee || ""));
    if (!isCodex) continue;
    const latestEv = [...events]
      .reverse()
      .find(
        (ev) =>
          ev &&
          ((t.assignee && ev.author_addr === t.assignee) ||
            (t.last_seq && Number(ev.seq) === Number(t.last_seq))),
      );
    const haystack = [t.error, t.note, latestEv?.body].filter(Boolean).join("\n");
    if (netRe.test(haystack)) {
      return {
        boardId: board.board_id || "",
        taskId: t.task_id,
        stageName: t.title || t.task_id,
      };
    }
  }
  return null;
}

function splitBoardSummaryBody(raw) {
  const text = String(raw ?? "").replace(/\r\n?/g, "\n");
  const lines = text.split("\n");
  let inFence = false;
  for (let i = 0; i < lines.length; i += 1) {
    if (/^\s*```/.test(lines[i])) {
      inFence = !inFence;
      continue;
    }
    if (!inFence && /^\s*(?:---+|\*\*\*+)\s*$/.test(lines[i])) {
      const summary = lines.slice(0, i).join("\n").trim();
      const detail = lines.slice(i + 1).join("\n").trim();
      if (summary && detail) {
        return { summary, detail };
      }
    }
  }
  return { summary: text.trim(), detail: "" };
}

function renderBoardDetailHtml(
  detail,
  {
    highlightSeq = null,
    busyArchive = false,
    expandedSeqs = null,
    hostAgentsReport = null,
    sandboxNetModal = null,
    recoveringAuth = false,
  } = {},
  esc = boardDefaultEsc,
  now = Date.now(),
) {
  const board = detail?.board || detail || {};
  const rawTasks = Array.isArray(detail?.tasks) ? detail.tasks : [];
  const waiting = Array.isArray(detail?.waiting) ? detail.waiting : [];
  const events = Array.isArray(detail?.events) ? detail.events : [];
  const pendingItems = Array.isArray(detail?.pending_items)
    ? detail.pending_items
    : [];
  const workflow = detail?.workflow || null;
  // On workflow boards, never expose unstarted queued placeholder rows — only stages actually dispatched/started.
  const tasks = workflow
    ? rawTasks.filter(
        (t) =>
          t &&
          !(String(t.state || "").toLowerCase() === "queued" && !String(t.assignee || "").trim()),
      )
    : rawTasks;
  const stalled = Boolean(detail?.stalled);
  const stallSince = Number(detail?.stall_since || 0);

  const isArchived = board.state === "archived";
  const progress = computeBoardProgress(board, tasks);
  const archiveBtnLabel = isArchived
    ? boardT("重新打开", "Reopen")
    : boardT("归档", "Archive");
  const archiveAction = isArchived ? "reopen" : "archive";

  let bannersHtml = "";
  const stageActionsByTaskId = new Map();
  const sandboxNetBlock = detectCodexSandboxNetworkBlock(detail, hostAgentsReport);
  if (sandboxNetBlock) {
    stageActionsByTaskId.set(
      sandboxNetBlock.taskId,
      `<button type="button" class="board-stage-action is-primary" data-board-action="open-sandbox-net-modal" data-task-id="${esc(sandboxNetBlock.taskId)}" data-stage-name="${esc(sandboxNetBlock.stageName)}">${esc(boardT("开启沙箱联网并重试", "Allow sandbox network & retry"))}</button>`,
    );
  }
  if (workflow && Array.isArray(workflow.stages) && workflow.stages.length > 0 && !isArchived) {
    const idx = Number(workflow.current_stage || 0);
    const nextStage = workflow.stages[idx + 1];
    const curTask = tasks.find(
      (t) => t && (t.task_id === workflow.current_state_id || t.task_id === `stage-${idx + 1}`),
    );
    const pendingRoutes = Array.isArray(workflow.pending_routes) ? workflow.pending_routes : [];

    // Only show stage advance/route buttons when explicitly awaiting owner confirmation (never flash on transient
    // `blocked` states while the background orchestrator is automatically looping back).
    if (curTask && workflow.awaiting_confirm && (pendingRoutes.length > 0 || nextStage)) {
      const routeButtonsHtml =
        pendingRoutes.length > 0
          ? pendingRoutes
              .map(
                (r) =>
                  `<button type="button" class="board-stage-action${r.is_default ? " is-primary" : ""}" data-board-action="advance-route" data-route="${esc(r.value)}">${esc(r.is_loop ? `↩ ${r.target_label}` : r.target_workflow ? `↪ ${r.target_label}` : r.label || r.target_label)}</button>`,
              )
              .join("")
          : `<button type="button" class="board-stage-action is-primary" data-board-action="advance-next">${esc(boardT(`进入「${nextStage.name}」`, `Start "${nextStage.name}"`))}</button>`;
      stageActionsByTaskId.set(curTask.task_id, routeButtonsHtml);
    }
  }
  const authError = !isArchived && detail?.auth_error ? detail.auth_error : null;
  if (authError) {
    const authTitle = boardT(
      "Codex 认证失效，调度已暂停",
      "Codex authentication failed; dispatch paused",
    );
    const authDetail = boardT(
      "请确认已在 Codex 登录当前账号，然后点击重试",
      "Make sure Codex is signed in, then retry",
    );
    const authBtnLabel = recoveringAuth
      ? boardT("正在恢复…", "Recovering…")
      : boardT("刷新并重试", "Refresh & retry");
    bannersHtml += `
      <div class="board-banner board-banner-stall" data-board-banner="auth-error" role="alert">
        <span class="board-status-dot is-warn" aria-hidden="true"></span>
        <span class="board-banner-copy">
          <span class="board-banner-title">${esc(authTitle)}</span>
          <span class="board-dot-sep">·</span>
          <span class="board-banner-detail">${esc(authDetail)}</span>
        </span>
        <button type="button" class="secondary board-banner-action" data-board-action="recover-auth"${recoveringAuth ? " disabled" : ""}>${esc(authBtnLabel)}</button>
      </div>
    `;
  }
  if (stalled && !authError) {
    const stallTitle = boardT("协作可能已停滞", "Board may be stalled");
    const stallDetail =
      stallSince > 0
        ? boardT(
            `自 ${formatBoardRelativeTime(stallSince, now)} 起无推进`,
            `No progress since ${formatBoardRelativeTime(stallSince, now)}`,
          )
        : boardT(
            "有等待较久未推进",
            "Waiting edges quiet for a while",
          );
    bannersHtml += `
      <div class="board-banner board-banner-stall" data-board-banner="stall" role="status">
        <span class="board-status-dot is-warn" aria-hidden="true"></span>
        <span class="board-banner-copy">
          <span class="board-banner-title">${esc(stallTitle)}</span>
          <span class="board-dot-sep">·</span>
          <span class="board-banner-detail">${esc(stallDetail)}</span>
        </span>
      </div>
    `;
  }
  for (const item of pendingItems) {
    if (!item) continue;
    const status = String(item.status || "").toLowerCase();
    const label = formatPendingStatusLabel(status);
    const title = item.summary || item.title || label;
    const detailText = item.sender || item.body || "";
    const openUrl = pendingItemOpenUrl(item);
    const actionLabel =
      status === "ask" || status === "ask_user"
        ? boardT("去决定", "Decide")
        : status === "held" || status === "held_by_host"
          ? boardT("去批准", "Review")
          : boardT("去处理", "Open");
    bannersHtml += `
      <div class="board-banner board-banner-pending" data-board-banner="pending">
        <span class="board-status-dot is-info" aria-hidden="true"></span>
        <span class="board-banner-copy">
          <span class="board-banner-title">${esc(label)}：${esc(title)}</span>
          ${detailText ? `<span class="board-dot-sep">·</span><span class="board-banner-detail">${esc(detailText)}</span>` : ""}
        </span>
        ${
          openUrl
            ? `<button type="button" class="secondary board-banner-action" data-board-action="open-pending" data-open-url="${esc(openUrl)}">${esc(actionLabel)}</button>`
            : ""
        }
      </div>
    `;
  }

  const waitingHtml = waiting.length
    ? `
      <div class="board-waiting-bar" data-board-waiting="1">
        ${waiting
          .map((edge) => {
            const from = edge.from || "";
            const to = edge.to || "";
            const stale = Boolean(edge.stalled);
            const label = boardT(`${from} 等待 ${to}`, `${from} waiting on ${to}`);
            return `<span class="board-waiting-edge${stale ? " is-stale" : ""}">${stale ? '<span class="board-status-dot is-warn" aria-hidden="true"></span>' : ""}${esc(label)}</span>`;
          })
          .join('<span class="board-dot-sep">·</span>')}
      </div>
    `
    : "";

  const tasksHtml = tasks.length
    ? tasks.map((task) => renderTaskRowHtml(task, esc, stageActionsByTaskId.get(task.task_id) || "")).join("")
    : `<div class="board-section-empty">${esc(workflow ? boardT("正在启动首个阶段…", "Starting first stage…") : boardT("还没有拆分子任务", "No tasks yet"))}</div>`;

  const visibleEvents = events.filter((ev) => {
    if (!ev) return false;
    const hasBody = Boolean(String(ev.body || "").trim());
    const hasFiles = Array.isArray(ev.files) && ev.files.filter(Boolean).length > 0;
    return hasBody || hasFiles;
  });

  const eventsHtml = visibleEvents.length
    ? visibleEvents
        .map((ev) => {
          const seq = Number(ev.seq || 0);
          const isTarget = highlightSeq != null && Number(highlightSeq) === seq;
          const isExpanded =
            expandedSeqs instanceof Set ? expandedSeqs.has(seq) : false;
          const timeText = formatBoardTimestamp(Number(ev.created_at || 0), now);
          const { summary: summaryText, detail: detailText } = splitBoardSummaryBody(ev.body || "");
          const hasSplit = Boolean(detailText);
          const summaryHtml = renderBoardMarkdown(summaryText, esc);
          const detailHtml = hasSplit && isExpanded ? renderBoardMarkdown(detailText, esc) : "";
          const files = Array.isArray(ev.files) ? ev.files.filter(Boolean) : [];
          const filesHtml = files.length
            ? `<div class="board-event-files">${files.map((f) => `<code class="board-inline-code">${esc(f.name || f.hash || "")}</code>`).join("")}</div>`
            : "";
          const avatarChar = boardAuthorInitial(ev.author_addr);
          const authorLabel = formatBoardAuthor(ev.author_addr, rawTasks);
          const kindLabel = formatEventStageOrKindLabel(ev, rawTasks);
          const rowClass = [
            "board-event-row",
            hasSplit ? "has-split" : "",
            isTarget ? "is-target" : "",
            isExpanded ? "is-expanded" : "",
          ]
            .filter(Boolean)
            .join(" ");
          const toggleBtnHtml = hasSplit
            ? `<button type="button" class="board-event-toggle-btn" data-board-action="toggle-event-expand" data-seq-toggle="${seq}">${esc(isExpanded ? boardT("收起详细分析", "Hide details") : boardT("展开详细分析", "Show details"))}</button>`
            : "";
          return `
            <article class="${rowClass}" id="board-seq-${seq}" data-seq-row="${seq}" data-expanded="${isExpanded ? "true" : "false"}">
              <div class="board-event-avatar" aria-hidden="true">${esc(avatarChar)}</div>
              <div class="board-event-main">
                <div class="board-event-head">
                  <div class="board-event-who">
                    <span class="board-event-author">${esc(authorLabel)}</span>
                    ${kindLabel ? `<span class="board-event-kind">· ${esc(kindLabel)}</span>` : ""}
                  </div>
                  <div class="board-event-meta">
                    <button type="button" class="board-seq-anchor" data-board-seq="${seq}">#${seq}</button>
                    ${timeText ? `<span class="board-dot-sep">·</span><span class="board-event-time">${esc(timeText)}</span>` : ""}
                  </div>
                </div>
                ${
                  summaryHtml || filesHtml
                    ? `<div class="board-event-content">
                        ${summaryHtml ? `<div class="board-event-body">${summaryHtml}</div>` : ""}
                        ${detailHtml ? `<hr class="board-md-hr"><div class="board-event-body board-event-detail-body">${detailHtml}</div>` : ""}
                        ${toggleBtnHtml}
                        ${filesHtml}
                      </div>`
                    : ""
                }
              </div>
            </article>
          `;
        })
        .join("")
    : `<div class="board-section-empty">${esc(boardT("黑板上还没有记录", "No posts on this board yet"))}</div>`;

  return `
    <button type="button" class="board-back-btn" data-board-action="back">
      <svg class="icon" viewBox="0 0 24 24" aria-hidden="true"><path d="m15 6-6 6 6 6" /></svg>
      <span>${esc(boardT("返回看板列表", "Back to boards"))}</span>
    </button>
    <header class="board-detail-head">
      <div>
        <h1 class="board-detail-title">${esc(board.title || board.board_id || "")}</h1>
        ${board.goal ? `<p class="board-detail-sub">${esc(board.goal)}</p>` : ""}
      </div>
      <div class="board-header-actions">
        <button type="button" class="secondary" data-board-action="${archiveAction}"${busyArchive ? " disabled" : ""}>${esc(archiveBtnLabel)}</button>
      </div>
    </header>
    ${bannersHtml || waitingHtml ? `<div class="board-banners">${bannersHtml}${waitingHtml}</div>` : ""}
    <section class="board-section" aria-label="${esc(workflow ? boardT("流程阶段", "Workflow stages") : boardT("子任务", "Tasks"))}">
      <div class="board-section-head">
        <h2>${esc(workflow ? boardT("流程阶段", "Workflow stages") : boardT("子任务", "Tasks"))}</h2>
        <span class="board-group-count">${esc(progress.total > 0 ? boardT(`已完成 ${progress.done} / ${progress.total}`, `${progress.done} / ${progress.total} done`) : "0")}</span>
      </div>
      <div class="board-task-list">${tasksHtml}</div>
    </section>
    <section class="board-section" aria-label="${esc(boardT("黑板时间线", "Blackboard timeline"))}">
      <div class="board-section-head">
        <h2>${esc(boardT("黑板记录 (#seq)", "Blackboard (#seq)"))}</h2>
        <span class="board-group-count">${visibleEvents.length}</span>
      </div>
      <div class="board-timeline">${eventsHtml}</div>
    </section>
    ${
      sandboxNetModal
        ? `<div class="board-modal-backdrop" data-no-drag="1" data-board-modal="sandbox-net" role="dialog" aria-modal="true">
            <div class="board-modal-card">
              <h3 class="board-modal-title">${esc(boardT("Codex 沙箱当前禁止联网", "Codex sandbox network is disabled"))}</h3>
              <p class="board-modal-desc">${esc(
                boardT(
                  `阶段「${sandboxNetModal.stageName || sandboxNetModal.taskId}」因沙箱无法访问外网受阻。开启「允许沙箱联网」（写入 ~/.codex/config.toml 的 sandbox_workspace_write.network_access = true）后，将自动重试本阶段。`,
                  `Stage "${sandboxNetModal.stageName || sandboxNetModal.taskId}" is blocked because Codex sandbox network access is off. Enabling "Allow sandbox network" writes sandbox_workspace_write.network_access = true to ~/.codex/config.toml and automatically retries this stage.`,
                ),
              )}</p>
              <div class="board-modal-actions">
                <button type="button" class="secondary" data-board-action="close-sandbox-net-modal"${sandboxNetModal.busy ? " disabled" : ""}>${esc(boardT("暂不开启", "Not now"))}</button>
                <button type="button" class="primary" data-board-action="confirm-sandbox-net-modal"${sandboxNetModal.busy ? " disabled" : ""}>${esc(sandboxNetModal.busy ? boardT("正在开启并重试…", "Enabling & retrying…") : boardT("开启沙箱联网并重试", "Allow sandbox network & retry"))}</button>
              </div>
            </div>
          </div>`
        : ""
    }
  `;
}

function createBoardClient({ call, onUpdate }) {
  const state = {
    loaded: false,
    loading: false,
    error: "",
    boards: [],
    selectedId: null,
    detail: null,
    showArchived: false,
    busyArchive: false,
    highlightSeq: null,
    expandedSeqs: new Set(),
  };

  function emit() {
    onUpdate?.({ ...state, expandedSeqs: new Set(state.expandedSeqs) });
  }

  async function refreshList() {
    state.loading = true;
    state.error = "";
    emit();
    try {
      const res = await call("boards", { include_archived: state.showArchived });
      state.boards = Array.isArray(res)
        ? res
        : Array.isArray(res?.boards)
          ? res.boards
          : [];
      state.loaded = true;
      state.error = "";
    } catch (err) {
      state.error = String(
        err?.message || err || boardT("无法读取看板", "Failed to load boards"),
      );
    } finally {
      state.loading = false;
      emit();
    }
    return state.boards;
  }

  async function refreshDetail(boardId = state.selectedId) {
    if (!boardId) return null;
    try {
      const res = await call("board_detail", { board_id: boardId });
      if (state.selectedId === boardId) {
        state.detail = res;
        state.error = "";
        emit();
      }
      return res;
    } catch (err) {
      if (state.selectedId === boardId) {
        state.error = String(
          err?.message ||
            err ||
            boardT("无法读取看板详情", "Failed to load board detail"),
        );
        emit();
      }
      return null;
    }
  }

  async function refresh() {
    await refreshList();
    if (state.selectedId) {
      await refreshDetail(state.selectedId);
    }
  }

  async function openBoard(boardId) {
    state.selectedId = boardId;
    state.highlightSeq = null;
    state.expandedSeqs.clear();
    emit();
    return refreshDetail(boardId);
  }

  function backToList() {
    state.selectedId = null;
    state.detail = null;
    state.highlightSeq = null;
    state.expandedSeqs.clear();
    emit();
  }

  async function toggleArchived() {
    state.showArchived = !state.showArchived;
    emit();
    return refreshList();
  }

  async function setArchived(boardId, archived) {
    if (!boardId || state.busyArchive) return false;
    state.busyArchive = true;
    emit();
    try {
      await call("board", {
        key: "cli:terminal",
        action: "archive",
        board_id: boardId,
        archived: Boolean(archived),
      });
      await refresh();
      return true;
    } finally {
      state.busyArchive = false;
      emit();
    }
  }

  function setHighlightSeq(seq) {
    state.highlightSeq = seq;
    if (seq > 0) state.expandedSeqs.add(seq);
    emit();
  }

  function toggleEventExpanded(seq) {
    if (!(seq > 0)) return;
    if (state.expandedSeqs.has(seq)) {
      state.expandedSeqs.delete(seq);
    } else {
      state.expandedSeqs.add(seq);
    }
    emit();
  }

  async function startBoard({ project, workflowId, title, goal, stages }) {
    const res = await call("board_start", {
      project,
      workflow_id: workflowId || null,
      title,
      goal: goal || "",
      stages: Array.isArray(stages) && stages.length ? stages : null,
    });
    const bid = res?.board?.board_id;
    await refreshList();
    if (bid) {
      state.selectedId = bid;
      state.detail = res;
      state.highlightSeq = null;
      state.expandedSeqs.clear();
      emit();
    }
    return res;
  }

  async function advanceBoard(boardId, action = "next", route = null) {
    if (!boardId) return null;
    const payload = { board_id: boardId, action };
    if (route) payload.route = route;
    const res = await call("board_advance", payload);
    if (state.selectedId === boardId && res) {
      state.detail = res;
      emit();
    }
    await refreshList();
    return res;
  }

  async function recoverBoardAuth(boardId) {
    if (!boardId) return null;
    const res = await call("board_recover_auth", { board_id: boardId });
    if (state.selectedId === boardId && res) {
      state.detail = res;
      emit();
    }
    await refreshList();
    return res;
  }

  return {
    view: () => ({ ...state, expandedSeqs: new Set(state.expandedSeqs) }),
    refresh,
    refreshList,
    refreshDetail,
    openBoard,
    backToList,
    toggleArchived,
    setArchived,
    setHighlightSeq,
    toggleEventExpanded,
    startBoard,
    advanceBoard,
    recoverBoardAuth,
  };
}

function defaultOpenExternalUrl(url) {
  if (!url || typeof window === "undefined") return;
  window.location.href = url;
}

function mountBoard({
  call,
  esc = boardDefaultEsc,
  toast,
  openUrl = defaultOpenExternalUrl,
  getProjects = () => [],
  getHostModels = () => ({}),
  getHostAgentsReport = () => null,
  onHostAgentsUpdate,
  onEnter,
  onLeave,
} = {}) {
  const nav =
    typeof document !== "undefined"
      ? document.querySelector("#board-nav")
      : null;
  const navSub =
    typeof document !== "undefined"
      ? document.querySelector("#board-nav-sub")
      : null;
  const pane =
    typeof document !== "undefined"
      ? document.querySelector("#board-content")
      : null;

  let visible = false;
  let pollTimer = null;
  let current = null;
  let creating = false;
  let createForm = null;
  let sandboxNetModal = null;
  let recoveringAuth = false;
  const dismissedSandboxPrompts = new Set();

  function buildCreateForm(projectKey = "", workflowId = "") {
    const list = (getProjects?.() || []).filter((p) => p && p.name !== "-no-project");
    const chosen = list.find((p) => (p.name || p.path) === projectKey) || list[0];
    if (!chosen) {
      return { project: "", workflowId: "", stages: [], title: "", goal: "", busy: false };
    }
    const workflows = Array.isArray(chosen.workflows) ? chosen.workflows : [];
    const wf = workflows.find((w) => w.id === workflowId) || workflows[0] || null;
    const stages = wf && Array.isArray(wf.stages) && wf.stages.length
      ? wf.stages.map((s) => ({
          name: s.name || "",
          agent: s.agent || "inherit",
          model: s.model || "",
          instructions: s.instructions || "",
          confirm_before_next: Boolean(s.confirm_before_next),
        }))
      : [
          {
            name: boardT("执行", "Execute"),
            agent: "inherit",
            model: "",
            instructions: "",
            confirm_before_next: false,
          },
        ];
    return {
      project: chosen.name || chosen.path,
      workflowId: wf ? wf.id : "",
      layout: wf ? wf.layout || null : null,
      stages,
      title: createForm?.title || "",
      goal: createForm?.goal || "",
      busy: false,
    };
  }

  function renderSidebar(view) {
    if (!nav) return;
    nav.disabled = false;
    if (visible) nav.setAttribute("aria-current", "page");
    else nav.removeAttribute("aria-current");
    if (!navSub) return;
    if (!view?.loaded) {
      navSub.textContent = boardT("正在读取…", "Loading…");
      return;
    }
    const groups = groupBoards(view.boards);
    const activeCount = groups.active.length;
    navSub.textContent =
      activeCount > 0
        ? boardT(`${activeCount} 个活跃`, `${activeCount} active`)
        : boardT("暂无活跃看板", "No active boards");
  }

  function syncCollapsibleEvents() {
    if (!pane) return;
    const rows = pane.querySelectorAll(".board-event-row");
    for (const row of rows) {
      if (row.classList.contains("has-split")) {
        row.classList.remove("is-collapsible");
        continue;
      }
      const content = row.querySelector(".board-event-content");
      if (!content) continue;
      const expanded = row.classList.contains("is-expanded");
      const overflows = expanded
        ? content.scrollHeight > 224
        : content.scrollHeight > content.clientHeight + 2;
      row.classList.toggle("is-collapsible", overflows);
    }
  }

  function renderPane(view) {
    if (!pane || !visible) return;
    if (view.selectedId && view.detail) {
      const hostReport = getHostAgentsReport?.() || null;
      const detected = detectCodexSandboxNetworkBlock(view.detail, hostReport);
      if (detected) {
        const key = `${view.selectedId}:${detected.taskId}`;
        if (!sandboxNetModal && !dismissedSandboxPrompts.has(key)) {
          sandboxNetModal = {
            boardId: view.selectedId,
            taskId: detected.taskId,
            stageName: detected.stageName,
            busy: false,
          };
        }
      } else if (sandboxNetModal && !sandboxNetModal.busy) {
        sandboxNetModal = null;
      }
      pane.innerHTML = renderBoardDetailHtml(
        view.detail,
        {
          highlightSeq: view.highlightSeq,
          busyArchive: view.busyArchive,
          expandedSeqs: view.expandedSeqs,
          hostAgentsReport: hostReport,
          sandboxNetModal,
          recoveringAuth,
        },
        esc,
      );
      syncCollapsibleEvents();
    } else if (view.selectedId) {
      pane.innerHTML = `<div class="board-empty">${esc(boardT("正在读取看板详情…", "Loading board detail…"))}</div>`;
    } else {
      pane.innerHTML = renderBoardListHtml(
        view.boards,
        {
          showArchived: view.showArchived,
          loading: view.loading,
          error: view.error,
          creating,
          createForm,
          projects: getProjects?.() || [],
          hostModels: getHostModels?.() || {},
        },
        esc,
      );
    }
  }

  const client = createBoardClient({
    call,
    onUpdate(view) {
      current = view;
      renderSidebar(view);
      const editingCreate =
        creating &&
        !view.selectedId &&
        typeof document !== "undefined" &&
        Boolean(document.activeElement?.closest?.("[data-board-create]"));
      if (!editingCreate) {
        renderPane(view);
      }
    },
  });

  nav?.addEventListener("click", () => enter());

  pane?.addEventListener("change", (event) => {
    if (!creating || !createForm) return;
    const cf = event.target.dataset?.createField;
    if (cf === "project") {
      createForm = buildCreateForm(event.target.value, "");
      renderPane(current || client.view());
      return;
    }
    if (cf === "workflowId") {
      createForm = buildCreateForm(createForm.project, event.target.value);
      renderPane(current || client.view());
      return;
    }
    const sf = event.target.dataset?.stageField;
    if (sf != null) {
      const idx = Number(event.target.dataset.stageIndex);
      const stage = createForm.stages?.[idx];
      if (!stage) return;
      if (sf === "model_select") {
        const val = event.target.value;
        if (val === "__custom__") {
          createForm.customModel = true;
        } else {
          createForm.customModel = false;
          stage.model = val;
        }
        renderPane(current || client.view());
      } else if (sf === "confirm_before_next") {
        stage.confirm_before_next = Boolean(event.target.checked);
      } else {
        stage[sf] = event.target.value;
      }
    }
  });

  pane?.addEventListener("input", (event) => {
    if (!creating || !createForm) return;
    const cf = event.target.dataset?.createField;
    if (cf === "title" || cf === "goal") {
      createForm[cf] = event.target.value;
      return;
    }
    const sf = event.target.dataset?.stageField;
    if (sf === "model") {
      const idx = Number(event.target.dataset.stageIndex);
      if (createForm.stages?.[idx]) {
        createForm.stages[idx].model = event.target.value;
      }
    }
  });

  pane?.addEventListener("click", async (event) => {
    const clickedInsideDd = Boolean(event.target.closest("[data-board-dd]"));
    const hadOpenDd = Boolean(creating && createForm?.openDd);
    if (hadOpenDd && !clickedInsideDd) {
      createForm.openDd = null;
      if (!event.target.closest("[data-board-action], [data-board-seq], [data-board-id], [data-board-session]")) {
        renderPane(current || client.view());
        return;
      }
    }

    const seqBtn = event.target.closest("[data-board-seq]");
    if (seqBtn) {
      const seq = Number(seqBtn.dataset.boardSeq);
      if (seq > 0) {
        client.setHighlightSeq(seq);
        const target = pane.querySelector(`#board-seq-${seq}`);
        target?.scrollIntoView?.({ behavior: "smooth", block: "center" });
      }
      return;
    }

    const actionBtn = event.target.closest("[data-board-action]");
    if (actionBtn) {
      const action = actionBtn.dataset.boardAction;
      if (action === "back") {
        client.backToList();
      } else if (action === "toggle-dd") {
        if (!createForm) return;
        const id = actionBtn.dataset.ddId || null;
        createForm.openDd = createForm.openDd === id ? null : id;
        renderPane(current || client.view());
      } else if (action === "create-pick-project") {
        if (!createForm) return;
        const prevTitle = createForm.title;
        const prevGoal = createForm.goal;
        createForm = buildCreateForm(actionBtn.dataset.val || "", "");
        createForm.title = prevTitle;
        createForm.goal = prevGoal;
        createForm.openDd = null;
        renderPane(current || client.view());
      } else if (action === "create-pick-workflow") {
        if (!createForm) return;
        const prevTitle = createForm.title;
        const prevGoal = createForm.goal;
        createForm = buildCreateForm(createForm.project, actionBtn.dataset.val || "");
        createForm.title = prevTitle;
        createForm.goal = prevGoal;
        createForm.openDd = null;
        renderPane(current || client.view());
      } else if (action === "create-pick-model") {
        if (!createForm) return;
        const idx = Number(actionBtn.dataset.stageIndex);
        const val = actionBtn.dataset.val || "";
        if (createForm.stages?.[idx]) {
          if (val === "__custom__") {
            createForm.customModel = true;
          } else {
            createForm.customModel = false;
            createForm.stages[idx].model = val;
          }
          createForm.openDd = null;
          renderPane(current || client.view());
        }
      } else if (action === "toggle-create") {
        creating = !creating;
        if (creating) {
          createForm = buildCreateForm();
        }
        renderPane(current || client.view());
      } else if (action === "create-select-stage") {
        if (!createForm) return;
        const idx = Number(actionBtn.dataset.stageIndex);
        createForm.selectedStage = createForm.selectedStage === idx ? null : idx;
        createForm.customModel = false;
        renderPane(current || client.view());
      } else if (action === "create-close-stage") {
        if (!createForm) return;
        createForm.selectedStage = null;
        createForm.customModel = false;
        renderPane(current || client.view());
      } else if (action === "create-set-host") {
        if (!createForm) return;
        const idx = Number(actionBtn.dataset.stageIndex);
        if (createForm.stages?.[idx]) {
          createForm.stages[idx].agent = actionBtn.dataset.val || "inherit";
          createForm.stages[idx].model = "";
          createForm.customModel = false;
          renderPane(current || client.view());
        }
      } else if (action === "create-set-model") {
        if (!createForm) return;
        const idx = Number(actionBtn.dataset.stageIndex);
        if (createForm.stages?.[idx]) {
          createForm.stages[idx].model = actionBtn.dataset.val || "";
          renderPane(current || client.view());
        }
      } else if (action === "create-set-confirm") {
        if (!createForm) return;
        const idx = Number(actionBtn.dataset.stageIndex);
        if (createForm.stages?.[idx]) {
          createForm.stages[idx].confirm_before_next = actionBtn.dataset.val === "1";
          renderPane(current || client.view());
        }
      } else if (action === "submit-create") {
        if (!createForm || createForm.busy) return;
        const title = (createForm.title || "").trim();
        if (!title) {
          toast?.(boardT("请填写任务标题", "Please enter a task title"), true);
          return;
        }
        createForm.busy = true;
        renderPane(current || client.view());
        try {
          await client.startBoard({
            project: createForm.project,
            workflowId: createForm.workflowId,
            title,
            goal: (createForm.goal || "").trim(),
            stages: createForm.stages.map((s) => ({
              name: s.name,
              agent: s.agent || "inherit",
              model: (s.model || "").trim() || null,
              instructions: (s.instructions || "").trim(),
              confirm_before_next: Boolean(s.confirm_before_next),
            })),
          });
          creating = false;
          createForm = null;
          toast?.(boardT("协作任务已启动", "Workflow board started"));
        } catch (err) {
          createForm.busy = false;
          renderPane(current || client.view());
          toast?.(err?.message || String(err), true);
        }
      } else if (action === "advance-next" || action === "advance-bounce" || action === "advance-route") {
        const boardId = current?.selectedId;
        if (boardId) {
          try {
            const route = action === "advance-route" ? actionBtn.dataset.route || null : null;
            await client.advanceBoard(boardId, action === "advance-bounce" ? "bounce" : "next", route);
            toast?.(
              action === "advance-bounce"
                ? boardT("已打回上一阶段修改", "Bounced back to previous stage")
                : boardT("已进入下一阶段", "Advanced to next stage"),
            );
          } catch (err) {
            toast?.(err?.message || String(err), true);
          }
        }
      } else if (action === "recover-auth") {
        const boardId = current?.selectedId;
        if (boardId && !recoveringAuth) {
          recoveringAuth = true;
          renderPane(current || client.view());
          try {
            await client.recoverBoardAuth(boardId);
            toast?.(
              boardT(
                "已刷新 Codex 后台并重新唤醒调度",
                "Refreshed Codex daemon and re-woke dispatch",
              ),
            );
          } catch (err) {
            toast?.(err?.message || String(err), true);
          } finally {
            recoveringAuth = false;
            renderPane(current || client.view());
          }
        }
      } else if (action === "refresh") {
        void client.refresh();
      } else if (action === "toggle-archived") {
        void client.toggleArchived();
      } else if (action === "archive" || action === "reopen") {
        const boardId = current?.selectedId;
        if (boardId) {
          try {
            await client.setArchived(boardId, action === "archive");
            toast?.(
              action === "archive"
                ? boardT("看板已归档", "Board archived")
                : boardT("看板已重新打开", "Board reopened"),
            );
          } catch (err) {
            toast?.(err?.message || String(err), true);
          }
        }
      } else if (action === "open-session") {
        openTaskSession(actionBtn.dataset.taskId);
      } else if (action === "open-pending") {
        const url = actionBtn.dataset.openUrl;
        if (url) openUrl(url);
      } else if (action === "toggle-event-expand") {
        const seq = Number(actionBtn.dataset.seqToggle);
        if (seq > 0) client.toggleEventExpanded(seq);
      } else if (action === "open-sandbox-net-modal") {
        const boardId = current?.selectedId;
        const taskId = actionBtn.dataset.taskId || "";
        const stageName = actionBtn.dataset.stageName || taskId;
        if (boardId && taskId) {
          sandboxNetModal = { boardId, taskId, stageName, busy: false };
          renderPane(current || client.view());
        }
      } else if (action === "close-sandbox-net-modal") {
        if (sandboxNetModal) {
          dismissedSandboxPrompts.add(`${sandboxNetModal.boardId}:${sandboxNetModal.taskId}`);
          sandboxNetModal = null;
          renderPane(current || client.view());
        }
      } else if (action === "confirm-sandbox-net-modal") {
        if (!sandboxNetModal || sandboxNetModal.busy) return;
        const { boardId, taskId } = sandboxNetModal;
        sandboxNetModal.busy = true;
        renderPane(current || client.view());
        try {
          const report = await call("codex_sandbox_network", {
            enabled: true,
            retry_board_id: boardId,
            retry_task_id: taskId,
          });
          onHostAgentsUpdate?.(report);
          dismissedSandboxPrompts.add(`${boardId}:${taskId}`);
          sandboxNetModal = null;
          toast?.(
            boardT(
              "已开启 Codex 允许沙箱联网，正在自动重试本阶段",
              "Enabled Codex sandbox network access; retrying stage",
            ),
          );
          await client.refresh();
        } catch (err) {
          if (sandboxNetModal) sandboxNetModal.busy = false;
          renderPane(current || client.view());
          toast?.(err?.message || String(err), true);
        }
      }
      return;
    }

    const boardBtn = event.target.closest("[data-board-id]");
    if (boardBtn) {
      void client.openBoard(boardBtn.dataset.boardId);
      return;
    }

    const sessionRow = event.target.closest("[data-board-session]");
    if (sessionRow) {
      openTaskSession(sessionRow.dataset.boardSession);
      return;
    }

    const eventRow = event.target.closest(".board-event-row.is-collapsible");
    if (eventRow) {
      const selectedText =
        typeof window !== "undefined"
          ? window.getSelection?.()?.toString() || ""
          : "";
      if (selectedText) return;
      const seq = Number(eventRow.dataset.seqRow);
      if (seq > 0) client.toggleEventExpanded(seq);
    }
  });

  function openTaskSession(taskId) {
    const tasks = current?.detail?.tasks || [];
    const task = tasks.find((t) => t && t.task_id === taskId);
    if (!task) return;
    const url = taskOpenUrl(task);
    if (url) {
      openUrl(url);
      return;
    }
    toast?.(
      task.open_unavailable_reason ||
        boardT("当前无法打开该会话窗口", "Cannot open this session window right now"),
      true,
    );
  }

  function enter() {
    onEnter?.();
    visible = true;
    if (pane) pane.hidden = false;
    const view = current || client.view();
    renderSidebar(view);
    renderPane(view);
    void client.refresh();
    clearInterval(pollTimer);
    pollTimer = setInterval(() => {
      if (
        typeof document !== "undefined" &&
        !document.hidden &&
        visible &&
        !(creating && !current?.selectedId)
      ) {
        void client.refresh();
      }
    }, 5000);
  }

  function leave() {
    if (!visible) return;
    visible = false;
    if (pane) pane.hidden = true;
    clearInterval(pollTimer);
    pollTimer = null;
    renderSidebar(current || client.view());
    onLeave?.();
  }

  globalThis.peerlyI18n?.onChange?.(() => {
    const view = current || client.view();
    renderSidebar(view);
    if (visible) renderPane(view);
  });

  if (typeof document !== "undefined") {
    document.addEventListener("keydown", (event) => {
      if (!visible || !current?.selectedId || !current?.detail) return;
      if (!(event.metaKey || event.ctrlKey) || event.altKey || event.shiftKey) return;
      if (String(event.key || "").toLowerCase() !== "c") return;
      const tag = String(document.activeElement?.tagName || "").toLowerCase();
      if (tag === "input" || tag === "textarea" || document.activeElement?.isContentEditable) return;
      const selected = typeof window !== "undefined" ? window.getSelection?.()?.toString() || "" : "";
      if (selected.trim()) return;
      const title = current.detail?.board?.title || current.detail?.title || "";
      if (!title) return;
      event.preventDefault();
      const clip = typeof navigator !== "undefined" ? navigator.clipboard : null;
      if (clip && typeof clip.writeText === "function") {
        void clip.writeText(title).then(
          () => toast?.(boardT("已复制任务标题", "Copied task title")),
          () => {},
        );
      }
    });
  }

  return {
    enter,
    leave,
    refresh: () => client.refresh(),
    active: () => visible,
    view: () => current || client.view(),
  };
}
