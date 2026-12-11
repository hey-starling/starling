"use strict";

function automationInterval(value, unit, t) {
  const every = Number(value);
  if (!/^\d+$/.test(value) || !Number.isInteger(every) || every < 1 || every > 0xffffffff) {
    throw Error(t("间隔需为 1 至 4294967295 的整数", "Enter a whole interval from 1 to 4294967295"));
  }
  return { kind: "interval", every, unit };
}

function mountAutomations({ pane, count, call, loadWorkflows, esc, t, toast, openBoard }) {
  let rules = [], workflows = [], projects = [];
  const weekdays = () => t(["周一", "周二", "周三", "周四", "周五", "周六", "周日"], ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]);
  const units = () => ({ minutes: t("分钟", "minutes"), hours: t("小时", "hours"), days: t("天", "days") });
  const pad = n => String(n).padStart(2, "0");
  const localTime = timestamp => {
    if (timestamp == null) return "—";
    const date = new Date(timestamp);
    return Number.isNaN(date.valueOf())
      ? t("超出日期显示范围", "Outside displayable date range")
      : date.toLocaleString(t("zh-CN", "en-US"), {dateStyle: "medium", timeStyle: "short"});
  };
  const summary = trigger => {
    if (trigger.kind === "interval") return t(`每 ${trigger.every} ${units()[trigger.unit]}`, `Every ${trigger.every} ${units()[trigger.unit]}`);
    const days = trigger.cadence === "daily" ? t("每天", "Daily") : trigger.weekdays.map(d => weekdays()[d - 1]).join(" · ");
    return `${days} ${pad(trigger.hour)}:${pad(trigger.minute)}`;
  };
  const defaultWorkflow = () => t("默认单阶段", "Default single stage");
  const staleWorkflow = () => t("模板已失效", "Workflow unavailable");
  function showCount(n) {
    count.textContent = t(`${n} 条规则`, `${n} ${n === 1 ? "rule" : "rules"}`);
  }
  async function refreshCount() {
    const before = rules;
    try {
      const result = await call("automations");
      if (rules === before) showCount(result.automations.length);
    } catch { /* The list reports errors when opened. */ }
  }

  function list() {
    showCount(rules.length);
    const cards = rules.map(rule => {
      const wf = workflows.find(w => w.id === rule.workflow_id);
      const missing = rule.workflow_id && !wf;
      return `<article class="auto-card" data-rule="${esc(rule.id)}">
        <header><h2>${esc(rule.name)}</h2><div class="auto-actions">
          <button type="button" data-auto="edit">${t("编辑", "Edit")}</button>
          <button type="button" data-auto="delete" class="danger">${t("删除", "Delete")}</button></div></header>
        <div class="auto-meta"><span class="auto-trigger ${rule.trigger.kind === "interval" ? "interval" : ""}">${esc(summary(rule.trigger))}</span>
          <span>${esc(rule.project)}</span><span class="${missing ? "empty-error" : ""}">${esc(missing ? staleWorkflow() : (wf?.name || defaultWorkflow()))}</span></div>
        <p class="auto-prompt">${esc(rule.prompt)}</p>
        <div class="auto-meta"><span>${t("下次执行", "Next run")} · ${esc(localTime(rule.next_run_at))}</span>
        <span>${t("最近执行", "Last run")} · ${esc(localTime(rule.last_run_at))}</span></div>
        ${rule.last_board_id ? `<div class="auto-meta"><button type="button" class="wf-link-btn" data-auto="board" data-board-id="${esc(rule.last_board_id)}">${t("查看最近看板", "View latest board")} ↗</button></div>` : ""}
        ${rule.last_error ? `<p class="empty-error">${esc(rule.last_error)}</p>` : ""}
      </article>`;
    });
    pane.innerHTML = `<header class="board-list-header"><h1>${t("自动化", "Automations")}</h1>
      <button type="button" class="primary" data-auto="new">${t("新建自动化", "New automation")}</button></header>
      <div class="auto-list">${cards.join("") || `<p class="board-empty">${t("尚无自动化规则", "No automation rules yet")}</p>`}</div>`;
  }

  async function open(silent = false) {
    if (!silent) pane.innerHTML = `<p role="status">${t("正在读取…", "Loading…")}</p>`;
    const current = pane.firstElementChild;
    try {
      const [result, choices] = await Promise.all([call("automations"), loadWorkflows()]);
      if (pane.hidden || pane.firstElementChild !== current) return;
      if (silent && JSON.stringify(rules) === JSON.stringify(result.automations)
          && JSON.stringify(workflows) === JSON.stringify(choices) && JSON.stringify(projects) === JSON.stringify(result.projects)) return;
      rules = result.automations;
      workflows = choices;
      projects = result.projects;
      list();
    } catch (err) {
      if (pane.hidden || pane.firstElementChild !== current) return;
      pane.innerHTML = `<p class="empty-error" role="alert">${esc(err.message)}</p>
        <button type="button" data-auto="reload">${t("重试", "Retry")}</button>`;
    }
  }

  const option = (value, label, selected, disabled = false) =>
    `<option value="${esc(value)}"${value === selected ? " selected" : ""}${disabled ? " disabled" : ""}>${esc(label)}</option>`;
  function editor(rule = {}) {
    const trigger = rule.trigger || {};
    const keys = projects;
    const project = rule.project || keys[0] || "";
    const missingProject = project && !keys.includes(project);
    const missingWorkflow = rule.workflow_id && !workflows.some(w => w.id === rule.workflow_id);
    const interval = trigger.kind === "interval";
    pane.innerHTML = `<header class="board-list-header"><h1>${rule.id ? t("编辑自动化", "Edit automation") : t("新建自动化", "New automation")}</h1></header>
    <form class="auto-form" data-rule="${esc(rule.id || "")}">
      <label>${t("名称", "Name")}<input type="text" name="ruleName" value="${esc(rule.name)}" required></label>
      <div class="auto-fields"><label>${t("本机项目", "Local project")}<select name="project" required>
        ${!keys.length ? option("", t("请先注册本机项目", "Register a local project first"), "", true) : ""}
        ${missingProject ? option(project, t(`${project}（已注销）`, `${project} (removed)`), project, true) : ""}
        ${keys.map(key => option(key, key, project)).join("")}</select></label>
      <label>${t("工作流模板", "Workflow template")}<select name="workflow">
        ${option("", defaultWorkflow(), rule.workflow_id || "")}
        ${workflows.map(w => option(w.id, w.name, rule.workflow_id)).join("")}
        ${missingWorkflow ? option(rule.workflow_id, `${staleWorkflow()} · ${rule.workflow_id}`, rule.workflow_id, true) : ""}
      </select></label></div>
      <fieldset class="auto-mode"><legend>${t("触发方式", "Trigger")}</legend>
        <label><input type="radio" name="kind" value="schedule"${interval ? "" : " checked"}>${t("定时执行", "Scheduled")}</label>
        <label><input type="radio" name="kind" value="interval"${interval ? " checked" : ""}>${t("按间隔执行", "Interval")}</label></fieldset>
      <fieldset data-schedule><div class="auto-fields">
        <label>${t("周期", "Repeat")}<select name="cadence">
          ${option("daily", t("每天", "Daily"), trigger.cadence || "daily")}${option("weekly", t("每周", "Weekly"), trigger.cadence)}</select></label>
        <label>${t("本机时间", "Local time")}<input type="time" name="at" value="${pad(trigger.hour ?? 9)}:${pad(trigger.minute ?? 0)}" required></label></div>
        <fieldset class="auto-weekdays"><legend>${t("星期", "Weekdays")}</legend>${weekdays().map((day, i) => `<label>
          <input type="checkbox" name="weekday" value="${i+1}"${(trigger.weekdays || []).includes(i+1) ? " checked" : ""}>${day}</label>`).join("")}</fieldset>
        <output class="auto-preview"></output></fieldset>
      <fieldset data-interval><div class="auto-fields">
        <label>${t("每隔", "Every")}<input name="every" type="text" inputmode="numeric" value="${esc(trigger.every ?? 1)}" required></label>
        <label>${t("单位", "Unit")}<select name="unit">${Object.entries(units()).map(([value, label]) => option(value, label, trigger.unit || "hours")).join("")}</select></label></div></fieldset>
      <label>Prompt<textarea name="prompt" rows="5" required>${esc(rule.prompt)}</textarea>
        <small>${t("将作为看板标题和各阶段的原始需求。", "Used as the board title and the requirement for every stage.")}</small></label>
      <p class="auto-save-note">${t("保存后按此计划开始调度。", "Scheduling starts when you save.")}</p>
      <p class="empty-error" role="alert"></p>
      <footer class="auto-actions"><button type="button" data-auto="cancel">${t("取消", "Cancel")}</button>
        <button type="submit" class="primary">${t("保存自动化", "Save automation")}</button></footer>
    </form>`;
    sync(pane.querySelector("form"));
  }

  function sync(form) {
    const f = form.elements;
    const schedule = f.kind.value === "schedule";
    for (const [selector, enabled] of [["[data-schedule]", schedule], ["[data-interval]", !schedule], [".auto-weekdays", f.cadence.value === "weekly"]]) {
      const group = form.querySelector(selector);
      group.hidden = group.disabled = !enabled;
    }
    const data = new FormData(form);
    const days = data.getAll("weekday").map(Number);
    const preview = form.querySelector("output");
    preview.textContent = "";
    if (schedule && f.at.value && (f.cadence.value === "daily" || days.length)) {
      const [hour, minute] = f.at.value.split(":").map(Number);
      const now = new Date();
      for (let offset = 0; offset <= 14; offset++) {
        const next = new Date(now.getFullYear(), now.getMonth(), now.getDate()+offset, hour, minute);
        if (next > now && next.getHours() === hour && next.getMinutes() === minute &&
            (f.cadence.value === "daily" || days.includes(next.getDay() || 7))) {
          preview.textContent = t(`下次执行 · ${localTime(+next)}`, `Next run · ${localTime(+next)}`);
          break;
        }
      }
    }
  }

  function input(form) {
    const f = form.elements;
    const name = f.ruleName.value.trim(), prompt = f.prompt.value.trim();
    if (!name || [...name].length > 80) throw Error(t("名称需为 1 至 80 个字符", "Use 1 to 80 characters for the name"));
    if (!prompt) throw Error(t("请填写 Prompt", "Enter a Prompt"));
    if (!projects.includes(f.project.value)) throw Error(t("请选择已注册的本机项目", "Select a registered local project"));
    if (f.workflow.value && !workflows.some(w => w.id === f.workflow.value)) throw Error(staleWorkflow());
    let trigger;
    if (f.kind.value === "interval") trigger = automationInterval(f.every.value, f.unit.value, t);
    else {
      const [hour, minute] = f.at.value.split(":").map(Number);
      const days = new FormData(form).getAll("weekday").map(Number);
      if (f.cadence.value === "weekly" && !days.length) throw Error(t("请至少选择一天", "Select at least one weekday"));
      trigger = {kind: "schedule", cadence: f.cadence.value, hour, minute, weekdays: days};
    }
    return { id: form.dataset.rule || null, name, project: f.project.value, workflow_id: f.workflow.value || null, prompt, trigger };
  }

  pane.addEventListener("change", event => {
    if (event.target.form) sync(event.target.form);
  });
  pane.addEventListener("submit", async event => {
    event.preventDefault();
    const form = event.target;
    const button = form.querySelector('[type="submit"]');
    if (button.disabled) return;
    try {
      const automation = input(form);
      button.disabled = true;
      const result = await call("automation_save", { automation });
      if (!form.isConnected) return;
      rules = result.automations;
      list();
    } catch (err) {
      form.querySelector('[role="alert"]').textContent = err.message;
    } finally {
      button.disabled = false;
    }
  });
  pane.addEventListener("click", async event => {
    const button = event.target.closest("[data-auto]");
    if (!button || button.disabled) return;
    const action = button.dataset.auto;
    if (action === "reload" || action === "cancel") return open();
    if (action === "new") return editor();
    if (action === "board") return openBoard(button.dataset.boardId);
    const id = button.closest("[data-rule]").dataset.rule;
    if (action === "edit") return editor(rules.find(rule => rule.id === id));
    if (action === "delete") {
      button.disabled = true;
      try {
        const result = await call("automation_delete", { id });
        if (button.isConnected) {
          rules = result.automations;
          list();
        }
      } catch (err) {
        button.disabled = false;
        toast(err.message, true);
      }
    }
  });

  setInterval(() => {
    if (!document.hidden && !pane.hidden && pane.querySelector(".auto-list")) void open(true);
  }, 15_000);
  globalThis.peerlyI18n?.onChange?.(() => {
    if (!pane.hidden && pane.querySelector(".auto-list")) list();
    else void refreshCount();
  });
  return {open, refreshCount};
}
