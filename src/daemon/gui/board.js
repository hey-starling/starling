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

function formatBoardStallDetail(stallSince, now) {
  if (stallSince > 0) {
    const age = formatBoardRelativeTime(stallSince, now);
    return boardT(`自 ${age} 起无推进`, `No progress since ${age}`);
  }
  return boardT("有等待较久未推进", "Waiting edges quiet for a while");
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
  if (kind === "post" && ev.op_id?.startsWith("owner-note:")) return boardT("补充要求", "Owner note");
  if (kind === "board_meta") return boardT("看板信息", "Board info");
  if (kind === "archive") return boardT("归档变更", "Archive");
  if (kind === "decision") return boardT("决策请求", "Decision");
  if (kind === "decision_reply") return boardT("主人决定", "Owner decision");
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

function sanitizeBoardLinkUrl(raw) {
  if (!/^https?:\/\/[^/\\?#\s]/i.test(raw)) return null;
  try {
    return new URL(raw).href;
  } catch {
    return null;
  }
}

// Keep balanced delimiters in paths and IPv6 hosts. Leave surrounding prose outside the link.
function boardLinkEnd(text, start, markdown) {
  const delimiter = markdown ? /[\s<>`]/ : /[\s<>"`，。；：！？、（）【】「」“”‘’]/;
  const closing = [];
  let end = start;
  for (; end < text.length; end++) {
    const ch = text[end];
    if (delimiter.test(ch)) break;
    if (ch === "(") closing.push(")");
    if (!markdown && ch === "[") closing.push("]");
    if (ch === ")" || (!markdown && ch === "]")) {
      if (ch !== closing.pop()) break;
    }
  }
  return end;
}

function renderSeqBody(text, esc = boardDefaultEsc) {
  const source = String(text ?? "").replace(/\0/g, "\uFFFD");
  const tokens = [];
  const inline = /`([^`\n]+)`|\[([^\[\]\n]*)\]\((?=https?:\/\/)|<(https?:\/\/[^\s<>]+)>|\bhttps?:\/\//gi;
  let raw = "";
  let cursor = 0;
  let match;
  while ((match = inline.exec(source))) {
    const [, code, label, angleUrl] = match;
    let token;
    if (code !== undefined) {
      token = `<code class="board-inline-code">${esc(code)}</code>`;
    } else {
      let url = angleUrl;
      if (!url) {
        const markdown = label !== undefined;
        const start = markdown ? inline.lastIndex : match.index;
        const end = boardLinkEnd(source, start, markdown);
        if (markdown && source[end] !== ")") continue;
        url = source.slice(start, end);
        if (!markdown) {
          url = url.replace(/[.,;:!?'…]+$/, "");
          if (url.endsWith("*")) {
            const opener = source.slice(cursor, start).match(/(?:^|[\s(（:：])(\*{1,2})[^*\n]*$/);
            if (opener && url.endsWith(opener[1])) url = url.slice(0, -opener[1].length);
          }
        }
        inline.lastIndex = markdown ? end + 1 : start + url.length;
      }
      const href = sanitizeBoardLinkUrl(url);
      if (!href) continue;
      token = `<a class="board-md-link" href="${esc(href)}" target="_blank" rel="noopener noreferrer">${esc(label ?? url)}</a>`;
    }
    raw += source.slice(cursor, match.index) + `\u0000${tokens.length}\u0000`;
    tokens.push(token);
    cursor = inline.lastIndex;
  }
  let html = esc(raw + source.slice(cursor));
  html = html.replace(/\*\*([^*\n]+)\*\*/g, "<strong>$1</strong>");
  html = html.replace(/(^|[\s(（[【,，。:：;；])\*([^*\n]+)\*(?=[\s)）\]】,，。:：;；!?！？]|$)/g, "$1<em>$2</em>");
  html = html.replace(
    /(^|[\s(（[【,，。:：;；>])#(\d+)\b/g,
    '$1<button type="button" class="board-seq-ref" data-board-seq="$2">#$2</button>',
  );
  return html.replace(/\u0000(\d+)\u0000/g, (_, i) => tokens[i]);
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

function resolveBoardStatus(board, steps) {
  if (board.state === "archived") return ["quiet", boardT("已归档", "Archived")];
  if (board.auth_error) return ["auth-error", boardT("认证异常 · 已暂停", "Auth error · Paused")];
  if (board.has_pending_decision) return ["decision", boardT("待你决策", "Needs decision")];
  const states = new Set(steps.map((step) => step.state));
  if (states.has("active")) return ["running", formatTaskStateLabel("active")];
  if (states.has("blocked")) return ["blocked", boardT("已阻塞", "Blocked")];
  if (board.stalled) return ["warn", boardT("可能停滞", "Stalled")];
  if (states.has("review")) return ["warn", formatTaskStateLabel("review")];
  if (board.work_complete) return ["done", formatTaskStateLabel("done")];
  if (board.inactive) return ["quiet", boardT("已沉寂", "Inactive")];
  if (states.has("done") || (!steps.length && board.done_tasks > 0)) {
    return ["running", formatTaskStateLabel("active")];
  }
  return [steps.length || board.total_tasks > 0 ? "queued" : "quiet", formatTaskStateLabel("queued")];
}

function visibleBoardStepIndexes(steps) {
  const keep = new Set([0, steps.length - 1]);
  function keepNeighbors(index) {
    keep.add(index - 1);
    keep.add(index);
    keep.add(index + 1);
  }
  const executing = steps.some((step) => step.state === "active");
  if (executing) {
    steps.forEach((step, i) => {
      if (step.state === "active") keepNeighbors(i);
    });
  } else {
    let focus = steps.findIndex((step) => step.current);
    if (focus < 0) focus = steps.findIndex((step) => step.state === "blocked");
    if (focus < 0) focus = steps.findIndex((step) => step.state === "review");
    if (focus < 0) focus = steps.map((step) => step.state).lastIndexOf("done");
    if (focus >= 0) keepNeighbors(focus);
  }
  return keep;
}

function renderBoardStepPipeline(steps, decisionTaskId, esc) {
  if (!steps.length) return "";
  const keep = steps.length > 6 ? visibleBoardStepIndexes(steps) : null;
  const nodes = [];
  let hidden = 0;
  for (const [i, step] of steps.entries()) {
    const needsDecision = decisionTaskId && decisionTaskId === step.id;
    if (keep && !keep.has(i) && !needsDecision) {
      hidden++;
      continue;
    }
    if (hidden) {
      nodes.push(`<span class="board-step-node board-step-more">+${hidden}</span>`);
      hidden = 0;
    }
    const name = step.title || step.id;
    const label = `${name} · ${formatTaskStateLabel(step.state)}`;
    const decision = needsDecision
      ? `<span class="board-step-decision" aria-label="${esc(boardT("待你决策", "Needs decision"))}">?</span>`
      : "";
    nodes.push(`<span class="board-step-node" data-step-state="${esc(step.state)}"${step.current ? ' aria-current="step"' : ""}>
      <span class="board-step-chip" title="${esc(label)}">
        ${renderTaskStateIcon(step.state)}<span class="board-step-label">${esc(name)}</span>
        <span class="sr-only">${esc(formatTaskStateLabel(step.state))}</span>${decision}
      </span>
    </span>`);
  }
  return `<span class="board-step-pipeline">${nodes.join("")}</span>`;
}

function renderBoardSummaryRow(board, esc, now) {
  const steps = Array.isArray(board.steps) ? board.steps : [];
  const { done, total } = computeBoardProgress(board, steps.length ? steps : undefined);
  const updatedAt = Number(board.updated_at || board.created_at || 0);
  const progressText = total > 0
    ? boardT(`${done}/${total} 步`, `${done}/${total} steps`)
    : boardT("无任务", "No tasks");
  const [status, label] = resolveBoardStatus(board, steps);
  const flags = [
    `<span class="board-row-status board-row-flag is-${status}" data-board-flag="${status}">${esc(label)}</span>`,
  ];
  if (status === "auth-error" && board.has_pending_decision) {
    flags.push(`<span class="board-row-flag is-decision">${esc(boardT("待你决策", "Needs decision"))}</span>`);
  }
  if (status === "running" && board.stalled) {
    flags.push(`<span class="board-row-flag is-warn">${esc(boardT("可能停滞", "Stalled"))}</span>`);
  }
  const otherPending = Number(board.pending_count || 0) - (board.has_pending_decision ? 1 : 0);
  if (otherPending > 0) {
    flags.push(`<span class="board-row-flag">${esc(boardT(`${otherPending} 项待处理`, `${otherPending} pending`))}</span>`);
  }
  return `
    <button type="button" class="board-row" data-board-id="${esc(board.board_id)}">
      <span class="board-row-head">
        <span class="board-row-title-line">
          <span class="board-row-title">${esc(board.title || board.board_id)}</span>
          <span class="board-row-flags">${flags.join('<span class="board-dot-sep" aria-hidden="true">·</span>')}</span>
        </span>
        <span class="board-row-meta">
          <span class="board-row-progress">${esc(progressText)}</span>
          <span data-board-rel-time="${updatedAt}">${esc(formatBoardRelativeTime(updatedAt, now))}</span>
        </span>
      </span>
      ${renderBoardStepPipeline(steps, board.has_pending_decision && board.pending_decision_task_id, esc)}
      ${board.goal ? `<span class="board-row-goal">${esc(board.goal)}</span>` : ""}
    </button>
  `;
}

function renderBoardDropdown({ id, label, value, options, openId, pickAction, esc }) {
  const isOpen = openId === id;
  const active = options.find((o) => o.value === value) || options[0] || { value: "", label: "" };
  const menuHtml = isOpen
    ? `<div class="board-dd-menu" role="listbox">
        ${options
          .map((o) => {
            const selected = o.value === active.value;
            return `<button type="button" class="board-dd-opt${selected ? " is-selected" : ""}" role="option" aria-selected="${selected ? "true" : "false"}" data-board-action="${pickAction}" data-val="${esc(o.value)}"${o.disabled ? " disabled" : ""}>
              <span>${esc(o.label)}</span>
              ${selected ? `<span class="board-dd-check" aria-hidden="true">✓</span>` : ""}
            </button>`;
          })
          .join("")}
      </div>`
    : "";
  return `
    <div class="board-dd${isOpen ? " is-open" : ""}" data-board-dd="${esc(id)}">
      <button type="button" class="board-dd-trigger" data-board-action="toggle-dd" data-dd-id="${esc(id)}" aria-label="${esc(label)}: ${esc(active.label)}" aria-expanded="${isOpen ? "true" : "false"}">
        <span class="board-dd-val">${esc(active.label)}</span>
        <span class="board-dd-caret" aria-hidden="true">▾</span>
      </button>
      ${menuHtml}
    </div>
  `;
}

function resolveBoardCreateProject(project, projects) {
  const keys = (Array.isArray(projects) ? projects : [])
    .map(p => p?.name || p?.path)
    .filter(key => key && key !== "-no-project");
  const valid = Boolean(project) && keys.includes(project);
  return {
    keys,
    project: valid ? project : (keys[0] || ""),
    stale: Boolean(project) && !valid,
  };
}

function renderBoardCreatePanelHtml(createForm, projects, esc) {
  const { keys: projectKeys, project } = resolveBoardCreateProject(createForm.project, projects);
  if (!projectKeys.length) {
    return `
      <div class="board-create-card" data-board-create="1">
        <div class="board-empty-sub">${esc(boardT("请先在左侧「本机项目」注册至少一个项目，再从工作流新建任务。", "Register at least one local project first to start a workflow task."))}</div>
      </div>
    `;
  }
  const workflows = createForm.workflows || [];
  const openDd = createForm.openDd || null;

  const projectOpts = projectKeys.map(key => ({ value: key, label: key }));

  const wfOpts = [
    { value: "", label: boardT("默认单阶段", "Default single stage") },
    ...workflows.map(w => ({ value: w.id, label: w.name })),
  ];
  const invalid = createForm.workflowId && !workflows.some(w => w.id === createForm.workflowId);
  if (invalid) wfOpts.push({ value: createForm.workflowId, label: createForm.workflowId, disabled: true });
  const error = createForm.error || (invalid && boardT(
    `工作流 ID ${createForm.workflowId} 已失效，请重新选择`,
    `Workflow ID ${createForm.workflowId} no longer exists. Choose another workflow.`,
  ));

  const prompt = boardT("描述你想交给 Agent 完成的任务…", "Describe the task for agents…");

  const images = (createForm.images || []).map(({ file }, index) => {
    const label = boardT(`移除 ${file.name || "截图"}`, `Remove ${file.name || "screenshot"}`);
    return `<div class="board-create-thumb">
      <img data-create-image="${index}" alt="${esc(file.name)}">
      <button type="button" class="board-create-thumb-remove" data-board-action="create-remove-image"
        data-image-index="${index}" aria-label="${esc(label)}"${createForm.busy ? " disabled" : ""}>×</button>
    </div>`;
  });
  return `
    <div class="board-create-card" data-board-create="1">
      ${images.length ? `<div class="board-create-images">${images.join("")}</div>` : ""}
      <textarea class="board-create-input" data-create-field="title" rows="5"${createForm.busy ? " readonly" : ""} aria-label="${esc(boardT("任务", "Task"))}" placeholder="${esc(prompt)}">
${esc(createForm.title || "")}</textarea>
      <div class="board-create-bar">
        <div class="board-create-pickers">
          ${renderBoardDropdown({
            id: "create-project",
            label: boardT("项目", "Project"),
            value: project,
            options: projectOpts,
            openId: openDd,
            pickAction: "create-pick-project",
            esc,
          })}
          ${renderBoardDropdown({
            id: "create-workflow",
            label: boardT("工作流", "Workflow"),
            value: createForm.workflowId || "",
            options: wfOpts,
            openId: openDd,
            pickAction: "create-pick-workflow",
            esc,
          })}
        </div>
        <button type="button" class="primary" data-board-action="submit-create"${createForm.busy || invalid ? " disabled" : ""}>${esc(createForm.busy ? boardT("正在启动…", "Starting…") : boardT("开始运行", "Start"))}</button>
      </div>
      ${error ? `<p class="empty-error" role="alert">${esc(error)}</p>` : ""}
    </div>
  `;
}

function renderBoardListHtml(
  items,
  { showArchived = false, loading = false, error = "", creating = false, createForm = null, projects = [] } = {},
  esc = boardDefaultEsc,
  now = Date.now(),
) {
  if (creating && createForm) {
    return `
      <button type="button" class="board-back-btn" data-board-action="toggle-create">
        <svg class="icon" viewBox="0 0 24 24" aria-hidden="true"><path d="m15 6-6 6 6 6" /></svg>
        <span>${esc(boardT("返回看板列表", "Back to boards"))}</span>
      </button>
      <div class="board-create-center">${renderBoardCreatePanelHtml(createForm, projects, esc)}</div>
    `;
  }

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

  return `
    <header class="board-list-header">
      <div>
        <h1>${esc(boardT("看板", "Boards"))}</h1>
        <p class="board-list-sub">${esc(boardT("查看与发起多 Agent 协作任务与黑板记录", "Start and track multi-agent workflow boards and #seq timelines"))}</p>
      </div>
      <div class="board-header-actions">
        <button type="button" class="primary" data-board-action="toggle-create">${esc(boardT("新建任务", "New task"))}</button>
        <button type="button" class="secondary" data-board-action="refresh">${esc(boardT("刷新", "Refresh"))}</button>
      </div>
    </header>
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
          <span class="board-task-assignee">${task.assignee ? esc(assignee) : renderSeqBody(assignee, esc)}</span>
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

function isBoardImageFile(file) {
  return Boolean(file && /^[a-f0-9]{64}$/.test(file.hash) && /\.(png|jpe?g|gif|webp)$/i.test(file.name));
}

function renderBoardImageThumbsHtml(boardId, files, esc) {
  if (!boardId || !Array.isArray(files) || files.length === 0) return "";
  return files
    .filter(isBoardImageFile)
    .map((file) => {
      const src = esc(`/api/boards/${encodeURIComponent(boardId)}/files/${file.hash}`);
      const name = esc(file.name);
      return `<button type="button" class="board-file-thumb" data-board-action="preview-image" data-image-src="${src}" data-image-name="${name}">
        <img loading="lazy" src="${src}" alt=""><span>${name}</span></button>`;
    })
    .join("");
}

function collectDecisionImages(events, decisionSeq, refSeq) {
  if (!Array.isArray(events) || events.length === 0) return { files: [], sourceSeq: null };
  const bySeq = new Map();
  for (const ev of events) {
    if (ev && Number(ev.seq || 0) > 0) bySeq.set(Number(ev.seq), ev);
  }
  const seen = new Set();
  const files = [];
  let sourceSeq = null;
  const pushFrom = (ev) => {
    if (!ev || !Array.isArray(ev.files)) return false;
    let added = false;
    for (const file of ev.files) {
      if (!isBoardImageFile(file) || seen.has(file.hash)) continue;
      seen.add(file.hash);
      files.push(file);
      added = true;
    }
    if (added && sourceSeq == null) sourceSeq = Number(ev.seq || 0) || null;
    return added;
  };
  if (decisionSeq) pushFrom(bySeq.get(Number(decisionSeq)));
  if (refSeq) pushFrom(bySeq.get(Number(refSeq)));
  if (files.length === 0) {
    const ceiling = Number(decisionSeq || refSeq || 0);
    for (let i = events.length - 1; i >= 0; i -= 1) {
      const ev = events[i];
      const seq = Number(ev?.seq || 0);
      if (ceiling > 0 && seq > ceiling) continue;
      if (pushFrom(ev)) break;
    }
  }
  return { files, sourceSeq };
}

function resolveBoardDecisionView(detail, isArchived, sandboxNetBlock) {
  const board = detail?.board || detail || {};
  const boardId = board.board_id || "";
  const events = Array.isArray(detail?.events) ? detail.events : [];
  const canDecide = !isArchived && !sandboxNetBlock;
  const pending = canDecide && detail?.pending_decision;
  if (pending) {
    const rawItems = Array.isArray(pending.items) && pending.items.length > 0
      ? pending.items
      : Array.isArray(pending.options) && pending.options.length > 0
        ? [{ id: "q-1", title: String(pending.question || "").trim(), context: "", options: pending.options }]
        : [];
    if (rawItems.length > 0) {
      const seq = Number(pending.seq || 0);
      const decisionSeq = seq > 0 ? seq : null;
      const refSeq = pending.ref_seq ? Number(pending.ref_seq) : null;
      return {
        mode: "deck",
        key: `${boardId}:${seq}`,
        boardId,
        decisionSeq,
        refSeq,
        taskId: pending.task_id || "",
        images: collectDecisionImages(events, decisionSeq, refSeq),
        items: rawItems.map((it, idx) => ({
          id: String(it?.id || `q-${idx + 1}`),
          title: String(it?.title || "").trim(),
          context: String(it?.context || "").trim(),
          options: (Array.isArray(it?.options) ? it.options : []).map((opt, oi) => ({
            id: String(opt?.id || `opt-${oi + 1}`),
            label: String(opt?.label || "").trim(),
            description: String(opt?.description || "").trim(),
            recommended: Boolean(opt?.recommended),
          })),
        })),
      };
    }
  }
  return null;
}

function defaultDecisionAnswer(item) {
  const rec = item.options.find((o) => o.recommended);
  return rec
    ? { mode: "option", optionId: rec.id, customInput: "" }
    : { mode: "option", optionId: "", customInput: "" };
}

function isDecisionItemAnswered(item, answer) {
  const ans = answer || defaultDecisionAnswer(item);
  if (ans.mode === "custom") return Boolean(String(ans.customInput || "").trim());
  return Boolean(ans.optionId);
}

function renderBoardDecisionPanelHtml(decisionView, draft, esc) {
  if (!decisionView) return "";
  const busy = Boolean(draft?.busy);
  const refSeqHtml = decisionView.refSeq
    ? `<button type="button" class="board-seq-anchor board-decision-ref" data-board-seq="${decisionView.refSeq}">#${decisionView.refSeq}</button>`
    : "";

  const decisionImageThumbs = renderBoardImageThumbsHtml(
    decisionView.boardId,
    decisionView.images?.files,
    esc,
  );
  const imageSourceSeq = decisionView.images?.sourceSeq;
  const imageSourceHtml =
    imageSourceSeq && imageSourceSeq !== decisionView.decisionSeq && imageSourceSeq !== decisionView.refSeq
      ? `<button type="button" class="board-seq-anchor board-decision-images-source" data-board-seq="${imageSourceSeq}">#${imageSourceSeq}</button>`
      : "";
  const decisionImagesHtml = decisionImageThumbs
    ? `<div class="board-decision-images" data-decision-images="1">
        ${imageSourceHtml ? `<div class="board-decision-images-head">${imageSourceHtml}</div>` : ""}
        <div class="board-event-images">${decisionImageThumbs}</div>
      </div>`
    : "";

  const items = decisionView.items || [];
  if (!items.length) return "";
  const total = items.length;
  const stepIndex = Math.max(0, Math.min(Number(draft?.stepIndex || 0), total - 1));
  const curItem = items[stepIndex];
  const answersMap = draft?.answers || {};
  const curAns = answersMap[curItem.id] || defaultDecisionAnswer(curItem);
  const answeredCount = items.filter((it) => isDecisionItemAnswered(it, answersMap[it.id])).length;
  const allAnswered = answeredCount === total;
  const isCustomSelected = curAns.mode === "custom";
  const customText = String(curAns.customInput || "");

  const stepperHtml =
    total > 1
      ? `
        <div class="board-decision-stepper" role="tablist" aria-label="${esc(boardT("问题步骤", "Decision steps"))}">
          ${items
            .map((it, idx) => {
              const isCur = idx === stepIndex;
              const isDone = isDecisionItemAnswered(it, answersMap[it.id]);
              const cls = [
                "board-decision-step-dot",
                isCur ? "is-current" : "",
                isDone ? "is-answered" : "",
              ]
                .filter(Boolean)
                .join(" ");
              return `<button type="button" class="${cls}" role="tab" aria-selected="${isCur ? "true" : "false"}" data-board-action="decision-step" data-decision-key="${esc(decisionView.key)}" data-step-index="${idx}" title="${esc(it.title)}">${idx + 1}</button>`;
            })
            .join("")}
          <span class="board-decision-step-count">${stepIndex + 1} / ${total}</span>
        </div>
      `
      : "";

  const optionsHtml = curItem.options
    .map((opt, idx) => {
      const isSelected = !isCustomSelected && curAns.optionId === opt.id;
      const cls = [
        "board-decision-card",
        isSelected ? "is-selected" : "",
        opt.recommended ? "is-recommended" : "",
      ]
        .filter(Boolean)
        .join(" ");
      return `
        <button
          type="button"
          class="${cls}"
          data-board-action="decision-select"
          data-decision-key="${esc(decisionView.key)}"
          data-item-id="${esc(curItem.id)}"
          data-option-id="${esc(opt.id)}"
          aria-pressed="${isSelected ? "true" : "false"}"
          ${busy ? "disabled" : ""}
        >
          <span class="board-decision-card-head">
            <span class="board-decision-card-num">${idx + 1}</span>
            <span class="board-decision-card-title">${esc(opt.label)}</span>
            ${opt.recommended ? `<span class="board-decision-rec-badge">${esc(boardT("推荐", "Recommended"))}</span>` : ""}
            <span class="board-decision-radio" aria-hidden="true"></span>
          </span>
          ${opt.description ? `<span class="board-decision-card-desc">${esc(opt.description)}</span>` : ""}
        </button>
      `;
    })
    .join("");

  const customCardHtml = `
    <div class="board-decision-card board-decision-custom-card${isCustomSelected ? " is-selected" : ""}">
      <button
        type="button"
        class="board-decision-custom-trigger"
        data-board-action="decision-select-custom"
        data-decision-key="${esc(decisionView.key)}"
        data-item-id="${esc(curItem.id)}"
        aria-expanded="${isCustomSelected ? "true" : "false"}"
        aria-pressed="${isCustomSelected ? "true" : "false"}"
        ${busy ? "disabled" : ""}
      >
        <span class="board-decision-card-head">
          <span class="board-decision-card-num">✎</span>
          <span class="board-decision-card-title">${esc(boardT("自定义方案", "Custom answer"))}</span>
          <span class="board-decision-radio" aria-hidden="true"></span>
        </span>
      </button>
      ${
        isCustomSelected
          ? `<div class="board-decision-custom-body">
              <textarea
                class="board-decision-textarea"
                rows="2"
                data-decision-input="custom"
                data-decision-key="${esc(decisionView.key)}"
                data-item-id="${esc(curItem.id)}"
                placeholder="${esc(boardT("输入你对这个问题的处理方式…", "Enter how you want to handle this issue…"))}"
                ${busy ? "disabled" : ""}
              >${esc(customText)}</textarea>
            </div>`
          : ""
      }
    </div>
  `;

  const isFirst = stepIndex === 0;
  const isLast = stepIndex === total - 1;
  const prevBtnHtml =
    total > 1
      ? `<button type="button" class="secondary board-decision-nav-btn" data-board-action="decision-prev" data-decision-key="${esc(decisionView.key)}"${isFirst || busy ? " disabled" : ""}>${esc(boardT("上一题", "Previous"))}</button>`
      : "";
  const primaryBtnHtml = !isLast
    ? `<button type="button" class="primary board-decision-submit" data-board-action="decision-next" data-decision-key="${esc(decisionView.key)}"${busy ? " disabled" : ""}>${esc(boardT("下一题", "Next"))}</button>`
    : `<button type="button" class="primary board-decision-submit" data-board-action="decision-submit" data-decision-key="${esc(decisionView.key)}"${!allAnswered || busy ? " disabled" : ""}>${esc(
        busy
          ? boardT("正在提交并唤醒调度者…", "Submitting…")
          : total > 1
            ? boardT(`提交全部决定 (${answeredCount}/${total})`, `Submit all (${answeredCount}/${total})`)
            : boardT("确认并继续", "Confirm & continue"),
      )}</button>`;

  const hintText = allAnswered
    ? total > 1
      ? boardT(`已全部决定（${answeredCount}/${total}）`, `All ${total} answered`)
      : boardT("确认后将自动唤醒调度者执行", "Wakes the Lead Agent upon confirmation")
    : boardT(`还有 ${total - answeredCount} 题未选择`, `${total - answeredCount} remaining`);

  return `
    <section
      class="board-decision-panel"
      data-board-decision="1"
      data-decision-mode="deck"
      data-decision-key="${esc(decisionView.key)}"
      data-decision-step="${stepIndex}"
      aria-label="${esc(boardT("待你决策", "Decision required"))}"
    >
      <div class="board-decision-head">
        <div class="board-decision-head-left">
          <span class="board-decision-badge">${esc(boardT("待你决策", "Needs your decision"))}</span>
          ${refSeqHtml}
        </div>
        ${stepperHtml}
      </div>
      <div class="board-decision-item-head">
        <h3 class="board-decision-item-title">${renderSeqBody(curItem.title, esc)}</h3>
        ${curItem.context ? `<p class="board-decision-item-context">${renderSeqBody(curItem.context, esc)}</p>` : ""}
      </div>
      ${decisionImagesHtml}
      <div class="board-decision-options">
        ${optionsHtml}
        ${customCardHtml}
      </div>
      <div class="board-decision-footer">
        <div class="board-decision-footer-left">
          ${prevBtnHtml}
          <span class="board-decision-hint" data-decision-hint="1">${esc(hintText)}</span>
        </div>
        ${primaryBtnHtml}
      </div>
    </section>
  `;
}

function renderDecisionOptionLiHtml(o, esc) {
  return `<li><strong>${esc(o.label || "")}</strong>${o.recommended ? ` <span class="board-decision-rec-badge">${esc(boardT("推荐", "Recommended"))}</span>` : ""}${o.description ? `<span class="board-event-decision-opt-desc"> — ${esc(o.description)}</span>` : ""}</li>`;
}

function renderDecisionTimelineOptionsHtml(ev, esc) {
  if (ev.kind !== "decision") return "";
  if (Array.isArray(ev.control?.items) && ev.control.items.length) {
    return `<ol class="board-event-decision-opts">${ev.control.items
      .map((it) => {
        const opts = Array.isArray(it?.options) ? it.options : [];
        const sub = opts.length
          ? `<ul>${opts.map((o) => renderDecisionOptionLiHtml(o, esc)).join("")}</ul>`
          : "";
        return `<li><strong>${esc(it.title || "")}</strong>${it.context ? `<span class="board-event-decision-opt-desc"> — ${esc(it.context)}</span>` : ""}${sub}</li>`;
      })
      .join("")}</ol>`;
  }
  if (Array.isArray(ev.control?.options) && ev.control.options.length) {
    return `<ol class="board-event-decision-opts">${ev.control.options
      .map((o) => renderDecisionOptionLiHtml(o, esc))
      .join("")}</ol>`;
  }
  return "";
}

function boardCommentCopy(detail) {
  const send = boardT("发送", "Send");
  if (detail.has_running_stage) {
    return {
      button: boardT("排队发送", "Queue"),
      hint: boardT("立即写入黑板，本阶段结束后交给调度者。", "Posted now and sent to the lead when this stage ends."),
    };
  }
  if (!detail.workflow) {
    return { button: send, hint: boardT("发送后立即写入黑板。", "Posts directly to the board.") };
  }
  return {
    button: send,
    hint: detail.pending_decision
      ? boardT("立即交给调度者答疑，保留上方决策卡。", "Sent to the lead now. The decision stays open.")
      : boardT("发送后立即交给调度者。", "Sent to the lead immediately."),
  };
}

function renderBoardCommentHtml(detail, draft, esc) {
  const { button, hint } = boardCommentCopy(detail);
  const label = boardT("补充要求", "Owner note");
  return `
    <div class="board-comment">
      <textarea rows="2" data-board-comment="${esc(detail.board?.board_id || detail.board_id || "")}"
        aria-label="${esc(label)}" aria-describedby="board-comment-hint"
        placeholder="${esc(boardT("补充要求、提出问题或建议修改…", "Add a requirement, ask a question or suggest a change…"))}"${draft?.busy ? " disabled" : ""}>${esc(draft?.body || "")}</textarea>
      <div class="board-comment-footer">
        <span id="board-comment-hint">${esc(hint)}</span>
        <button type="button" class="primary" data-board-action="comment"${draft?.busy || !draft?.body?.trim() ? " disabled" : ""}>${esc(button)}</button>
      </div>
    </div>`;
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
    decisionDrafts = null,
    commentDraft = null,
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
  const decisionView = resolveBoardDecisionView(detail, isArchived, sandboxNetBlock);
  const decisionDraft =
    decisionView && decisionDrafts instanceof Map ? decisionDrafts.get(decisionView.key) || null : null;
  const decisionPanelHtml = renderBoardDecisionPanelHtml(decisionView, decisionDraft, esc);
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
    const sinceAttr = stallSince > 0 ? ` data-board-stall-since="${stallSince}"` : "";
    const stallActionHtml =
      workflow && !isArchived && !decisionView
        ? `<button type="button" class="secondary board-banner-action" data-board-action="advance-next">${esc(boardT("继续推进", "Resume"))}</button>`
        : "";
    bannersHtml += `
      <div class="board-banner board-banner-stall" data-board-banner="stall" role="status">
        <span class="board-status-dot is-warn" aria-hidden="true"></span>
        <span class="board-banner-copy">
          <span class="board-banner-title">${esc(stallTitle)}</span>
          <span class="board-dot-sep">·</span>
          <span class="board-banner-detail"${sinceAttr}>${esc(formatBoardStallDetail(stallSince, now))}</span>
        </span>
        ${stallActionHtml}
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
  visibleEvents.sort((a, b) => Number(b.seq || 0) - Number(a.seq || 0));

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
          const imageThumbsHtml = renderBoardImageThumbsHtml(board.board_id, files, esc);
          const fileLabels = files
            .filter((file) => !(board.board_id && isBoardImageFile(file)))
            .map((file) => `<code class="board-inline-code">${esc(file.name || file.hash || "")}</code>`);
          const filesHtml = fileLabels.length ? `<div class="board-event-files">${fileLabels.join("")}</div>` : "";
          const decisionOptionsHtml = renderDecisionTimelineOptionsHtml(ev, esc);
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
                  summaryHtml || filesHtml || decisionOptionsHtml
                    ? `<div class="board-event-content">
                        ${summaryHtml ? `<div class="board-event-body">${summaryHtml}</div>` : ""}
                        ${decisionOptionsHtml}
                        ${detailHtml ? `<hr class="board-md-hr"><div class="board-event-body board-event-detail-body">${detailHtml}</div>` : ""}
                        ${toggleBtnHtml}
                        ${filesHtml}
                      </div>`
                    : ""
                }
                ${imageThumbsHtml ? `<div class="board-event-images">${imageThumbsHtml}</div>` : ""}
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
    ${decisionPanelHtml}
    <section class="board-section" aria-label="${esc(boardT("黑板时间线", "Blackboard timeline"))}">
      <div class="board-section-head">
        <h2>${esc(boardT("黑板记录 (#seq)", "Blackboard (#seq)"))}</h2>
        <span class="board-group-count">${visibleEvents.length}</span>
      </div>
      ${isArchived ? "" : renderBoardCommentHtml(detail, commentDraft, esc)}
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

  function canApplyDetail(boardId, detail) {
    // An in-flight poll can arrive after the reply and reopen the card with an older snapshot.
    const currentBoard = state.detail?.board;
    return state.selectedId === boardId &&
      !(currentBoard?.board_id === boardId && detail?.board?.head_seq < currentBoard.head_seq);
  }

  async function refreshList() {
    if (!state.loaded && !state.error) {
      state.loading = true;
      emit();
    }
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
      if (canApplyDetail(boardId, res)) {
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
    if (state.selectedId !== boardId) state.detail = null;
    state.error = "";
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

  async function startBoard({ project, workflowId, title, goal, stages, files }) {
    const res = await call("board_start", {
      project,
      workflow_id: workflowId || null,
      title,
      goal: goal || "",
      ...(files?.length ? { files } : {}),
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

  async function commentBoard(boardId, body) {
    if (!boardId || !body.trim()) return null;
    const res = await call("board_comment", { board_id: boardId, body: body.trim() });
    if (res && canApplyDetail(boardId, res)) {
      state.detail = res;
      emit();
    }
    await refreshList();
    return res;
  }

  async function decideBoard({
    boardId,
    decisionSeq = null,
    refSeq = null,
    answers = [],
    optionId = null,
    optionLabel = null,
    customInput = "",
  }) {
    if (!boardId) return null;
    const payload = {
      board_id: boardId,
      decision_seq: decisionSeq ?? null,
      ref_seq: refSeq,
      answers: Array.isArray(answers) ? answers : [],
      option_id: optionId || null,
      option_label: optionLabel || null,
      custom_input: String(customInput || ""),
    };
    const res = await call("board_decide", payload);
    if (res && canApplyDetail(boardId, res)) {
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
    commentBoard,
    decideBoard,
    recoverBoardAuth,
  };
}

function defaultOpenExternalUrl(url) {
  if (!url || typeof window === "undefined") return;
  window.location.href = url;
}

function boardRenderFingerprint(html) {
  // Compare the source timestamps and all other markup. Only their displayed ages tick.
  return html.replace(
    /(<span (?:class="board-banner-detail" )?data-board-(?:rel-time|stall-since)="[^"]+">)[^<]*<\/span>/g,
    "$1</span>",
  );
}

function mountBoard({
  call,
  uploadBoardImage,
  esc = boardDefaultEsc,
  toast,
  nativeBridge,
  openUrl = defaultOpenExternalUrl,
  getProjects = () => [],
  loadWorkflows,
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
  let lastRenderedKey = null;
  let creating = false;
  let createForm = null;
  let sandboxNetModal = null;
  let recoveringAuth = false;
  const dismissedSandboxPrompts = new Set();
  const decisionDrafts = new Map();
  const commentDrafts = new Map();

  async function submitComment() {
    const boardId = current?.selectedId;
    const draft = commentDrafts.get(boardId);
    if (!draft?.body.trim() || draft.busy || current.detail?.board?.state === "archived") return;
    draft.busy = true;
    renderPane(current);
    try {
      await client.commentBoard(boardId, draft.body);
      commentDrafts.delete(boardId);
    } catch (err) {
      toast?.(err?.message || String(err), true);
    } finally {
      draft.busy = false;
      if (current?.selectedId === boardId) renderPane(current);
    }
  }

  function currentPendingDecision(view = current || client.view()) {
    if (!view?.selectedId || !view?.detail) return null;
    const board = view.detail?.board || view.detail || {};
    const isArchived = board.state === "archived";
    const hostReport = getHostAgentsReport?.() || null;
    const sandboxNetBlock = detectCodexSandboxNetworkBlock(view.detail, hostReport);
    const decision = resolveBoardDecisionView(view.detail, isArchived, sandboxNetBlock);
    return decision?.resolved ? null : decision;
  }

  function ensureDecisionDraft(decisionView) {
    if (!decisionView) return null;
    let draft = decisionDrafts.get(decisionView.key);
    if (!draft) {
      const answers = {};
      for (const item of decisionView.items || []) {
        answers[item.id] = defaultDecisionAnswer(item);
      }
      draft = {
        stepIndex: 0,
        answers,
        busy: false,
      };
      decisionDrafts.set(decisionView.key, draft);
    }
    return draft;
  }

  async function submitDecision(decisionKey) {
    const view = current || client.view();
    const boardId = view?.selectedId;
    const decisionView = currentPendingDecision(view);
    if (
      !boardId ||
      !decisionView ||
      decisionView.mode !== "deck" ||
      (decisionKey && decisionView.key !== decisionKey)
    ) {
      return;
    }
    const draft = ensureDecisionDraft(decisionView);
    if (!draft || draft.busy) return;
    const items = decisionView.items || [];
    if (!items.length) return;
    const answersPayload = [];
    for (const item of items) {
      const ans = draft.answers[item.id] || defaultDecisionAnswer(item);
      if (!isDecisionItemAnswered(item, ans)) return;
      if (ans.mode === "custom") {
        answersPayload.push({
          item_id: item.id,
          item_title: item.title,
          option_id: null,
          option_label: null,
          custom_input: String(ans.customInput || "").trim(),
        });
      } else {
        const opt = item.options.find((o) => o.id === ans.optionId) || null;
        if (!opt) return;
        answersPayload.push({
          item_id: item.id,
          item_title: item.title,
          option_id: opt.id,
          option_label: opt.label,
          custom_input: "",
        });
      }
    }

    draft.busy = true;
    renderPane(view);
    try {
      await client.decideBoard({
        boardId,
        decisionSeq: decisionView.decisionSeq,
        refSeq: null,
        answers: answersPayload,
      });
      decisionDrafts.delete(decisionView.key);
      // The reply already rendered its successor. Only this card could still show the busy draft.
      if (currentPendingDecision()?.key === decisionView.key) renderPane(current || client.view());
      toast?.(boardT("已提交全部决定，正在唤醒调度者继续推进", "Decisions submitted; waking Lead Agent"));
    } catch (err) {
      draft.busy = false;
      renderPane(current || client.view());
      toast?.(err?.message || String(err), true);
    }
  }

  function closeImagePreview() {
    document.querySelector(".board-image-lightbox")?.remove();
  }

  function previewImage(src, name) {
    closeImagePreview();
    const overlay = document.createElement("div");
    overlay.className = "board-modal-backdrop board-image-lightbox";
    overlay.setAttribute("role", "dialog");
    overlay.setAttribute("aria-modal", "true");
    overlay.setAttribute("aria-label", name);
    overlay.innerHTML = `<figure class="board-modal-card">
      <img alt="">
      <p hidden role="status">${esc(boardT("无法加载图片", "Could not load image"))}</p>
      <figcaption><span>${esc(name)}</span><button type="button">${esc(boardT("关闭", "Close"))}</button></figcaption>
    </figure>`;
    const img = overlay.querySelector("img");
    img.addEventListener("error", () => {
      img.hidden = true;
      overlay.querySelector("[role=status]").hidden = false;
    });
    img.src = src;
    const button = overlay.querySelector("button");
    overlay.addEventListener("click", (event) => {
      if (event.target === overlay || event.target === button) closeImagePreview();
    });
    document.body.appendChild(overlay);
    button.focus();
  }

  async function refreshWorkflowChoices(form, error = "") {
    try {
      form.workflows = await loadWorkflows();
      form.error = error;
    } catch (err) {
      form.workflows = [];
      form.error = err.message || String(err);
    }
    if (creating && form === createForm) renderPane(current || client.view());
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

  function syncCreateInputHeight() {
    if (!creating) return;
    const input = pane?.querySelector?.(".board-create-input");
    if (!input) return;
    input.style.height = "auto";
    input.style.height = `${input.scrollHeight}px`;
  }

  function syncLayout() {
    if (current?.selectedId && current.detail) syncCollapsibleEvents();
    else syncCreateInputHeight();
  }

  function syncRelativeTimes(now) {
    for (const el of pane.querySelectorAll("[data-board-rel-time], [data-board-stall-since]")) {
      const { boardRelTime, boardStallSince } = el.dataset;
      const text = boardStallSince === undefined
        ? formatBoardRelativeTime(Number(boardRelTime), now)
        : formatBoardStallDetail(Number(boardStallSince), now);
      if (el.textContent !== text) el.textContent = text;
    }
  }

  function renderPane(view) {
    if (!pane || !visible) return;
    const now = Date.now();
    let html;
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
      html = renderBoardDetailHtml(
        view.detail,
        {
          highlightSeq: view.highlightSeq,
          busyArchive: view.busyArchive,
          expandedSeqs: view.expandedSeqs,
          hostAgentsReport: hostReport,
          sandboxNetModal,
          recoveringAuth,
          decisionDrafts,
          commentDraft: commentDrafts.get(view.selectedId),
        },
        esc,
        now,
      );
    } else if (view.selectedId) {
      html = `<div class="board-empty">${esc(view.error || boardT("正在读取看板详情…", "Loading board detail…"))}</div>`;
    } else {
      html = renderBoardListHtml(
        view.boards,
        {
          showArchived: view.showArchived,
          loading: view.loading,
          error: view.error,
          creating,
          createForm,
          projects: getProjects?.() || [],
        },
        esc,
        now,
      );
    }
    const key = boardRenderFingerprint(html);
    if (key !== lastRenderedKey) {
      pane.innerHTML = html;
      lastRenderedKey = key;
      if (creating && !view.selectedId) createForm?.images.forEach(showCreateImage);
    } else {
      syncRelativeTimes(now);
    }
    syncLayout();
  }

  const client = createBoardClient({
    call,
    onUpdate(view) {
      if (current?.selectedId && current.selectedId !== view.selectedId) closeImagePreview();
      current = view;
      renderSidebar(view);
      const editingCreate =
        creating &&
        !view.selectedId &&
        typeof document !== "undefined" &&
        Boolean(document.activeElement?.closest?.("[data-board-create]"));
      const focusedKey = typeof document !== "undefined" &&
        document.activeElement?.closest?.("[data-board-decision]")?.dataset.decisionKey;
      const editingDecision = focusedKey && focusedKey === currentPendingDecision(view)?.key;
      const commentId = typeof document !== "undefined" && document.activeElement?.dataset?.boardComment;
      if (commentId && commentId === view.selectedId && view.detail && view.detail.board?.state !== "archived") {
        // A stage can finish while typing. Update the delivery hint without replacing the focused textarea.
        const { button, hint } = boardCommentCopy(view.detail);
        const hintEl = pane.querySelector("#board-comment-hint");
        const submit = pane.querySelector('[data-board-action="comment"]');
        if (hintEl) hintEl.textContent = hint;
        if (submit) submit.textContent = button;
        return;
      }
      if (!editingCreate && !editingDecision) {
        renderPane(view);
      }
    },
  });

  nav?.addEventListener("click", () => enter());

  function showCreateImage(image, index) {
    if (!image.dataUrl) return;
    const thumb = pane.querySelector(`[data-create-image="${index}"]`);
    if (thumb) thumb.src = image.dataUrl;
  }

  function redrawCreateImages() {
    const input = pane.querySelector(".board-create-input");
    if (!input) return;
    const { selectionStart, selectionEnd, selectionDirection } = input;
    renderPane(current || client.view());
    const next = pane.querySelector(".board-create-input");
    next?.focus();
    next?.setSelectionRange(selectionStart, selectionEnd, selectionDirection);
  }

  function addCreateImages(event) {
    if (!creating || !event.target.closest("[data-board-create]")) return;
    const transfer = event.clipboardData || event.dataTransfer;
    if (!transfer) return;
    const files = Array.from(transfer.files || []);
    if (!files.length) {
      for (const item of Array.from(transfer.items || [])) {
        const file = item.kind === "file" && item.getAsFile();
        if (file) files.push(file);
      }
    }
    const images = files.filter(file => /^image\/(png|jpeg|gif|webp)$/i.test(file.type) ||
      (!file.type && /\.(png|jpe?g|gif|webp)$/i.test(file.name)));
    if (files.length > images.length) toast?.(boardT("仅支持 PNG、JPEG、GIF 和 WebP 图片", "Use PNG, JPEG, GIF or WebP images"), true);
    if (!images.length) return;
    event.preventDefault();
    const form = createForm;
    if (!form || form.busy || !pane.querySelector(".board-create-input")) return;
    if (form.images.length + images.length > 10) {
      toast?.(boardT("最多可添加 10 张图片", "Add up to 10 images"), true);
      return;
    }
    if (images.some(file => file.size > 20 * 1024 * 1024)) {
      toast?.(boardT("单张图片不能超过 20 MiB", "Each image must be at most 20 MiB"), true);
      return;
    }
    for (const file of images) {
      // Add the File synchronously so an immediate Start includes it even while its preview is loading.
      const image = { file, dataUrl: "" };
      form.images.push(image);
      const reader = new FileReader();
      reader.onload = () => {
        image.dataUrl = reader.result;
        const index = form.images.indexOf(image);
        if (createForm !== form || index < 0) return;
        showCreateImage(image, index);
      };
      reader.onerror = () => toast?.(boardT("无法读取图片预览", "Could not read image preview"), true);
      reader.readAsDataURL(file);
    }
    redrawCreateImages();
  }
  pane?.addEventListener("paste", addCreateImages);
  pane?.addEventListener("drop", addCreateImages);
  pane?.addEventListener("dragover", event => {
    if (creating && event.target.closest("[data-board-create]") && Array.from(event.dataTransfer?.types || []).includes("Files")) {
      event.preventDefault();
    }
  });

  pane?.addEventListener("input", (event) => {
    const commentId = event.target.dataset?.boardComment;
    if (commentId && commentId === current?.selectedId) {
      const body = event.target.value;
      if (body) commentDrafts.set(commentId, { body });
      else commentDrafts.delete(commentId);
      const submit = pane.querySelector('[data-board-action="comment"]');
      if (submit) submit.disabled = !body.trim();
      return;
    }
    if (event.target.dataset?.decisionInput === "custom") {
      const decisionView = currentPendingDecision();
      const key = event.target.dataset.decisionKey || decisionView?.key;
      const itemId = event.target.dataset.itemId || "";
      if (!decisionView || decisionView.mode !== "deck" || decisionView.key !== key || !itemId) return;
      const draft = ensureDecisionDraft(decisionView);
      draft.answers[itemId] = {
        mode: "custom",
        optionId: "",
        customInput: event.target.value,
      };
      const items = decisionView.items || [];
      const answeredCount = items.filter((it) => isDecisionItemAnswered(it, draft.answers[it.id])).length;
      const allAnswered = answeredCount === items.length;
      const stepIdx = items.findIndex((it) => it.id === itemId);
      if (stepIdx >= 0) {
        const dot = pane.querySelector(
          `[data-board-action="decision-step"][data-decision-key="${key}"][data-step-index="${stepIdx}"]`,
        );
        if (dot) dot.classList.toggle("is-answered", isDecisionItemAnswered(items[stepIdx], draft.answers[itemId]));
      }
      const submitBtn = pane.querySelector(`[data-board-action="decision-submit"][data-decision-key="${key}"]`);
      if (submitBtn) {
        submitBtn.disabled = draft.busy || !allAnswered;
        if (items.length > 1 && !draft.busy) {
          submitBtn.textContent = boardT(
            `提交全部决定 (${answeredCount}/${items.length})`,
            `Submit all (${answeredCount}/${items.length})`,
          );
        }
      }
      const hintEl = pane.querySelector("[data-decision-hint]");
      if (hintEl) {
        hintEl.textContent = allAnswered
          ? items.length > 1
            ? boardT(`已全部决定（${answeredCount}/${items.length}）`, `All ${items.length} answered`)
            : boardT("确认后将自动唤醒调度者执行", "Wakes the Lead Agent upon confirmation")
          : boardT(`还有 ${items.length - answeredCount} 题未选择`, `${items.length - answeredCount} remaining`);
      }
      return;
    }
    if (creating && createForm && event.target.dataset?.createField === "title") {
      createForm.title = event.target.value;
      syncCreateInputHeight();
    }
  });

  pane?.addEventListener("keydown", (event) => {
    if (
      event.target?.dataset?.decisionInput === "custom" &&
      (event.metaKey || event.ctrlKey) &&
      event.key === "Enter"
    ) {
      event.preventDefault();
      const decisionView = currentPendingDecision();
      const key = event.target.dataset.decisionKey || decisionView?.key;
      if (!decisionView || decisionView.mode !== "deck" || decisionView.key !== key) return;
      const draft = ensureDecisionDraft(decisionView);
      const total = (decisionView.items || []).length;
      if (Number(draft.stepIndex || 0) < total - 1) {
        draft.stepIndex = Math.min(total - 1, Number(draft.stepIndex || 0) + 1);
        renderPane(current || client.view());
      } else {
        void submitDecision(key);
      }
    }
  });

  pane?.addEventListener("click", async (event) => {
    const link = event.target.closest("a.board-md-link");
    if (link) {
      if (!nativeBridge) return;
      event.preventDefault();
      try {
        if ((await nativeBridge.postMessage({ op: "openExternalUrl", url: link.href })) === true) return;
      } catch {
        // A refused bridge request and a failed system launch use the same retry message.
      }
      toast?.(boardT("无法打开链接，请重试。", "Could not open the link. Please try again."), true);
      return;
    }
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
      if (action === "preview-image") {
        previewImage(actionBtn.dataset.imageSrc, actionBtn.dataset.imageName);
      } else if (action === "back") {
        client.backToList();
      } else if (action === "toggle-dd") {
        if (!createForm) return;
        const id = actionBtn.dataset.ddId || null;
        createForm.openDd = createForm.openDd === id ? null : id;
        renderPane(current || client.view());
      } else if (action === "create-pick-project") {
        if (!createForm) return;
        createForm.project = actionBtn.dataset.val;
        createForm.error = "";
        createForm.openDd = null;
        renderPane(current || client.view());
      } else if (action === "create-pick-workflow") {
        if (!createForm) return;
        createForm.workflowId = actionBtn.dataset.val || "";
        createForm.error = "";
        createForm.openDd = null;
        renderPane(current || client.view());
      } else if (action === "toggle-create") {
        creating = !creating;
        if (creating) {
          createForm ??= { project: "", workflowId: "", title: "", workflows: [], images: [] };
          createForm.project = resolveBoardCreateProject(createForm.project, getProjects()).project;
          createForm.openDd = null;
          renderPane(current || client.view());
          await refreshWorkflowChoices(createForm);
          return;
        }
        renderPane(current || client.view());
      } else if (action === "create-remove-image") {
        if (!createForm || createForm.busy) return;
        createForm.images.splice(Number(actionBtn.dataset.imageIndex), 1);
        redrawCreateImages();
      } else if (action === "submit-create") {
        if (!createForm || createForm.busy) return;
        const prevProject = createForm.project;
        const resolved = resolveBoardCreateProject(prevProject, getProjects());
        createForm.project = resolved.project;
        if (!resolved.keys.length) {
          createForm.error = "";
          renderPane(current || client.view());
          return;
        }
        if (resolved.stale) {
          createForm.error = boardT(
            `项目「${prevProject}」已注销，已切换到「${resolved.project}」，请确认后再开始运行`,
            `Project "${prevProject}" was removed. Switched to "${resolved.project}" — confirm and click Start again.`,
          );
          toast?.(createForm.error, true);
          renderPane(current || client.view());
          return;
        }
        if (createForm.workflowId && !createForm.workflows.some(w => w.id === createForm.workflowId)) return;
        const form = createForm;
        const title = form.title;
        if (!title.trim()) {
          toast?.(boardT("请填写任务内容", "Please describe the task"), true);
          return;
        }
        createForm.error = "";
        createForm.busy = true;
        renderPane(current || client.view());
        try {
          const { project, workflowId } = form;
          const files = [];
          for (const image of form.images) files.push(await uploadBoardImage(image.file));
          await client.startBoard({
            project,
            workflowId,
            files,
            title,
            goal: "",
            stages: null,
          });
          creating = false;
          createForm = null;
          toast?.(boardT("协作任务已启动", "Workflow board started"));
        } catch (err) {
          form.busy = false;
          form.error = err?.message || String(err);
          toast?.(form.error, true);
          await refreshWorkflowChoices(form, form.error);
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
      } else if (action === "decision-select") {
        const decisionView = currentPendingDecision();
        const key = actionBtn.dataset.decisionKey || decisionView?.key;
        const itemId = actionBtn.dataset.itemId || "";
        const optionId = actionBtn.dataset.optionId || "";
        if (decisionView && decisionView.mode === "deck" && decisionView.key === key && itemId && optionId) {
          const draft = ensureDecisionDraft(decisionView);
          if (!draft.busy) {
            const prev = draft.answers[itemId] || {};
            draft.answers[itemId] = {
              mode: "option",
              optionId,
              customInput: prev.customInput || "",
            };
            renderPane(current || client.view());
          }
        }
      } else if (action === "decision-select-custom") {
        const decisionView = currentPendingDecision();
        const key = actionBtn.dataset.decisionKey || decisionView?.key;
        const itemId = actionBtn.dataset.itemId || "";
        if (decisionView && decisionView.mode === "deck" && decisionView.key === key && itemId) {
          const draft = ensureDecisionDraft(decisionView);
          if (!draft.busy) {
            const prev = draft.answers[itemId] || {};
            draft.answers[itemId] = {
              mode: "custom",
              optionId: "",
              customInput: prev.customInput || "",
            };
            renderPane(current || client.view());
            pane.querySelector(`[data-decision-input="custom"][data-item-id="${itemId}"]`)?.focus?.();
          }
        }
      } else if (action === "decision-prev" || action === "decision-next" || action === "decision-step") {
        const decisionView = currentPendingDecision();
        const key = actionBtn.dataset.decisionKey || decisionView?.key;
        if (decisionView && decisionView.mode === "deck" && decisionView.key === key) {
          const draft = ensureDecisionDraft(decisionView);
          if (!draft.busy) {
            const maxIdx = Math.max(0, decisionView.items.length - 1);
            if (action === "decision-prev") {
              draft.stepIndex = Math.max(0, Number(draft.stepIndex || 0) - 1);
            } else if (action === "decision-next") {
              draft.stepIndex = Math.min(maxIdx, Number(draft.stepIndex || 0) + 1);
            } else {
              const target = Number(actionBtn.dataset.stepIndex);
              if (Number.isFinite(target)) draft.stepIndex = Math.max(0, Math.min(target, maxIdx));
            }
            renderPane(current || client.view());
          }
        }
      } else if (action === "comment") {
        await submitComment();
      } else if (action === "decision-submit") {
        await submitDecision(actionBtn.dataset.decisionKey);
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

  function enter(boardId) {
    onEnter?.();
    visible = true;
    if (pane) pane.hidden = false;
    globalThis.window?.addEventListener("resize", syncLayout);
    const view = current || client.view();
    renderSidebar(view);
    if (!boardId) {
      if (creating && createForm) {
        createForm.project = resolveBoardCreateProject(createForm.project, getProjects()).project;
        void refreshWorkflowChoices(createForm);
      }
      renderPane(view);
    }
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
    return boardId ? client.openBoard(boardId) : client.refresh();
  }

  function leave() {
    if (!visible) return;
    visible = false;
    globalThis.window?.removeEventListener("resize", syncLayout);
    if (pane) {
      closeImagePreview();
      pane.hidden = true;
    }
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
      if (event.key === "Escape" && document.querySelector(".board-image-lightbox")) {
        closeImagePreview();
        event.preventDefault();
        return;
      }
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
